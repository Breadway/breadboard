//! Authentication.
//!
//! - **Web**: Forgejo OAuth2 (`/auth/login` → `/auth/callback`) → opaque session
//!   token in an httponly cookie, hashed into the `sessions` table.
//! - **CLI/TUI**: `Authorization: Bearer <token>` checked against `api_tokens`.
//! - **Local dev**: `POST /auth/dev-login` when `BREADBOARD_DEV_LOGIN=1`, so the
//!   API is testable without a registered OAuth app. Never enable in production.

use axum::extract::{FromRef, FromRequestParts, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use breadboard_core::{GitProvider, User};
use chrono::{Duration, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use time::Duration as CookieDuration;

use crate::error::{AppError, AppResult};
use crate::{store, AppState};

pub const SESSION_COOKIE: &str = "bb_session";
const STATE_COOKIE: &str = "bb_oauth_state";
const NEXT_COOKIE: &str = "bb_oauth_next";
const GH_STATE_COOKIE: &str = "bb_gh_state";
const GH_NEXT_COOKIE: &str = "bb_gh_next";
const INSTALL_STATE_COOKIE: &str = "bb_gh_install_state";
const INSTALL_NEXT_COOKIE: &str = "bb_gh_install_next";
const SESSION_TTL_DAYS: i64 = 30;

/// Only accept a same-origin path as a post-login redirect target.
fn safe_next(next: Option<&str>) -> Option<String> {
    let n = next?;
    (n.starts_with('/') && !n.starts_with("//")).then(|| n.to_string())
}

pub fn sha256_hex(input: &str) -> String {
    let mut h = Sha256::new();
    h.update(input.as_bytes());
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn random_token() -> String {
    let mut buf = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut buf);
    hex(&buf)
}

pub fn dev_login_enabled() -> bool {
    std::env::var("BREADBOARD_DEV_LOGIN").as_deref() == Ok("1")
}

// ---------------------------------------------------------------------------
// Extractor
// ---------------------------------------------------------------------------

/// Which kind of principal a credential speaks for (BB-258).
///
/// The kind lives on the credential, never on the request body: session
/// cookies are human by construction, device-flow tokens are minted human,
/// and tokens minted for one agent identity are agent credentials that can
/// never satisfy a human decision path. An unrecognized stored kind fails
/// closed and authenticates as nobody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrincipalKind {
    Human,
    Agent,
}

impl PrincipalKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "human" => Some(Self::Human),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
        }
    }

    pub fn is_human(&self) -> bool {
        matches!(self, Self::Human)
    }
}

/// An authenticated request with its credential principal. `token_id` is the
/// `api_tokens` row for bearer credentials and None for a web session, so an
/// operator action can be attributed to the exact credential that made it.
/// `agent_name` is the identity an agent credential was minted for, read from
/// the token row at authentication time (BB-277); it is None for human
/// credentials and for agent tokens minted without an identity.
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub user: User,
    pub principal: PrincipalKind,
    pub token_id: Option<i64>,
    pub agent_name: Option<String>,
}

/// Canonical comparison form for agent identity binding. Agent names in this
/// codebase treat spaces and hyphens as the same separator (see the match
/// helpers in approvals and reviews), so binding uses the same equivalence
/// instead of inventing a stricter one for tokens.
fn canonical_agent_identity(name: &str) -> String {
    name.trim().to_lowercase().replace(' ', "-")
}

impl AuthContext {
    /// Refuse unless this credential is a human principal. Agent credentials
    /// fail here no matter what identity the request body presents or omits.
    pub fn require_human(&self) -> AppResult<()> {
        if self.principal.is_human() {
            Ok(())
        } else {
            Err(AppError::forbidden_msg(
                "operator-only actions require a human credential; agent credentials are refused",
            ))
        }
    }

    pub fn is_agent(&self) -> bool {
        matches!(self.principal, PrincipalKind::Agent)
    }

    /// True when this is an agent credential with no bound identity yet.
    pub fn is_unbound_agent(&self) -> bool {
        self.is_agent() && self.proven_agent_name().is_none()
    }

    /// The identity this credential proves, when it proves one. Only agent
    /// credentials carry a bound name; human credentials return None here
    /// even when a request presents an agent name as attribution.
    fn proven_agent_name(&self) -> Option<String> {
        if !self.is_agent() {
            return None;
        }
        self.agent_name
            .as_deref()
            .map(canonical_agent_identity)
            .filter(|name| !name.is_empty())
    }

    fn binding_mismatch(&self) -> AppError {
        AppError::forbidden_msg("agent_name does not match this credential's agent identity")
    }

    fn binding_missing_proven(&self) -> AppError {
        AppError::forbidden_msg(
            "this agent credential carries no agent identity; agent writes require a named agent credential",
        )
    }

    /// Enforce the token binding on an identity the caller presented. Human
    /// credentials always pass: a presented name under a human credential is
    /// attribution by the account holder, still gated by the ownership
    /// checks at each call site. An agent credential passes when it presents
    /// nothing (the caller resolves the effective name separately and checks
    /// it with `enforce_agent_name`) or when the presented name matches the
    /// identity its token was minted for.
    pub fn enforce_presented_agent_name(&self, presented: Option<&str>) -> AppResult<()> {
        if !self.is_agent() {
            return Ok(());
        }
        match presented.map(str::trim).filter(|name| !name.is_empty()) {
            // Nothing presented asserts nothing. The caller checks the
            // resolved effective name with `enforce_agent_name` where the
            // write acts under one, and that check is what fails closed for
            // a credential with no bound identity.
            None => Ok(()),
            Some(name) => {
                let proven =
                    self.proven_agent_name().ok_or_else(|| self.binding_missing_proven())?;
                if canonical_agent_identity(name) == proven {
                    Ok(())
                } else {
                    Err(self.binding_mismatch())
                }
            }
        }
    }

    /// Enforce the token binding on the effective agent name a write will act
    /// under, whether that name was presented in the request or resolved by
    /// the server from a claim, a path parameter or a session. Human
    /// credentials always pass, for the reason above.
    pub fn enforce_agent_name(&self, effective: &str) -> AppResult<()> {
        if !self.is_agent() {
            return Ok(());
        }
        let proven = self.proven_agent_name().ok_or_else(|| self.binding_missing_proven())?;
        if canonical_agent_identity(effective) == proven {
            Ok(())
        } else {
            Err(self.binding_mismatch())
        }
    }

    /// Enforce the token binding on an agent registration request. A bound
    /// agent credential must present its bound name here, exactly as before.
    /// An unbound agent credential may pass any presented name, or no name
    /// for a server-assigned one: registration is the one bootstrap path
    /// that creates its binding (BB-296). The handler writes that binding to
    /// the token row after the registration succeeds; ordinary agent writes
    /// keep using `require_presented_agent_name` and `enforce_agent_name`
    /// and still fail closed until the binding exists. Human credentials
    /// always pass unchanged.
    pub fn enforce_agent_registration_name(&self, presented: Option<&str>) -> AppResult<()> {
        if !self.is_agent() {
            return Ok(());
        }
        match self.proven_agent_name() {
            Some(proven) => match presented.map(str::trim).filter(|name| !name.is_empty()) {
                None => Err(AppError::forbidden_msg(
                    "agent_name is required and must match this credential's agent identity",
                )),
                Some(name) if canonical_agent_identity(name) == proven => Ok(()),
                Some(_) => Err(self.binding_mismatch()),
            },
            None => Ok(()),
        }
    }

    /// Enforce the token binding where the write itself is the identity
    /// assertion, so omitting the name is not a way around it. A bound agent
    /// credential (one whose token row carries an identity) must present
    /// that name here. An agent credential with no bound identity may omit
    /// the name and act under the account identity exactly as a pre-BB-277
    /// legacy token could, but presenting any name still fails, because
    /// there is no binding it could match. Human credentials may present any
    /// name (or none, where the route allows speaking as the human) exactly
    /// as before.
    pub fn require_presented_agent_name(&self, presented: Option<&str>) -> AppResult<()> {
        if !self.is_agent() {
            return Ok(());
        }
        match presented.map(str::trim).filter(|name| !name.is_empty()) {
            None => match self.proven_agent_name() {
                Some(_) => Err(AppError::forbidden_msg(
                    "agent_name is required and must match this credential's agent identity",
                )),
                None => Ok(()),
            },
            Some(name) => {
                let proven =
                    self.proven_agent_name().ok_or_else(|| self.binding_missing_proven())?;
                if canonical_agent_identity(name) == proven {
                    Ok(())
                } else {
                    Err(self.binding_mismatch())
                }
            }
        }
    }
}

/// An authenticated request. Rejects with 401 if there is no valid session
/// cookie or bearer token.
pub struct AuthUser(pub User);

impl<S> FromRequestParts<S> for AuthUser
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let app = AppState::from_ref(state);
        Ok(AuthUser(authenticate(&app, &parts.headers).await?))
    }
}

impl<S> FromRequestParts<S> for AuthContext
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let app = AppState::from_ref(state);
        authenticate_context(&app, &parts.headers).await
    }
}

#[derive(sqlx::FromRow)]
struct BearerTokenRow {
    id: i64,
    user_id: i64,
    principal_kind: String,
    principal_agent_name: Option<String>,
    last_used: Option<String>,
}

/// Resolve a bearer token or session cookie to its authenticated context.
/// Shared by the extractors and the owner-only route guard so both enforce
/// the same credentials.
pub async fn authenticate_context(app: &AppState, headers: &HeaderMap) -> AppResult<AuthContext> {
    // 1. Bearer token (CLI/TUI, MCP). The principal kind stored on the token
    // row is authoritative; a kind this build does not recognize fails closed.
    if let Some(value) = headers.get(header::AUTHORIZATION) {
        if let Some(token) = value.to_str().ok().and_then(|v| v.strip_prefix("Bearer ")) {
            let hash = sha256_hex(token.trim());
            let row: Option<BearerTokenRow> = sqlx::query_as(
                "SELECT id, user_id, principal_kind, principal_agent_name, last_used
                   FROM api_tokens WHERE token_hash = ?1",
            )
            .bind(&hash)
            .fetch_optional(&app.db)
            .await?;
            if let Some(row) = row {
                let BearerTokenRow {
                    id: token_id,
                    user_id: uid,
                    principal_kind: kind,
                    principal_agent_name: bound_agent_name,
                    last_used,
                } = row;
                let Some(principal) = PrincipalKind::parse(&kind) else {
                    return Err(AppError::Unauthorized);
                };
                // Only an agent principal carries a bound identity. A name
                // stored on a human token row (never written by the mint
                // paths) proves nothing and is ignored.
                let agent_name = match principal {
                    PrincipalKind::Agent => bound_agent_name
                        .map(|name| name.trim().to_string())
                        .filter(|name| !name.is_empty()),
                    PrincipalKind::Human => None,
                };
                // Throttle last_used to at most once per hour per token so
                // read-only polling traffic does not turn every bearer request
                // into a write transaction on the single-writer SQLite pool.
                let now = Utc::now();
                let last_used_is_fresh = last_used
                    .as_deref()
                    .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                    .map(|value| now - value.with_timezone(&Utc) < Duration::hours(1))
                    .unwrap_or(false);
                if !last_used_is_fresh {
                    sqlx::query("UPDATE api_tokens SET last_used = ?2 WHERE token_hash = ?1")
                        .bind(&hash)
                        .bind(crate::timestamps::format(now))
                        .execute(&app.db)
                        .await
                        .ok();
                }
                return Ok(AuthContext {
                    user: store::get_user(&app.db, uid).await?,
                    principal,
                    token_id: Some(token_id),
                    agent_name,
                });
            }
            return Err(AppError::Unauthorized);
        }
    }

    // 2. Session cookie (web). Interactive sign-in is a human principal.
    let jar = CookieJar::from_headers(headers);
    if let Some(cookie) = jar.get(SESSION_COOKIE) {
        let hash = sha256_hex(cookie.value());
        let row: Option<(i64, String)> =
            sqlx::query_as("SELECT user_id, expires_at FROM sessions WHERE token_hash = ?1")
                .bind(&hash)
                .fetch_optional(&app.db)
                .await?;
        if let Some((uid, expires_at)) = row {
            let live = chrono::DateTime::parse_from_rfc3339(&expires_at)
                .map(|e| e > Utc::now())
                .unwrap_or(false);
            if live {
                return Ok(AuthContext {
                    user: store::get_user(&app.db, uid).await?,
                    principal: PrincipalKind::Human,
                    token_id: None,
                    agent_name: None,
                });
            }
            sqlx::query("DELETE FROM sessions WHERE token_hash = ?1")
                .bind(&hash)
                .execute(&app.db)
                .await
                .ok();
        }
    }

    Err(AppError::Unauthorized)
}

/// Resolve a bearer token or session cookie to a user. Shared by the extractor
/// and the owner-only route guard so both enforce the same credentials.
pub async fn authenticate(app: &AppState, headers: &HeaderMap) -> AppResult<User> {
    Ok(authenticate_context(app, headers).await?.user)
}

/// The instance owner is the oldest account. Agents, chat, usage and operator
/// approvals are not project-scoped, so they are restricted to that account
/// until per-user agent ownership exists.
/// The agent identity an agent credential was minted for (BB-155), carried on
/// the authenticated context since BB-277. This is what the token proves; a
/// name presented in a request body under a human bearer token is attribution
/// only and never resolves through here. Session cookies and human tokens
/// return None. The token row is consulted only when a context was built
/// without the bound name, so dispatch keeps its pre-BB-277 readback for any
/// such caller.
pub async fn principal_agent_name(app: &AppState, auth: &AuthContext) -> Option<String> {
    if !matches!(auth.principal, PrincipalKind::Agent) {
        return None;
    }
    if let Some(name) = auth
        .agent_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        return Some(name.to_string());
    }
    let token_id = auth.token_id?;
    let stored: Option<Option<String>> =
        sqlx::query_scalar("SELECT principal_agent_name FROM api_tokens WHERE id = ?1")
            .bind(token_id)
            .fetch_optional(&app.db)
            .await
            .ok()?;
    stored
        .flatten()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

pub async fn is_instance_owner(app: &AppState, user_id: i64) -> AppResult<bool> {
    let oldest: Option<i64> = sqlx::query_scalar("SELECT MIN(id) FROM users")
        .fetch_one(&app.db)
        .await?;
    Ok(oldest == Some(user_id))
}

/// Paths that expose agent, chat, usage or operator state rather than a
/// project the caller may have been shared into.
fn owner_only_surface(path: &str) -> bool {
    path == "/events"
        || path == "/approvals"
        || path.starts_with("/approvals/")
        || path == "/maintenance"
        || path.starts_with("/maintenance/")
        || path == "/freezes"
        || path.starts_with("/freezes/")
        || path == "/sessions"
        || path.starts_with("/sessions/")
}

/// Reject every non-owner request to an agent, chat, usage or operator surface.
pub async fn owner_surface_guard(
    State(app): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let raw = req.uri().path();
    let path = raw.strip_prefix("/api").unwrap_or(raw);
    if !owner_only_surface(path) {
        return next.run(req).await;
    }
    match authenticate(&app, req.headers()).await {
        Ok(user) => match is_instance_owner(&app, user.id).await {
            Ok(true) => next.run(req).await,
            Ok(false) => AppError::Forbidden.into_response(),
            Err(error) => error.into_response(),
        },
        Err(error) => error.into_response(),
    }
}

/// The signed-in user, if any, without rejecting an anonymous request. Used by
/// OAuth callbacks so "sign in" and "connect this provider" share one path.
async fn optional_session_user(app: &AppState, jar: &CookieJar) -> AppResult<Option<User>> {
    let Some(cookie) = jar.get(SESSION_COOKIE) else {
        return Ok(None);
    };
    let hash = sha256_hex(cookie.value());
    let row: Option<(i64, String)> =
        sqlx::query_as("SELECT user_id, expires_at FROM sessions WHERE token_hash = ?1")
            .bind(&hash)
            .fetch_optional(&app.db)
            .await?;
    let Some((uid, expires_at)) = row else {
        return Ok(None);
    };
    let live = chrono::DateTime::parse_from_rfc3339(&expires_at)
        .map(|e| e > Utc::now())
        .unwrap_or(false);
    if !live {
        return Ok(None);
    }
    Ok(Some(store::get_user(&app.db, uid).await?))
}

async fn create_session(app: &AppState, user_id: i64) -> AppResult<Cookie<'static>> {
    let token = random_token();
    let now = Utc::now();
    let expires = now + Duration::days(SESSION_TTL_DAYS);
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
    )
    .bind(sha256_hex(&token))
    .bind(user_id)
    .bind(crate::timestamps::format(now))
    .bind(crate::timestamps::format(expires))
    .execute(&app.db)
    .await?;

    let cookie = Cookie::build((SESSION_COOKIE, token))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path("/")
        .secure(cookies_secure(app))
        .max_age(CookieDuration::days(SESSION_TTL_DAYS))
        .build();
    Ok(cookie)
}

fn cookies_secure(app: &AppState) -> bool {
    app.config.public_url.starts_with("https://")
}

fn clear_cookie(name: &'static str) -> Cookie<'static> {
    Cookie::build((name, "")).path("/").build()
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct LoginQuery {
    #[serde(default)]
    next: Option<String>,
}

pub async fn login(
    State(app): State<AppState>,
    jar: CookieJar,
    Query(q): Query<LoginQuery>,
) -> AppResult<Response> {
    let fg = &app.config.forgejo;
    if fg.oauth_client_id.is_empty() {
        return Err(AppError::bad_request(
            "Forgejo OAuth is not configured (forgejo.oauth_client_id)",
        ));
    }
    let state = random_token();
    let redirect_uri = format!("{}/auth/callback", app.config.public_url);
    let url = format!(
        "{}/login/oauth/authorize?client_id={}&redirect_uri={}&response_type=code&state={}",
        fg.base_url.trim_end_matches('/'),
        urlencoding::encode(&fg.oauth_client_id),
        urlencoding::encode(&redirect_uri),
        urlencoding::encode(&state),
    );

    let secure = cookies_secure(&app);
    let state_cookie = Cookie::build((STATE_COOKIE, state))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path("/")
        .secure(secure)
        .max_age(CookieDuration::minutes(10))
        .build();

    let mut jar = jar.add(state_cookie);
    if let Some(next) = safe_next(q.next.as_deref()) {
        jar = jar.add(
            Cookie::build((NEXT_COOKIE, next))
                .http_only(true)
                .same_site(SameSite::Lax)
                .path("/")
                .secure(secure)
                .max_age(CookieDuration::minutes(10))
                .build(),
        );
    }

    Ok((jar, Redirect::to(&url)).into_response())
}

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    code: String,
    state: String,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
}

#[derive(Debug, Deserialize)]
struct ForgejoUser {
    id: i64,
    login: String,
    #[serde(default)]
    full_name: String,
    #[serde(default)]
    avatar_url: Option<String>,
}

pub async fn callback(
    State(app): State<AppState>,
    jar: CookieJar,
    Query(q): Query<CallbackQuery>,
) -> AppResult<Response> {
    let expected = jar.get(STATE_COOKIE).map(|c| c.value().to_string());
    if expected.as_deref() != Some(q.state.as_str()) {
        return Err(AppError::bad_request("OAuth state mismatch"));
    }

    let fg = &app.config.forgejo;
    let redirect_uri = format!("{}/auth/callback", app.config.public_url);
    let token: TokenResponse = app
        .http
        .post(format!(
            "{}/login/oauth/access_token",
            fg.base_url.trim_end_matches('/')
        ))
        .json(&json!({
            "client_id": fg.oauth_client_id,
            "client_secret": fg.oauth_client_secret,
            "code": q.code,
            "grant_type": "authorization_code",
            "redirect_uri": redirect_uri,
        }))
        .send()
        .await
        .map_err(|e| AppError::Other(e.into()))?
        .error_for_status()
        .map_err(|e| AppError::Other(e.into()))?
        .json()
        .await
        .map_err(|e| AppError::Other(e.into()))?;

    let fg_user: ForgejoUser = app
        .http
        .get(format!("{}/api/v1/user", fg.base_url.trim_end_matches('/')))
        .bearer_auth(&token.access_token)
        .send()
        .await
        .map_err(|e| AppError::Other(e.into()))?
        .error_for_status()
        .map_err(|e| AppError::Other(e.into()))?
        .json()
        .await
        .map_err(|e| AppError::Other(e.into()))?;

    let display = if fg_user.full_name.trim().is_empty() {
        fg_user.login.clone()
    } else {
        fg_user.full_name.clone()
    };
    let link = optional_session_user(&app, &jar).await?.map(|u| u.id);
    let user = store::upsert_identity_user(
        &app.db,
        GitProvider::Forgejo,
        &fg_user.id.to_string(),
        &fg_user.login,
        &display,
        fg_user.avatar_url.as_deref(),
        link,
    )
    .await?;

    let cookie = create_session(&app, user.id).await?;
    let next = jar
        .get(NEXT_COOKIE)
        .and_then(|c| safe_next(Some(c.value())))
        .unwrap_or_else(|| "/".to_string());
    let jar = jar
        .remove(clear_cookie(STATE_COOKIE))
        .remove(clear_cookie(NEXT_COOKIE))
        .add(cookie);
    Ok((jar, Redirect::to(&next)).into_response())
}

pub async fn logout(State(app): State<AppState>, jar: CookieJar) -> Response {
    if let Some(cookie) = jar.get(SESSION_COOKIE) {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?1")
            .bind(sha256_hex(cookie.value()))
            .execute(&app.db)
            .await
            .ok();
    }
    (
        jar.remove(clear_cookie(SESSION_COOKIE)),
        StatusCode::NO_CONTENT,
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevLogin {
    login: String,
    #[serde(default)]
    name: Option<String>,
}

pub async fn dev_login(
    State(app): State<AppState>,
    jar: CookieJar,
    Json(body): Json<DevLogin>,
) -> AppResult<Response> {
    if !dev_login_enabled() {
        return Err(AppError::Forbidden);
    }
    // Deterministic fake forgejo id from the login.
    let fake_id = -(i64::from(crc32(&body.login)) & 0x7fff_ffff);
    let name = body.name.unwrap_or_else(|| body.login.clone());
    let user = store::upsert_identity_user(
        &app.db,
        GitProvider::Forgejo,
        &fake_id.to_string(),
        &body.login,
        &name,
        None,
        None,
    )
    .await?;
    let cookie = create_session(&app, user.id).await?;
    Ok((jar.add(cookie), Json(user)).into_response())
}

#[derive(Serialize)]
pub struct Me {
    #[serde(flatten)]
    user: User,
    is_owner: bool,
    principal_kind: &'static str,
}

pub async fn me(State(app): State<AppState>, auth: AuthContext) -> AppResult<Json<Me>> {
    Ok(Json(Me {
        is_owner: is_instance_owner(&app, auth.user.id).await?,
        principal_kind: auth.principal.as_str(),
        user: auth.user,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MintAgentToken {
    pub agent_name: String,
}

/// Mint an agent credential for one agent identity (BB-258). Only a human
/// operator may mint: an agent credential can never mint further credentials,
/// and a human outside `approvals.operators` (when that list is set) is
/// refused like any other operator-only action. The plaintext token is
/// returned once; only its hash is stored. Use it as `BREADBOARD_TOKEN` for
/// the MCP server so the agent acts as an agent principal that approval
/// decisions refuse, instead of holding the operator's own token.
pub async fn mint_agent_token(
    State(app): State<AppState>,
    auth: AuthContext,
    Json(body): Json<MintAgentToken>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    auth.require_human()?;
    if !crate::approvals::is_operator(&app, &auth.user) {
        return Err(AppError::forbidden_msg(
            "only a configured operator can mint agent credentials",
        ));
    }
    let agent_name = crate::names::normalize(&body.agent_name);
    store::validate_agent_name(&agent_name)?;
    let token = random_token();
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at, principal_kind, principal_agent_name)
         VALUES (?1, ?2, ?3, ?4, 'agent', ?5)",
    )
    .bind(auth.user.id)
    .bind(format!("agent:{agent_name}"))
    .bind(sha256_hex(&token))
    .bind(crate::timestamps::now())
    .bind(&agent_name)
    .execute(&app.db)
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "token": token,
            "agent_name": agent_name,
            "principal_kind": PrincipalKind::Agent.as_str(),
        })),
    ))
}

// ---------------------------------------------------------------------------
// GitHub sign-in and App installation
// ---------------------------------------------------------------------------

fn short_cookie(app: &AppState, name: &'static str, value: String) -> Cookie<'static> {
    Cookie::build((name, value))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path("/")
        .secure(cookies_secure(app))
        .max_age(CookieDuration::minutes(10))
        .build()
}

#[derive(Debug, Deserialize)]
pub struct GithubLoginQuery {
    #[serde(default)]
    next: Option<String>,
}

pub async fn github_login(
    State(app): State<AppState>,
    jar: CookieJar,
    Query(q): Query<GithubLoginQuery>,
) -> AppResult<Response> {
    if !app.github.is_configured() {
        return Err(AppError::bad_request(
            "GitHub sign-in is not configured (github.app_id, client_id, client_secret, private_key)",
        ));
    }
    let state = random_token();
    let redirect_uri = format!("{}/auth/github/callback", app.config.public_url);
    let url = format!(
        "{}/login/oauth/authorize?client_id={}&redirect_uri={}&state={}&allow_signup=true",
        app.github.web(),
        urlencoding::encode(app.github.client_id()),
        urlencoding::encode(&redirect_uri),
        urlencoding::encode(&state),
    );

    let mut jar = jar.add(short_cookie(&app, GH_STATE_COOKIE, state));
    if let Some(next) = safe_next(q.next.as_deref()) {
        jar = jar.add(short_cookie(&app, GH_NEXT_COOKIE, next));
    }
    Ok((jar, Redirect::to(&url)).into_response())
}

#[derive(Debug, Deserialize)]
pub struct GithubCallbackQuery {
    code: String,
    state: String,
}

pub async fn github_callback(
    State(app): State<AppState>,
    jar: CookieJar,
    Query(q): Query<GithubCallbackQuery>,
) -> AppResult<Response> {
    let expected = jar.get(GH_STATE_COOKIE).map(|c| c.value().to_string());
    if expected.as_deref() != Some(q.state.as_str()) {
        return Err(AppError::bad_request("GitHub OAuth state mismatch"));
    }

    let redirect_uri = format!("{}/auth/github/callback", app.config.public_url);
    let token = app
        .github
        .exchange_code(&q.code, &redirect_uri)
        .await
        .map_err(AppError::Other)?;
    let gh_user = app
        .github
        .current_user(&token)
        .await
        .map_err(AppError::Other)?;

    let display = gh_user
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(&gh_user.login)
        .to_string();
    let link = optional_session_user(&app, &jar).await?.map(|u| u.id);
    let user = store::upsert_identity_user(
        &app.db,
        GitProvider::Github,
        &gh_user.id.to_string(),
        &gh_user.login,
        &display,
        gh_user.avatar_url.as_deref(),
        link,
    )
    .await?;

    let cookie = create_session(&app, user.id).await?;
    let mut next = jar
        .get(GH_NEXT_COOKIE)
        .and_then(|c| safe_next(Some(c.value())))
        .unwrap_or_else(|| "/".to_string());
    // First GitHub sign-in with nothing to work on yet: send them to the App
    // installation page, then back to Settings where the repository picker is
    // waiting. A user who already owns or was shared into a project is left
    // wherever they were, so a viewer is never forced to install the App.
    if (next == "/" || next.starts_with("/settings"))
        && store::list_github_installations_for_user(&app.db, user.id)
            .await?
            .is_empty()
        && !store::user_has_own_or_shared_project(&app.db, user.id).await?
    {
        next = format!(
            "/auth/github/install?next={}",
            urlencoding::encode("/settings?welcome=github")
        );
    }
    let jar = jar
        .remove(clear_cookie(GH_STATE_COOKIE))
        .remove(clear_cookie(GH_NEXT_COOKIE))
        .add(cookie);
    Ok((jar, Redirect::to(&next)).into_response())
}

#[derive(Debug, Deserialize)]
pub struct GithubInstallQuery {
    #[serde(default)]
    next: Option<String>,
}

pub async fn github_install(
    State(app): State<AppState>,
    jar: CookieJar,
    Query(q): Query<GithubInstallQuery>,
) -> AppResult<Response> {
    if !app.github.is_configured() {
        return Err(AppError::bad_request("GitHub App is not configured"));
    }
    if optional_session_user(&app, &jar).await?.is_none() {
        return Ok(Redirect::to("/auth/github/login?next=/settings").into_response());
    }
    let state = random_token();
    let url = format!(
        "{}/apps/{}/installations/new?state={}",
        app.github.web(),
        urlencoding::encode(app.github.app_slug()),
        urlencoding::encode(&state),
    );
    let mut jar = jar.add(short_cookie(&app, INSTALL_STATE_COOKIE, state));
    if let Some(next) = safe_next(q.next.as_deref()) {
        jar = jar.add(short_cookie(&app, INSTALL_NEXT_COOKIE, next));
    }
    Ok((jar, Redirect::to(&url)).into_response())
}

#[derive(Debug, Deserialize)]
pub struct GithubInstallCallbackQuery {
    installation_id: i64,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    setup_action: Option<String>,
}

pub async fn github_install_callback(
    State(app): State<AppState>,
    jar: CookieJar,
    Query(q): Query<GithubInstallCallbackQuery>,
) -> AppResult<Response> {
    let expected = jar.get(INSTALL_STATE_COOKIE).map(|c| c.value().to_string());
    if expected.as_deref() != q.state.as_deref() {
        return Err(AppError::bad_request("GitHub install state mismatch"));
    }
    let Some(user) = optional_session_user(&app, &jar).await? else {
        return Ok(Redirect::to("/auth/github/login?next=/settings").into_response());
    };

    if q.setup_action.as_deref() == Some("request") {
        // Organization owners still need to approve the installation.
        let next = jar
            .get(INSTALL_NEXT_COOKIE)
            .and_then(|c| safe_next(Some(c.value())))
            .unwrap_or_else(|| "/settings?welcome=github".to_string());
        return Ok((jar, Redirect::to(&next)).into_response());
    }

    let info = app
        .github
        .get_installation(q.installation_id)
        .await
        .map_err(AppError::Other)?;
    store::upsert_github_installation(
        &app.db,
        info.id,
        info.account.id,
        &info.account.login,
        &info.account.kind,
        Some(user.id),
    )
    .await?;

    let next = jar
        .get(INSTALL_NEXT_COOKIE)
        .and_then(|c| safe_next(Some(c.value())))
        .unwrap_or_else(|| "/settings?welcome=github".to_string());
    let jar = jar
        .remove(clear_cookie(INSTALL_STATE_COOKIE))
        .remove(clear_cookie(INSTALL_NEXT_COOKIE));
    Ok((jar, Redirect::to(&next)).into_response())
}

pub async fn github_disconnect(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<StatusCode> {
    store::delete_identity(&app.db, user.0.id, GitProvider::Github).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
pub struct ConnectionView {
    connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    login: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    avatar_url: Option<String>,
}

#[derive(Serialize)]
pub struct InstallationView {
    id: i64,
    account_login: String,
    account_type: String,
}

#[derive(Serialize)]
pub struct Connections {
    forgejo_configured: bool,
    github_configured: bool,
    forgejo: ConnectionView,
    github: ConnectionView,
    github_installations: Vec<InstallationView>,
}

pub async fn connections(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Connections>> {
    let identity = |provider: GitProvider| {
        let db = app.db.clone();
        let user_id = user.0.id;
        async move {
            let row: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT login, avatar_url FROM identities WHERE user_id = ?1 AND provider = ?2",
            )
            .bind(user_id)
            .bind(provider.as_str())
            .fetch_optional(&db)
            .await?;
            Ok::<_, sqlx::Error>(row)
        }
    };
    let (forgejo, github) = tokio::join!(
        identity(GitProvider::Forgejo),
        identity(GitProvider::Github)
    );
    let forgejo = forgejo?;
    let github = github?;
    let installations = store::list_github_installations_for_user(&app.db, user.0.id).await?;
    Ok(Json(Connections {
        forgejo_configured: !app.config.forgejo.oauth_client_id.is_empty(),
        github_configured: app.github.is_configured(),
        forgejo: ConnectionView {
            connected: forgejo.is_some(),
            login: forgejo.as_ref().map(|r| r.0.clone()),
            avatar_url: forgejo.and_then(|r| r.1),
        },
        github: ConnectionView {
            connected: github.is_some(),
            login: github.as_ref().map(|r| r.0.clone()),
            avatar_url: github.and_then(|r| r.1),
        },
        github_installations: installations
            .into_iter()
            .map(|(id, account_login, account_type)| InstallationView {
                id,
                account_login,
                account_type,
            })
            .collect(),
    }))
}

/// Tiny CRC32 (dev-login only; not security-sensitive).
fn crc32(s: &str) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for byte in s.bytes() {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}
