//! Migration 0020: pre-existing killed tombstones are removed, not kept.

use sqlx::SqlitePool;

const MIGRATIONS: &[&str] = &[
    include_str!("../../../migrations/0001_init.sql"),
    include_str!("../../../migrations/0002_sessions.sql"),
    include_str!("../../../migrations/0003_device_codes.sql"),
    include_str!("../../../migrations/0004_issue_milestone.sql"),
    include_str!("../../../migrations/0005_notification_prefs.sql"),
    include_str!("../../../migrations/0006_digest_tracking.sql"),
    include_str!("../../../migrations/0007_cycle_projects.sql"),
    include_str!("../../../migrations/0008_agent_claims.sql"),
    include_str!("../../../migrations/0009_claim_intents.sql"),
    include_str!("../../../migrations/0010_agent_profiles.sql"),
    include_str!("../../../migrations/0011_chat.sql"),
    include_str!("../../../migrations/0012_chat_uploads.sql"),
    include_str!("../../../migrations/0013_chat_reads.sql"),
    include_str!("../../../migrations/0014_chat_push.sql"),
    include_str!("../../../migrations/0015_chat_message_state.sql"),
    include_str!("../../../migrations/0016_issue_list_indexes.sql"),
    include_str!("../../../migrations/0017_agent_sessions.sql"),
    include_str!("../../../migrations/0018_agent_hidden.sql"),
    include_str!("../../../migrations/0019_agent_parent_session.sql"),
];

/// Read migrations from the repository in filename order, stopping before the
/// named file so a migration can be tested against realistic pre-state.
fn migrations_before(stop: &str) -> Vec<String> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".sql") && name.as_str() < stop)
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|name| {
            std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../migrations")
                    .join(name),
            )
            .unwrap()
        })
        .collect()
}

/// BB-170: existing duplicate sessions on one name resolve to the most
/// recently active session. Claims from the displaced session stay in place
/// and the displaced id is recorded so it is discoverable, not silently lost.
#[tokio::test]
async fn migration_0028_resolves_duplicate_live_names_without_losing_claims() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = SqlitePool::connect(&format!(
        "sqlite://{}?mode=rwc",
        tmp.path().join("duplicate-names.db").display()
    ))
    .await
    .unwrap();
    for sql in migrations_before("0028") {
        sqlx::raw_sql(&sql).execute(&pool).await.unwrap();
    }

    sqlx::query(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (1, 'tester', 'Tester')",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO projects (id, key, name, next_number) VALUES (1, 'AGENT', 'Agent work', 3)",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (id, key) in [(1_i64, "AGENT-1"), (2_i64, "AGENT-2")] {
        sqlx::query(
            "INSERT INTO issues
                (id, key, project_id, title, created_at, updated_at)
             VALUES (?1, ?2, 1, 'duplicate name fixture',
                     '2026-11-09T08:00:00Z', '2026-11-09T08:00:00Z')",
        )
        .bind(id)
        .bind(key)
        .execute(&pool)
        .await
        .unwrap();
    }

    // The production shape: one name row already overwritten by the newest
    // registration, while the older session's claim is still attributed to it.
    sqlx::query(
        "INSERT INTO agent_sessions
            (agent_name, session_id, user_id, first_seen, last_seen)
         VALUES ('duplicate', 'ses_old', 1, '2026-11-09T08:00:00Z', '2026-11-09T08:10:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    for (issue_id, session_id, heartbeat) in [
        (1_i64, "ses_old", "2026-11-09T08:10:00Z"),
        (2_i64, "ses_new", "2026-11-09T09:30:00Z"),
    ] {
        sqlx::query(
            "INSERT INTO agent_claims
                (issue_id, claimed_by, agent_name, mode, session_id, state,
                 board_status, claimed_at, updated_at, last_heartbeat)
             VALUES (?1, 1, 'duplicate', 'exclusive', ?2, 'implementing',
                     'doing', '2026-11-09T08:00:00Z', ?3, ?3)",
        )
        .bind(issue_id)
        .bind(session_id)
        .bind(heartbeat)
        .execute(&pool)
        .await
        .unwrap();
    }

    sqlx::raw_sql(include_str!(
        "../../../migrations/0028_unique_live_agent_name.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    let holder: (String, String) = sqlx::query_as(
        "SELECT session_id, last_seen FROM agent_sessions WHERE agent_name = 'duplicate'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(holder.0, "ses_new", "newest session must hold the name");
    assert_eq!(holder.1, "2026-11-09T09:30:00Z");

    let claims: Vec<(i64, String)> = sqlx::query_as(
        "SELECT issue_id, session_id FROM agent_claims
          WHERE agent_name = 'duplicate' ORDER BY issue_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        claims,
        vec![(1, "ses_old".to_string()), (2, "ses_new".to_string())],
        "no claim may be dropped or reattributed"
    );

    let conflicts: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT agent_name, session_id, holder_session_id
           FROM agent_name_conflicts",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        conflicts,
        vec![(
            "duplicate".to_string(),
            "ses_old".to_string(),
            "ses_new".to_string()
        )],
        "the displaced session must stay discoverable"
    );
}

#[tokio::test]
async fn migration_0029_keeps_one_name_per_session_and_preserves_claims() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = SqlitePool::connect(&format!(
        "sqlite://{}?mode=rwc",
        tmp.path().join("one-name-per-session.db").display()
    ))
    .await
    .unwrap();
    for sql in migrations_before("0029") {
        sqlx::raw_sql(&sql).execute(&pool).await.unwrap();
    }

    sqlx::query(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (1, 'tester', 'Tester')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO projects (id, key, name, next_number) VALUES (1, 'AGENT', 'Agent work', 4)",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (id, key) in [(1_i64, "AGENT-1"), (2_i64, "AGENT-2"), (3_i64, "AGENT-3")] {
        sqlx::query(
            "INSERT INTO issues
                (id, key, project_id, title, created_at, updated_at)
             VALUES (?1, ?2, 1, 'multi-name fixture',
                     '2026-11-10T05:00:00Z', '2026-11-10T05:00:00Z')",
        )
        .bind(id)
        .bind(key)
        .execute(&pool)
        .await
        .unwrap();
    }

    // Two sessions with accumulated names. "ses_multi" has a claim under the
    // older name; "ses_claims" has a claim under each name, so its extra must
    // stay registered even though it loses the ranking.
    for (name, session_id, last_seen) in [
        ("study pwa", "ses_multi", "2026-11-10T05:00:00Z"),
        ("doughcartographer", "ses_multi", "2026-11-10T06:30:00Z"),
        ("butter crumb", "ses_claims", "2026-11-10T07:00:00Z"),
        ("doughy dynamo", "ses_claims", "2026-11-10T08:00:00Z"),
        ("keeper", "ses_single", "2026-11-10T09:00:00Z"),
    ] {
        sqlx::query(
            "INSERT INTO agent_sessions
                (agent_name, session_id, user_id, first_seen, last_seen)
             VALUES (?1, ?2, 1, '2026-11-10T05:00:00Z', ?3)",
        )
        .bind(name)
        .bind(session_id)
        .bind(last_seen)
        .execute(&pool)
        .await
        .unwrap();
    }

    for (issue_id, name, session_id, heartbeat) in [
        (1_i64, "study pwa", "ses_multi", "2026-11-10T05:30:00Z"),
        (2_i64, "butter crumb", "ses_claims", "2026-11-10T07:30:00Z"),
        (3_i64, "doughy dynamo", "ses_claims", "2026-11-10T08:30:00Z"),
    ] {
        sqlx::query(
            "INSERT INTO agent_claims
                (issue_id, claimed_by, agent_name, mode, session_id, state,
                 board_status, claimed_at, updated_at, last_heartbeat)
             VALUES (?1, 1, ?2, 'exclusive', ?3, 'implementing',
                     'doing', '2026-11-10T05:00:00Z', ?4, ?4)",
        )
        .bind(issue_id)
        .bind(name)
        .bind(session_id)
        .bind(heartbeat)
        .execute(&pool)
        .await
        .unwrap();
    }

    sqlx::raw_sql(include_str!(
        "../../../migrations/0029_one_name_per_session.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    let multi: Vec<String> = sqlx::query_scalar(
        "SELECT agent_name FROM agent_sessions WHERE session_id = 'ses_multi' ORDER BY agent_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        multi,
        vec!["study pwa".to_string()],
        "the claimed name must win over the newer claimless name"
    );
    let dropped: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agent_sessions WHERE agent_name = 'doughcartographer'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(dropped, 0, "the claimless extra row must be deleted");

    let claim_backed: Vec<String> = sqlx::query_scalar(
        "SELECT agent_name FROM agent_sessions WHERE session_id = 'ses_claims' ORDER BY agent_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        claim_backed,
        vec!["butter crumb".to_string(), "doughy dynamo".to_string()],
        "an extra name that still holds a claim must not be orphaned"
    );

    let keeper: String =
        sqlx::query_scalar("SELECT agent_name FROM agent_sessions WHERE session_id = 'ses_single'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(keeper, "keeper");

    let audit: Vec<(String, String, String, i64, i64)> = sqlx::query_as(
        "SELECT session_id, dropped_name, kept_name, claims_on_dropped, dropped
           FROM agent_session_conflicts
          ORDER BY session_id, dropped_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        audit,
        vec![
            (
                "ses_claims".to_string(),
                "butter crumb".to_string(),
                "doughy dynamo".to_string(),
                1,
                0
            ),
            (
                "ses_multi".to_string(),
                "doughcartographer".to_string(),
                "study pwa".to_string(),
                0,
                1
            ),
        ],
        "every resolved extra must be recorded with whether it was dropped"
    );

    let claims: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_claims")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(claims, 3, "no claim may be dropped or reattributed");
}

#[tokio::test]
async fn migration_removes_pre_existing_killed_rows_and_keeps_audit() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = SqlitePool::connect(&format!(
        "sqlite://{}?mode=rwc",
        tmp.path().join("migrations.db").display()
    ))
    .await
    .unwrap();
    for sql in MIGRATIONS {
        sqlx::raw_sql(sql).execute(&pool).await.unwrap();
    }

    sqlx::query(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (1, 'tester', 'Tester')",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO chat_messages
            (room_id, author_member, author_display, author_kind, body, created_at)
         VALUES (1, 'human:tester', 'tester', 'human', 'hello ghosts', '2026-11-08T10:02:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Two legacy BB-143/BB-146 killed tombstones, each with a profile, hidden
    // flag, push, push subscription and read cursor. A scalar subquery would
    // only clean the first name, so this fixture guards the row-set form.
    for (name, session_id, killed_at) in [
        ("ghost-one", "ses_ghost_one", "2026-11-08T10:05:00Z"),
        ("ghost-two", "ses_ghost_two", "2026-11-08T10:06:00Z"),
    ] {
        sqlx::query(
            "INSERT INTO agent_sessions
                (agent_name, session_id, user_id, first_seen, last_seen, killed, killed_by, killed_at)
             VALUES (?1, ?2, 1, '2026-11-08T10:00:00Z', '2026-11-08T10:00:00Z', 1, 1, ?3)",
        )
        .bind(name)
        .bind(session_id)
        .bind(killed_at)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO agent_profiles (user_id, agent_name, message, updated_at)
             VALUES (1, ?1, 'killed but still here', '2026-11-08T10:00:00Z')",
        )
        .bind(name)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO agent_hidden (agent_name, hidden_by, hidden_at)
             VALUES (?1, 1, '2026-11-08T10:01:00Z')",
        )
        .bind(name)
        .execute(&pool)
        .await
        .unwrap();
        let member = format!("agent:{name}");
        sqlx::query(
            "INSERT INTO chat_pushes (user_id, member, room_id, message_id, kind, created_at)
             VALUES (1, ?1, 1, 1, 'dm', '2026-11-08T10:02:00Z')",
        )
        .bind(&member)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO chat_push_subs (user_id, member, room_id, created_at)
             VALUES (1, ?1, 1, '2026-11-08T10:02:00Z')",
        )
        .bind(&member)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO chat_reads (room_id, member, last_read_message_id, updated_at)
             VALUES (1, ?1, 1, '2026-11-08T10:02:00Z')",
        )
        .bind(&member)
        .execute(&pool)
        .await
        .unwrap();
    }

    // A live agent must survive the cleanup.
    sqlx::query(
        "INSERT INTO agent_sessions
            (agent_name, session_id, user_id, first_seen, last_seen, killed)
         VALUES ('keeper', 'ses_keeper', 1, '2026-11-08T10:00:00Z', '2026-11-08T10:00:00Z', 0)",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::raw_sql(include_str!(
        "../../../migrations/0020_agent_removal_and_pause.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    for (name, killed_at) in [
        ("ghost-one", "2026-11-08T10:05:00Z"),
        ("ghost-two", "2026-11-08T10:06:00Z"),
    ] {
        let sessions: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_sessions WHERE agent_name = ?1")
                .bind(name)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(sessions, 0, "{name}: killed session row survived");
        let profiles: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_profiles WHERE agent_name = ?1")
                .bind(name)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(profiles, 0, "{name}: killed profile survived");
        let hidden: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_hidden WHERE agent_name = ?1")
                .bind(name)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(hidden, 0, "{name}: killed hidden flag survived");
        let member = format!("agent:{name}");
        let pushes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_pushes WHERE member = ?1")
            .bind(&member)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(pushes, 0, "{name}: killed chat push survived");
        let subs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_push_subs WHERE member = ?1")
            .bind(&member)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(subs, 0, "{name}: killed push subscription survived");
        let reads: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_reads WHERE member = ?1")
            .bind(&member)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(reads, 0, "{name}: killed read cursor survived");

        let audit: (String, i64, String) = sqlx::query_as(
            "SELECT reason, removed_by, removed_at FROM agent_removals WHERE agent_name = ?1",
        )
        .bind(name)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(audit.0.contains("pre-existing killed row"));
        assert_eq!(audit.1, 1, "{name}: killer");
        assert_eq!(audit.2, killed_at, "{name}: removal time");
    }

    let keeper: (i64, i64) =
        sqlx::query_as("SELECT paused, killed FROM agent_sessions WHERE agent_name = 'keeper'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(keeper, (0, 0));
}

/// BB-215: the one attribution written under a borrowed MCP session is
/// corrected, and an unrelated row with the same id fields but another repo is
/// not touched.
#[tokio::test]
async fn migration_0031_repairs_borrowed_commit_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = SqlitePool::connect(&format!(
        "sqlite://{}?mode=rwc",
        tmp.path().join("commit-identity.db").display()
    ))
    .await
    .unwrap();
    for sql in migrations_before("0031") {
        sqlx::raw_sql(&sql).execute(&pool).await.unwrap();
    }

    sqlx::query(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (1, 'tester', 'Tester')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO projects (id, key, name, next_number) VALUES (1, 'COMMIT', 'Commit', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO issues
            (id, key, project_id, title, created_at, updated_at)
         VALUES (1, 'BB-199', 1, 'borrowed identity', '2026-11-10T10:00:00Z',
                 '2026-11-10T10:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let sha = "9e7dfddb0d4a0866e682f5cb578ce54b722fa0e2";
    for (id, repo, agent, session) in [
        (
            3_i64,
            "Breadway/breadboard",
            "ciabatta captain",
            "ses_e3af688a2ffeVHhZrE50ZBqNu6",
        ),
        (
            4_i64,
            "Breadway/other",
            "ciabatta captain",
            "ses_e3af688a2ffeVHhZrE50ZBqNu6",
        ),
    ] {
        sqlx::query(
            "INSERT INTO commit_attribution
                (id, repo, sha, issue_id, issue_key, agent_name, session_id,
                 orchestrator, orchestrator_session_id, model, provider,
                 model_source, created_at, updated_at)
             VALUES (?1, ?2, ?3, 1, 'BB-199', ?4, ?5, 'study steward',
                     'ses_e40fdf71dffeMli12lMmM0XVAF',
                     'deepseek-v4.1-flash', 'opencode-go', 'session',
                     '2026-11-10T11:03:58Z', '2026-11-10T11:03:58Z')",
        )
        .bind(id)
        .bind(repo)
        .bind(sha)
        .bind(agent)
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, at)
         VALUES (1, 'commit', NULL,
                 'Breadway/breadboard@9e7dfddb0d by ciabatta captain (opencode-go/deepseek-v4.1-flash)',
                 'breadboard', '2026-11-10T11:03:58Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::raw_sql(include_str!(
        "../../../migrations/0031_repair_commit_attribution.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    let identity: (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT agent_name, session_id, orchestrator, orchestrator_session_id
           FROM commit_attribution WHERE id = 3",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(identity.0, "buttered crumpet");
    assert_eq!(
        identity.1.as_deref(),
        Some("ses_e3afa697affepTJpGLIu9XZcvz")
    );
    assert_eq!(identity.2, None, "the borrowed orchestrator must be cleared");
    assert_eq!(
        identity.3, None,
        "the borrowed orchestrator session must be cleared"
    );

    let model: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT model, provider FROM commit_attribution WHERE id = 3")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        model.0.as_deref(),
        Some("deepseek-v4.1-flash"),
        "the model was correct and must survive the repair"
    );
    assert_eq!(model.1.as_deref(), Some("opencode-go"));

    let decoy: (String, Option<String>) = sqlx::query_as(
        "SELECT agent_name, orchestrator FROM commit_attribution WHERE id = 4",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(decoy.0, "ciabatta captain", "another repo must not be repaired");
    assert_eq!(decoy.1.as_deref(), Some("study steward"));

    let activity: String =
        sqlx::query_scalar("SELECT new_value FROM sync_log WHERE field = 'commit'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(activity.contains("by buttered crumpet"), "{activity}");
    assert!(!activity.contains("ciabatta captain"), "{activity}");
}

/// BB-225: the two further attributions written under the same borrowed
/// session are corrected to the claiming agent, and decoy rows in another
/// repo or with another sha are not touched.
#[tokio::test]
async fn migration_0038_repairs_the_remaining_borrowed_commit_identities() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = SqlitePool::connect(&format!(
        "sqlite://{}?mode=rwc",
        tmp.path().join("commit-identity-0038.db").display()
    ))
    .await
    .unwrap();
    for sql in migrations_before("0038") {
        sqlx::raw_sql(&sql).execute(&pool).await.unwrap();
    }

    sqlx::query(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (1, 'tester', 'Tester')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO projects (id, key, name, next_number) VALUES (1, 'COMMIT', 'Commit', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (id, key) in [(1_i64, "BB-198"), (2_i64, "BB-206")] {
        sqlx::query(
            "INSERT INTO issues
                (id, key, project_id, title, created_at, updated_at)
             VALUES (?1, ?2, 1, 'borrowed identity', '2026-11-10T10:00:00Z',
                     '2026-11-10T10:00:00Z')",
        )
        .bind(id)
        .bind(key)
        .execute(&pool)
        .await
        .unwrap();
    }

    let borrowed = "ses_e3af688a2ffeVHhZrE50ZBqNu6";
    // (id, repo, sha, issue_id, issue_key, agent, model)
    let rows = [
        (
            4_i64,
            "Breadway/breadboard",
            "9919ea3baf22b511b1f5a29ada7c9b6eababc8b1",
            1_i64,
            "BB-198",
            "ciabatta captain",
            "deepseek-v4.1-flash",
        ),
        (
            5_i64,
            "Breadway/breadboard",
            "0d4f7cfe7112867e39f7ce8e340d23da65102c7b",
            2_i64,
            "BB-206",
            "crumb cartographer",
            "opencode-go/deepseek-v4.1-flash",
        ),
        // Decoys: right ids, but another repo, another sha, or another agent.
        (
            6_i64,
            "Breadway/other",
            "9919ea3baf22b511b1f5a29ada7c9b6eababc8b1",
            1_i64,
            "BB-198",
            "ciabatta captain",
            "deepseek-v4.1-flash",
        ),
        (
            7_i64,
            "Breadway/breadboard",
            "11119ea3baf22b511b1f5a29ada7c9b6eababc8b1",
            1_i64,
            "BB-198",
            "ciabatta captain",
            "deepseek-v4.1-flash",
        ),
        (
            8_i64,
            "Breadway/breadboard",
            "0d4f7cfe7112867e39f7ce8e340d23da65102c7c",
            2_i64,
            "BB-206",
            "someone else",
            "opencode-go/deepseek-v4.1-flash",
        ),
    ];
    for (id, repo, sha, issue_id, issue_key, agent, model) in rows {
        sqlx::query(
            "INSERT INTO commit_attribution
                (id, repo, sha, issue_id, issue_key, agent_name, session_id,
                 orchestrator, orchestrator_session_id, model, provider,
                 model_source, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'study steward',
                     'ses_e40fdf71dffeMli12lMmM0XVAF',
                     ?8, 'opencode-go', 'session',
                     '2026-11-10T11:08:10Z', '2026-11-10T11:08:10Z')",
        )
        .bind(id)
        .bind(repo)
        .bind(sha)
        .bind(issue_id)
        .bind(issue_key)
        .bind(agent)
        .bind(borrowed)
        .bind(model)
        .execute(&pool)
        .await
        .unwrap();
    }
    for (issue_id, value) in [
        (
            1_i64,
            "Breadway/breadboard@9919ea3baf by ciabatta captain (opencode-go/deepseek-v4.1-flash)",
        ),
        (
            2_i64,
            "Breadway/breadboard@0d4f7cfe71 by crumb cartographer (opencode-go/deepseek-v4.1-flash)",
        ),
    ] {
        sqlx::query(
            "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, at)
             VALUES (?1, 'commit', NULL, ?2, 'breadboard', '2026-11-10T11:08:10Z')",
        )
        .bind(issue_id)
        .bind(value)
        .execute(&pool)
        .await
        .unwrap();
    }

    sqlx::raw_sql(include_str!(
        "../../../migrations/0038_repair_commit_attribution_rows.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    for (id, model) in [
        (4_i64, "deepseek-v4.1-flash"),
        (5_i64, "opencode-go/deepseek-v4.1-flash"),
    ] {
        let identity: (String, Option<String>, Option<String>, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT agent_name, session_id, orchestrator, orchestrator_session_id, model
                   FROM commit_attribution WHERE id = ?1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(identity.0, "buttered crumpet", "row {id} agent");
        assert_eq!(
            identity.1.as_deref(),
            Some("ses_e3afa697affepTJpGLIu9XZcvz"),
            "row {id} session"
        );
        assert_eq!(identity.2, None, "row {id}: borrowed orchestrator cleared");
        assert_eq!(identity.3, None, "row {id}: borrowed orchestrator session cleared");
        assert_eq!(
            identity.4.as_deref(),
            Some(model),
            "row {id}: the model was correct and must survive"
        );
    }

    for (id, agent) in [
        (6_i64, "ciabatta captain"),
        (7_i64, "ciabatta captain"),
        (8_i64, "someone else"),
    ] {
        let decoy: (String, Option<String>) = sqlx::query_as(
            "SELECT agent_name, orchestrator FROM commit_attribution WHERE id = ?1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(decoy.0, agent, "decoy row {id} must not be repaired");
        assert_eq!(decoy.1.as_deref(), Some("study steward"), "decoy row {id}");
    }

    let activities: Vec<String> = sqlx::query_scalar(
        "SELECT new_value FROM sync_log WHERE field = 'commit' ORDER BY issue_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(activities.len(), 2);
    for activity in &activities {
        assert!(activity.contains("by buttered crumpet"), "{activity}");
        assert!(!activity.contains("ciabatta captain"), "{activity}");
        assert!(!activity.contains("crumb cartographer"), "{activity}");
    }
}

/// BB-335: migration 0045 drops the dead kill columns, enforces enum values on
/// new writes, and normalizes stored timestamps to fixed-width UTC with Z.
#[tokio::test]
async fn migration_0045_drops_dead_columns_guards_enums_and_normalizes_timestamps() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = SqlitePool::connect(&format!(
        "sqlite://{}?mode=rwc",
        tmp.path().join("schema-hygiene.db").display()
    ))
    .await
    .unwrap();
    for sql in migrations_before("0045") {
        sqlx::raw_sql(&sql).execute(&pool).await.unwrap();
    }

    sqlx::query(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (1, 'tester', 'Tester')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO projects (id, key, name, next_number) VALUES (1, 'SCHEMA', 'Schema', 3)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO issues
            (id, key, project_id, title, created_at, updated_at)
         VALUES (1, 'SCHEMA-1', 1, 'mixed timestamps',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00.123456+00:00')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO agent_sessions
            (agent_name, first_seen, last_seen, killed, killed_by, killed_at)
         VALUES ('legacy', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00.5Z',
                 1, 1, '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO agent_events (agent_name, kind, at)
         VALUES ('legacy', 'state_change', '2026-01-01T00:00:00.987654+00:00')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, at)
         VALUES (1, 'title', NULL, 'mixed timestamps', 'breadboard',
                 '2026-01-01T00:00:00+00:00')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO issue_sessions
            (issue_id, session_id, agent_name, first_seen, last_seen, last_state)
         VALUES (1, 'ses_legacy', 'legacy', '2026-01-01T00:00:00Z',
                 '2026-01-01T00:00:00.25+00:00', 'implementing')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO handoff_notes
            (issue_id, session_id, agent_name, mode, state, note, created_at)
         VALUES (1, 'ses_legacy', 'legacy', 'exclusive', 'awaiting-review',
                 'done: test', '2026-01-01T00:00:00+00:00')",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::raw_sql(include_str!("../../../migrations/0045_schema_hygiene.sql"))
        .execute(&pool)
        .await
        .unwrap();

    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('agent_sessions')")
            .fetch_all(&pool)
            .await
            .unwrap();
    for gone in ["killed", "killed_by", "killed_at"] {
        assert!(
            !columns.iter().any(|c| c == gone),
            "{gone} should be dropped"
        );
    }
    let sessions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agent_sessions WHERE agent_name = 'legacy'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        sessions, 1,
        "dropping kill columns must keep the session row"
    );

    let (created_at, updated_at): (String, String) =
        sqlx::query_as("SELECT created_at, updated_at FROM issues WHERE id = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(created_at, "2026-01-01T00:00:00.000000000Z");
    assert_eq!(updated_at, "2026-01-01T00:00:00.123000000Z");

    let (first_seen, last_seen): (String, String) = sqlx::query_as(
        "SELECT first_seen, last_seen FROM agent_sessions WHERE agent_name = 'legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(first_seen, "2026-01-01T00:00:00.000000000Z");
    assert_eq!(last_seen, "2026-01-01T00:00:00.500000000Z");

    let event_at: String =
        sqlx::query_scalar("SELECT at FROM agent_events WHERE agent_name = 'legacy'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(event_at, "2026-01-01T00:00:00.988000000Z");
    let sync_at: String = sqlx::query_scalar("SELECT at FROM sync_log WHERE field = 'title'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sync_at, "2026-01-01T00:00:00.000000000Z");
    let (session_first, session_last, last_state): (String, String, Option<String>) =
        sqlx::query_as(
            "SELECT first_seen, last_seen, last_state FROM issue_sessions
          WHERE issue_id = 1 AND session_id = 'ses_legacy'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(session_first, "2026-01-01T00:00:00.000000000Z");
    assert_eq!(session_last, "2026-01-01T00:00:00.250000000Z");
    assert_eq!(last_state.as_deref(), Some("implementing"));
    let handoff_created: String =
        sqlx::query_scalar("SELECT created_at FROM handoff_notes WHERE session_id = 'ses_legacy'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(handoff_created, "2026-01-01T00:00:00.000000000Z");

    let bad_status = sqlx::query(
        "INSERT INTO issues (key, project_id, title, status, created_at, updated_at)
         VALUES ('SCHEMA-2', 1, 'bad', 'bogus', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(
        bad_status
            .to_string()
            .contains("invalid enum value in issues"),
        "{bad_status}"
    );
    let bad_update = sqlx::query("UPDATE issues SET status = 'bogus' WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap_err();
    assert!(
        bad_update
            .to_string()
            .contains("invalid enum value in issues"),
        "{bad_update}"
    );
    let bad_claim = sqlx::query(
        "INSERT INTO agent_claims
            (issue_id, claimed_by, agent_name, mode, claimed_at, updated_at, last_heartbeat)
         VALUES (1, 1, 'legacy', 'bogus', '2026-01-01T00:00:00Z',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(
        bad_claim
            .to_string()
            .contains("invalid enum value in agent_claims"),
        "{bad_claim}"
    );
    let bad_handoff_mode = sqlx::query(
        "INSERT INTO handoff_notes
            (issue_id, session_id, agent_name, mode, state, note, created_at)
         VALUES (1, 'ses_legacy', 'legacy', 'bogus', 'done', 'x',
                 '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(
        bad_handoff_mode
            .to_string()
            .contains("invalid enum value in handoff_notes"),
        "{bad_handoff_mode}"
    );
    let bad_handoff_state = sqlx::query(
        "INSERT INTO handoff_notes
            (issue_id, session_id, agent_name, mode, state, note, created_at)
         VALUES (1, 'ses_legacy', 'legacy', 'intent', 'bogus', 'x',
                 '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(
        bad_handoff_state
            .to_string()
            .contains("invalid enum value in handoff_notes"),
        "{bad_handoff_state}"
    );
    let bad_handoff_update =
        sqlx::query("UPDATE handoff_notes SET state = 'bogus' WHERE session_id = 'ses_legacy'")
            .execute(&pool)
            .await
            .unwrap_err();
    assert!(
        bad_handoff_update
            .to_string()
            .contains("invalid enum value in handoff_notes"),
        "{bad_handoff_update}"
    );
    sqlx::query(
        "UPDATE handoff_notes SET mode = 'intent', state = 'done'
          WHERE session_id = 'ses_legacy'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let bad_session_state = sqlx::query(
        "INSERT INTO issue_sessions
            (issue_id, session_id, agent_name, first_seen, last_seen, last_state)
         VALUES (1, 'ses_bad', 'legacy', '2026-01-01T00:00:00Z',
                 '2026-01-01T00:00:00Z', 'bogus')",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(
        bad_session_state
            .to_string()
            .contains("invalid enum value in issue_sessions"),
        "{bad_session_state}"
    );
    let bad_session_update = sqlx::query(
        "UPDATE issue_sessions SET last_state = 'bogus'
          WHERE issue_id = 1 AND session_id = 'ses_legacy'",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(
        bad_session_update
            .to_string()
            .contains("invalid enum value in issue_sessions"),
        "{bad_session_update}"
    );
    sqlx::query(
        "UPDATE issue_sessions SET last_state = 'blocked'
          WHERE issue_id = 1 AND session_id = 'ses_legacy'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO issue_sessions
            (issue_id, session_id, agent_name, first_seen, last_seen, last_state)
         VALUES (1, 'ses_null', 'legacy', '2026-01-01T00:00:00Z',
                 '2026-01-01T00:00:00Z', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let handoff_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM handoff_notes WHERE session_id = 'ses_legacy'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(handoff_rows, 1, "valid handoff row must be preserved");
    let (handoff_mode, handoff_state): (String, String) =
        sqlx::query_as("SELECT mode, state FROM handoff_notes WHERE session_id = 'ses_legacy'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(handoff_mode, "intent");
    assert_eq!(handoff_state, "done");

    sqlx::query(
        "INSERT INTO issues (key, project_id, title, status, priority, created_at, updated_at)
         VALUES ('SCHEMA-2', 1, 'valid', 'todo', 'high',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
}

/// BB-389: projects that are already shared get a channel, existing rooms are
/// untouched, and a room that already uses the project's name keeps it.
#[tokio::test]
async fn migration_0049_gives_shared_projects_a_channel() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = SqlitePool::connect(&format!(
        "sqlite://{}?mode=rwc",
        tmp.path().join("project-channels.db").display()
    ))
    .await
    .unwrap();
    for sql in migrations_before("0049") {
        sqlx::raw_sql(&sql).execute(&pool).await.unwrap();
    }
    sqlx::raw_sql(
        "INSERT INTO users (id, forgejo_id, login, display_name)
         VALUES (1, 1, 'owner', 'Owner'), (2, 2, 'friend', 'Friend');
         INSERT INTO projects (id, key, name, owner_id)
         VALUES (1, 'BOS', 'Bread OS', 1), (2, 'SOLO', 'Solo', 1), (3, 'PLANS', 'Plans', 1);
         INSERT INTO project_shares (project_id, user_id, role, created_at)
         VALUES (1, 2, 'editor', '2026-12-01T00:00:00Z'), (3, 2, 'viewer', '2026-12-01T00:00:00Z');
         INSERT INTO chat_rooms (kind, name, created_at)
         VALUES ('room', 'plans', '2026-12-01T00:00:00.000000000Z'),
                ('room', 'plans-project-3', '2026-12-01T00:00:00.000000000Z');",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::raw_sql(include_str!("../../../migrations/0049_project_channels.sql"))
        .execute(&pool)
        .await
        .unwrap();

    let rooms: Vec<(String, Option<i64>)> =
        sqlx::query_as("SELECT name, project_id FROM chat_rooms ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rooms,
        [
            ("lobby".to_string(), None),
            ("plans".to_string(), None),
            ("plans-project-3".to_string(), None),
            ("bos".to_string(), Some(1)),
            ("plans_project_3".to_string(), Some(3)),
        ]
    );
}
