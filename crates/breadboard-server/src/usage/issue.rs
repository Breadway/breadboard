//! Price each request before splitting it: context tiers apply to a request,
//! never to a session, a time bucket, or a fraction of a shared request.
use super::*;

#[derive(Debug, Clone, Default, Serialize)]
pub struct ApiEquivalent {
    pub usd: f64,
    pub unrated_tokens: i64,
    pub shared: bool,
    pub models: Vec<ApiModel>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ApiModel {
    pub provider: Option<String>,
    pub model: String,
    pub usd: f64,
    pub total_tokens: i64,
    pub unrated_tokens: i64,
}

// USD per million input, output (including reasoning), cache read and write.
// models.dev/api.json, 2026-12-26: original provider entries, independent
// of the subscription/proxy. Zen PAYG for v4.1 Flash, absent from DeepSeek's
// feed. Do not silently substitute a similar model for an unknown revision.
fn rates(model: &str, context: i64) -> Option<[f64; 4]> {
    let id = model.rsplit('/').next()?.to_ascii_lowercase();
    let id = id.strip_suffix("-free").unwrap_or(&id);
    Some(match id {
        "gpt-6.3-astra" | "gpt-6.2-astra" if context > 272000 => [16., 60., 0.8, 20.],
        "gpt-6.3-astra" | "gpt-6.2-astra" => [8., 40., 0.4, 10.],
        "gpt-6-astra" if context > 272000 => [20., 75., 2., 25.],
        "gpt-6-astra" => [10., 50., 1., 12.5],
        "gpt-6.1-sol" | "gpt-6.2-sol" if context > 272000 => [4., 15., 0.2, 5.],
        "gpt-6.1-sol" | "gpt-6.2-sol" | "claude-sonnet-5-5" | "claude-sonnet-5-6" => {
            [2., 10., 0.1, 2.5]
        }
        "gpt-6-luna" if context > 272000 => [0.2, 0.75, 0.02, 0.25],
        "claude-haiku-5-5" if context > 100000 => [0.5, 2.5, 0.05, 0.625],
        "gpt-6-luna" | "claude-haiku-5-5" => [0.1, 0.5, 0.01, 0.125],
        "claude-opus-5-5" | "claude-opus-5-6" => [4., 20., 0.2, 5.],
        "claude-fable-5-2" => [8., 40., 0.2, 10.],
        "claude-fable-5-1" => [10., 50., 0.25, 12.5],
        "grok-4.7" if context > 200000 => [4., 12., 1., 4.],
        "grok-4.7" => [2., 6., 0.5, 2.],
        "gemini-4-hydrogen" | "gemini-4-hydrogen-xhigh" => [1.5, 7.5, 0.075, 1.5],
        "deepseek-v4.1-flash" => [0.12, 0.48, 0.0024, 0.12],
        "muse-ember-1.1" => [0.07, 0.35, 0.002, 0.07],
        "muse-spark-1.3" | "muse-spark-1.2" => [1.25, 4.25, 0.15, 1.25],
        "muse-spark-1.3-contributor" | "muse-spark-1.2-contributor" => [0.1, 0.2, 0.002, 0.1],
        "subq-savant-1.4" | "subq-savant-1.5" => [0.1, 0.5, 0.01, 0.1],
        _ => return None,
    })
}

#[derive(FromRow)]
struct Request {
    #[sqlx(flatten)]
    row: SessionBucketRow,
    owners: i64,
    position: i64,
}

impl Request {
    fn allocate(self, price: &mut ApiModel) -> SessionBucketRow {
        let mut row = self.row;
        let t = row.split();
        let n = self.owners;
        // Rotate integer remainders across token classes so no tokens vanish.
        let mut index = self.position - 1;
        for value in [
            &mut row.input_tokens,
            &mut row.output_tokens,
            &mut row.reasoning_tokens,
            &mut row.cache_read_tokens,
            &mut row.cache_write_tokens,
        ] {
            let remainder = *value % n;
            *value = *value / n + i64::from(index < remainder);
            index = (index + n - remainder) % n;
        }
        row.cost /= n as f64;
        let count = row.split().total();
        row.zero_cost_tokens = if row.cost <= 0. { count } else { 0 };
        price.total_tokens += count;
        if let Some([input, output, read, write]) =
            rates(&row.model, t.input + t.cache_read + t.cache_write)
        {
            price.usd += (t.input as f64 * input
                + (t.output + t.reasoning) as f64 * output
                + t.cache_read as f64 * read
                + t.cache_write as f64 * write)
                / 1e6
                / n as f64;
        } else {
            price.unrated_tokens += count;
        }
        row
    }
}

pub(super) async fn issue_summary(
    db: &sqlx::SqlitePool,
    key: &str,
    window: &Window,
    threshold: f64,
    billing: &UsageConfig,
) -> AppResult<UsageSummary> {
    let id: i64 = sqlx::query_scalar("SELECT id FROM issues WHERE key=?")
        .bind(key)
        .fetch_optional(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let now = Utc::now();
    let month = bucket_start(now - chrono::Duration::days(30));
    let from = allowance_range_start(window.from.as_deref(), &month);
    // Filter the target only after counting concurrent claims. Use millisecond
    // precision throughout, matching OpenCode's time_created. No attribution
    // from an intent, or from an undated session aggregate.
    let requests: Vec<Request> = sqlx::query_as(&format!("{RESOLVED_CTE}, matches AS (
        SELECT u.*, w.issue_id, count(*) OVER (PARTITION BY u.id) owners,
               row_number() OVER (PARTITION BY u.id ORDER BY w.issue_id) position
        FROM usage_requests u JOIN usage_claim_windows w ON w.session_id=u.session_id
        WHERE u.session_id IN (SELECT session_id FROM usage_claim_windows WHERE issue_id=?1)
          AND u.day >= coalesce(?2,'')
          AND u.at_ms >= unixepoch(substr(w.started,1,19))*1000 + cast(substr(w.started,21,3) AS INTEGER)
          AND (w.ended IS NULL OR u.at_ms < unixepoch(substr(w.ended,1,19))*1000 + cast(substr(w.ended,21,3) AS INTEGER))
    ) SELECT m.session_id, r.agent_name, m.provider, m.model, m.day, m.input_tokens,
        m.output_tokens, m.reasoning_tokens, m.cache_read_tokens, m.cache_write_tokens,
        m.cost, 0 zero_cost_tokens, m.owners, m.position
      FROM matches m JOIN resolved_usage r ON r.session_id=m.session_id AND r.stored_agent_name IS m.agent_name
      WHERE m.issue_id=?1"))
        .bind(id).bind(from).fetch_all(db).await?;
    let mut api = ApiEquivalent::default();
    let mut prices = BTreeMap::new();
    let mut model_rows = BTreeMap::new();
    let mut agents = Vec::new();
    let mut totals = Vec::new();
    let mut sessions = Vec::new();
    let mut ids = HashSet::new();
    let mut allowances = Vec::new();
    let to = next_day(&window.to);
    for request in requests {
        let row = &request.row;
        let selected = bucket_in_range(&row.day, window.from.as_deref(), &to);
        let identity = (row.provider.clone(), row.model.clone());
        let mut ignored = ApiModel::default();
        let price = if selected {
            api.shared |= request.owners > 1;
            prices.entry(identity.clone()).or_insert_with(|| ApiModel {
                provider: row.provider.clone(),
                model: row.model.clone(),
                ..Default::default()
            })
        } else {
            &mut ignored
        };
        let row = request.allocate(price);
        let name = row.agent_name.clone().unwrap_or_default();
        if billing.billing_for(row.provider.as_deref()) == BillingMode::Allowance {
            allowances.push(AllowanceBucketRow {
                agent_name: name.clone(),
                provider: row.provider.clone(),
                model: row.model.clone(),
                day: row.day.clone(),
                input_tokens: row.input_tokens,
                output_tokens: row.output_tokens,
                reasoning_tokens: row.reasoning_tokens,
                cache_read_tokens: row.cache_read_tokens,
                cache_write_tokens: row.cache_write_tokens,
            });
        }
        if !selected {
            continue;
        }
        ids.insert(row.session_id.clone());
        let model = model_rows.entry(identity).or_insert_with(|| ModelRow {
            provider: row.provider.clone(),
            model: row.model.clone(),
            ..Default::default()
        });
        model.input_tokens += row.input_tokens;
        model.output_tokens += row.output_tokens;
        model.reasoning_tokens += row.reasoning_tokens;
        model.cache_read_tokens += row.cache_read_tokens;
        model.cache_write_tokens += row.cache_write_tokens;
        model.cost += row.cost;
        model.zero_cost_tokens += row.zero_cost_tokens;
        agents.push(AgentRow {
            agent_name: name,
            provider: row.provider.clone(),
            input_tokens: row.input_tokens,
            output_tokens: row.output_tokens,
            reasoning_tokens: row.reasoning_tokens,
            cache_read_tokens: row.cache_read_tokens,
            cache_write_tokens: row.cache_write_tokens,
            cost: row.cost,
            zero_cost_tokens: row.zero_cost_tokens,
        });
        totals.push(ProviderTotalsRow {
            provider: row.provider.clone(),
            input_tokens: row.input_tokens,
            output_tokens: row.output_tokens,
            reasoning_tokens: row.reasoning_tokens,
            cache_read_tokens: row.cache_read_tokens,
            cache_write_tokens: row.cache_write_tokens,
            cost: row.cost,
            zero_cost_tokens: row.zero_cost_tokens,
        });
        sessions.push(row);
    }
    api.models = prices.into_values().collect();
    api.usd = api.models.iter().map(|m| m.usd).sum();
    api.unrated_tokens = api.models.iter().map(|m| m.unrated_tokens).sum();
    let rollup = rollup_allowance(allowances, billing, window, now, &month);
    let totals = totals_from_rows(
        &totals,
        billing,
        ids.len() as i64,
        rollup.range_usd,
        rollup.range_unrated,
    );
    let basis = share_basis(totals.cost, totals.allowance_usd);
    let dollars = totals.cost + totals.allowance_usd;
    Ok(UsageSummary {
        subject: key.to_owned(),
        kind: "issue".into(),
        range: window.label.clone(),
        from: window.from.clone(),
        to: window.to.clone(),
        models: model_shares(
            model_rows.into_values().collect(),
            &rollup,
            billing,
            basis,
            dollars,
            totals.total_tokens,
        ),
        agents: agent_shares(
            agents,
            &rollup,
            billing,
            basis,
            dollars,
            totals.total_tokens,
        ),
        sessions: merge_sessions(sessions, billing),
        allowances: rollup.allowances,
        over_allowance: rollup.over_allowance,
        spend_warn_usd: threshold,
        over_threshold: threshold > 0. && totals.cost > threshold,
        share_basis: basis,
        totals,
        api_equivalent: Some(api),
    })
}
