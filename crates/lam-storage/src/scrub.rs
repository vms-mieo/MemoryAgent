pub struct ScrubReport {
    pub scanned: usize,
    pub changed: usize,
}

const SCRUBBED_COLUMNS: &[(&str, &str)] = &[
    ("session_events", "sanitized_payload"),
    ("working_states", "state_json"),
    ("episodes", "abstract"),
    ("episodes", "summary"),
    ("memory_revisions", "content"),
    ("fact_assertions", "value_json"),
    ("document_chunks", "content"),
];
const INDEXED_COLUMNS: &[(&str, &str)] = &[
    ("episode_fts", "abstract"),
    ("episode_fts", "summary"),
    ("memory_fts", "content"),
    ("document_fts", "content"),
];

fn storage(error: rusqlite::Error) -> lam_core::LamError {
    lam_core::LamError::storage(error.to_string())
}

pub fn scrub_stored_text(
    conn: &mut rusqlite::Connection,
    dry_run: bool,
) -> Result<ScrubReport, lam_core::LamError> {
    let mut report = ScrubReport {
        scanned: 0,
        changed: 0,
    };
    conn.pragma_update(None, "secure_delete", "ON")
        .map_err(storage)?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage)?;
    for (table, column) in SCRUBBED_COLUMNS {
        let (scanned, changed) = scrub_column(&tx, table, column, dry_run)?;
        report.scanned += scanned;
        report.changed += changed;
    }
    let mut index_changes = 0;
    for (table, column) in INDEXED_COLUMNS {
        index_changes += scrub_column(&tx, table, column, dry_run)?.1;
    }
    if index_changes > 0 && !dry_run {
        for table in ["episode_fts", "memory_fts", "document_fts"] {
            tx.execute(
                &format!("INSERT INTO {table}({table}) VALUES ('optimize')"),
                [],
            )
            .map_err(storage)?;
        }
    }
    tx.commit().map_err(storage)?;
    if !dry_run && report.changed + index_changes > 0 {
        conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(storage)?;
        crate::db::harden_current_db(conn);
    }
    Ok(report)
}

fn scrub_column(
    conn: &rusqlite::Connection,
    table: &str,
    column: &str,
    dry_run: bool,
) -> Result<(usize, usize), lam_core::LamError> {
    let mut query = conn
        .prepare(&format!("SELECT rowid, {column} FROM {table}"))
        .map_err(storage)?;
    let rows: Vec<(i64, String)> = query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(storage)?
        .collect::<Result<_, _>>()
        .map_err(storage)?;
    let mut changed = 0;
    for (rowid, raw) in &rows {
        let Some(clean) = scrubbed(raw) else {
            continue;
        };
        changed += 1;
        if !dry_run {
            conn.execute(
                &format!("UPDATE {table} SET {column} = ?1 WHERE rowid = ?2"),
                rusqlite::params![clean, rowid],
            )
            .map_err(storage)?;
        }
    }
    Ok((rows.len(), changed))
}

fn scrubbed(raw: &str) -> Option<String> {
    let (clean, hits) = match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(value) => {
            let (clean, hits) = lam_core::secrets::scrub_json(value);
            (clean.to_string(), hits)
        }
        Err(_) => lam_core::secrets::scrub_text(raw),
    };
    (hits > 0).then_some(clean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;

    fn seeded_conn() -> rusqlite::Connection {
        let mut conn = open_in_memory(3000).expect("open memory");
        crate::migrations::apply_migrations(&mut conn).expect("migrate");
        conn.execute(
            "INSERT INTO projects (id, name, canonical_root, identity_hash, created_at) VALUES ('p1', 'demo', '/tmp/demo', 'h', '2026-01-01T00:00:00Z')",
            [],
        )
        .expect("project");
        conn.execute(
            "INSERT INTO sessions (id, project_id, agent_kind, external_session_id, started_at) VALUES ('s1', 'p1', 'cli', 'ext-1', '2026-01-01T00:00:00Z')",
            [],
        )
        .expect("session");
        let leaked = serde_json::json!({
            "tool_input": {
                "command": "K='oc_sk_000000000000_FAKEfakeFAKEfakeFAKEfakeFAKEfa'; curl https://x.example"
            }
        })
        .to_string();
        conn.execute(
            "INSERT INTO session_events (id, session_id, event_key, kind, sanitized_payload, created_at) VALUES ('e1', 's1', 'k1', 'tool.use', ?1, '2026-01-01T00:00:00Z')",
            rusqlite::params![leaked],
        )
        .expect("leaked event");
        let clean = serde_json::json!({"tool_input": {"command": "cargo test"}}).to_string();
        conn.execute(
            "INSERT INTO session_events (id, session_id, event_key, kind, sanitized_payload, created_at) VALUES ('e2', 's1', 'k2', 'tool.use', ?1, '2026-01-01T00:00:00Z')",
            rusqlite::params![clean],
        )
        .expect("clean event");
        conn
    }

    #[test]
    fn dry_run_changes_nothing() {
        let mut conn = seeded_conn();
        let report = scrub_stored_text(&mut conn, true).expect("scrub");
        assert_eq!(report.scanned, 2);
        assert_eq!(report.changed, 1);
        let raw: String = conn
            .query_row(
                "SELECT sanitized_payload FROM session_events WHERE id = 'e1'",
                [],
                |row| row.get(0),
            )
            .expect("row");
        assert!(raw.contains("oc_sk_000000000000"), "dry run keeps bytes");
    }

    #[test]
    fn scrub_rewrites_leaked_payload() {
        let mut conn = seeded_conn();
        let report = scrub_stored_text(&mut conn, false).expect("scrub");
        assert_eq!(report.scanned, 2);
        assert_eq!(report.changed, 1);
        let raw: String = conn
            .query_row(
                "SELECT sanitized_payload FROM session_events WHERE id = 'e1'",
                [],
                |row| row.get(0),
            )
            .expect("row");
        assert!(!raw.contains("oc_sk_"), "leak must be gone");
        assert!(raw.contains("[REDACTED:api-token]"));
        let clean: String = conn
            .query_row(
                "SELECT sanitized_payload FROM session_events WHERE id = 'e2'",
                [],
                |row| row.get(0),
            )
            .expect("row");
        assert!(clean.contains("cargo test"));
    }

    #[test]
    fn scrub_is_idempotent() {
        let mut conn = seeded_conn();
        scrub_stored_text(&mut conn, false).expect("first");
        let report = scrub_stored_text(&mut conn, false).expect("second");
        assert_eq!(report.changed, 0);
    }

    #[test]
    fn scrub_reaches_notes_memories_and_their_search_index() {
        let mut conn = seeded_conn();
        let leak = "PGPASSWORD=Zq7Rk2Lm9Xw4 psql";
        conn.execute_batch(&format!(
            "INSERT INTO episodes (id, session_id, abstract, summary, topics, quality)
                 VALUES ('ep1', 's1', '{leak}', '{leak}', 't', 0.5);
             INSERT INTO episode_fts (episode_id, abstract, summary, topics)
                 VALUES ('ep1', '{leak}', '{leak}', 't');
             INSERT INTO memory_fts (memory_id, content) VALUES ('m1', '{leak}');"
        ))
        .expect("seed");
        scrub_stored_text(&mut conn, false).expect("scrub");
        for (table, column) in [
            ("episodes", "summary"),
            ("episode_fts", "abstract"),
            ("memory_fts", "content"),
        ] {
            let text: String = conn
                .query_row(&format!("SELECT {column} FROM {table}"), [], |row| {
                    row.get(0)
                })
                .expect("text");
            assert_eq!(text, "PGPASSWORD=[REDACTED:credential] psql");
        }
        let found: i64 = conn
            .query_row(
                "SELECT count(*) FROM episode_fts WHERE episode_fts MATCH 'Zq7Rk2Lm9Xw4'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(found, 0);
    }
}
