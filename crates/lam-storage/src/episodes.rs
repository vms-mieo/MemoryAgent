use chrono::DateTime;
use chrono::Utc;
use rusqlite::OptionalExtension;

#[derive(Debug, Clone)]
pub struct EpisodeHit {
    pub episode_id: String,
    pub session_id: String,
    pub abstract_text: String,
    pub snippet: String,
    pub topics: String,
    pub rank: f64,
}

fn fallback_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .take(10)
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" OR "))
    }
}

pub fn search_episodes(
    conn: &rusqlite::Connection,
    project_id: &lam_core::ProjectId,
    query: &str,
    limit: usize,
    now: DateTime<Utc>,
) -> Result<Vec<EpisodeHit>, lam_core::LamError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(lam_core::LamError::validation(
            "E_QUERY_INVALID",
            "query must not be empty".to_string(),
        ));
    }
    if limit == 0 || limit > 100 {
        return Err(lam_core::LamError::validation(
            "E_LIMIT_INVALID",
            "limit must be within 1 and 100".to_string(),
        ));
    }
    match search_episodes_fts(conn, project_id, trimmed, limit as i64, now) {
        Ok(hits) if !hits.is_empty() => Ok(hits),
        Ok(_) => match fallback_query(trimmed) {
            Some(fallback) if fallback != trimmed => {
                search_episodes_fts(conn, project_id, &fallback, limit as i64, now)
            }
            _ => Ok(Vec::new()),
        },
        Err(e) if crate::db::is_retryable_message(&e.to_string()) => Err(e),
        Err(original) => {
            if let Some(fallback) = fallback_query(trimmed) {
                search_episodes_fts(conn, project_id, &fallback, limit as i64, now)
                    .map_err(|_| original)
            } else {
                Err(original)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecalledEpisode {
    pub episode_id: String,
    pub abstract_text: String,
    pub summary: String,
    pub topics: String,
    pub session_started_at: String,
}

const RECALL_CANDIDATE_POOL: usize = 20;
const RECALL_COLUMNS: &str = "e.id, e.abstract, e.summary, e.topics, s.started_at";
const RECALL_FILTER: &str = "s.project_id = ?1
               AND e.topics <> 'session-end'
               AND COALESCE(s.external_session_id, '') <> ?2
               AND (e.expires_at IS NULL OR e.expires_at > ?3)";

fn recalled_from_row(row: &rusqlite::Row) -> Result<RecalledEpisode, rusqlite::Error> {
    Ok(RecalledEpisode {
        episode_id: row.get(0)?,
        abstract_text: row.get(1)?,
        summary: row.get(2)?,
        topics: row.get(3)?,
        session_started_at: row.get(4)?,
    })
}

pub fn recall_episodes(
    conn: &rusqlite::Connection,
    project_id: &lam_core::ProjectId,
    query: &str,
    exclude_external_session: &str,
    limit: usize,
    now: DateTime<Utc>,
) -> Result<Vec<RecalledEpisode>, lam_core::LamError> {
    let storage = |e: rusqlite::Error| lam_core::LamError::storage(e.to_string());
    let project = project_id.to_string_value();
    let stamp = now.to_rfc3339();
    let mut candidates: Vec<RecalledEpisode> = Vec::new();
    if !query.trim().is_empty() {
        let matched = search_episodes(conn, project_id, query, RECALL_CANDIDATE_POOL, now)
            .unwrap_or_default();
        let mut by_id = conn
            .prepare(&format!(
                "SELECT {RECALL_COLUMNS} FROM episodes e JOIN sessions s ON s.id = e.session_id
                 WHERE {RECALL_FILTER} AND e.id = ?4"
            ))
            .map_err(storage)?;
        for hit in matched {
            let found = by_id
                .query_row(
                    rusqlite::params![project, exclude_external_session, stamp, hit.episode_id],
                    recalled_from_row,
                )
                .optional()
                .map_err(storage)?;
            candidates.extend(found);
        }
    }
    let mut recent = conn
        .prepare(&format!(
            "SELECT {RECALL_COLUMNS} FROM episodes e JOIN sessions s ON s.id = e.session_id
             WHERE {RECALL_FILTER} ORDER BY e.rowid DESC LIMIT ?4"
        ))
        .map_err(storage)?;
    let rows = recent
        .query_map(
            rusqlite::params![
                project,
                exclude_external_session,
                stamp,
                RECALL_CANDIDATE_POOL as i64
            ],
            recalled_from_row,
        )
        .map_err(storage)?;
    for row in rows {
        candidates.push(row.map_err(storage)?);
    }
    let mut out: Vec<RecalledEpisode> = Vec::new();
    for candidate in candidates {
        if out.len() >= limit {
            break;
        }
        let duplicate = out.iter().any(|kept| {
            kept.episode_id == candidate.episode_id || kept.abstract_text == candidate.abstract_text
        });
        if !duplicate {
            out.push(candidate);
        }
    }
    Ok(out)
}

fn search_episodes_fts(
    conn: &rusqlite::Connection,
    project_id: &lam_core::ProjectId,
    fts_query: &str,
    limit: i64,
    now: DateTime<Utc>,
) -> Result<Vec<EpisodeHit>, lam_core::LamError> {
    let mut stmt = conn
        .prepare(
            "SELECT e.id, e.session_id, e.abstract, e.topics,
                    snippet(episode_fts, 2, '<<', '>>', '...', 24),
                    bm25(episode_fts)
             FROM episode_fts
             JOIN episodes e ON e.id = episode_fts.episode_id
             JOIN sessions s ON s.id = e.session_id
             WHERE episode_fts MATCH ?1 AND s.project_id = ?2
               AND (e.expires_at IS NULL OR e.expires_at > ?3)
             ORDER BY bm25(episode_fts)
             LIMIT ?4",
        )
        .map_err(|e| lam_core::LamError::storage(e.to_string()))?;
    let rows = stmt
        .query_map(
            rusqlite::params![
                fts_query,
                project_id.to_string_value(),
                now.to_rfc3339(),
                limit,
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, f64>(5)?,
                ))
            },
        )
        .map_err(|e| lam_core::LamError::storage(e.to_string()))?;
    let mut out = Vec::new();
    for row in rows {
        let tuple = row.map_err(|e| lam_core::LamError::storage(e.to_string()))?;
        out.push(EpisodeHit {
            episode_id: tuple.0,
            session_id: tuple.1,
            abstract_text: tuple.2,
            snippet: tuple.4.unwrap_or_default(),
            topics: tuple.3,
            rank: tuple.5,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn migrated_conn() -> rusqlite::Connection {
        let mut conn = crate::db::open_in_memory(3000).expect("open memory");
        crate::migrations::apply_migrations(&mut conn).expect("migrate");
        conn
    }

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 2, 9, 0, 0)
            .single()
            .expect("fixed time")
    }

    #[test]
    fn episode_search_finds_checkpoint_summaries() {
        let mut conn = migrated_conn();
        let dir = tempfile::tempdir().expect("tempdir");
        let leaked = Box::leak(Box::new(dir));
        let project_id =
            crate::projects::resolve_or_create(&mut conn, leaked.path(), Some("ep-proj"), at())
                .expect("project")
                .id;
        let raw = serde_json::json!({
            "schema_version": 1,
            "host": "claude-code",
            "event_type": "session.checkpoint",
            "external_session_id": "s-ep-1",
            "event_id": "checkpoint-s-ep-1",
            "cwd": leaked.path().to_string_lossy(),
            "git_branch": null,
            "timestamp": "2026-11-02T09:00:00Z",
            "payload": {
                "trigger": "auto",
                "current_task": "Wire worker deployment config",
                "blockers": ["Waiting on staging credentials"],
            },
        });
        let mut event: lam_core::NormalizedEvent = serde_json::from_value(raw).expect("event");
        crate::capture::ingest_normalized(&mut conn, &mut event, 365, at()).expect("ingest");
        let hits =
            search_episodes(&conn, &project_id, "worker deployment", 5, at()).expect("search");
        assert!(!hits.is_empty());
        assert!(hits[0].snippet.contains("worker") || hits[0].abstract_text.contains("Wire"));
    }

    #[test]
    fn expired_episodes_excluded() {
        let mut conn = migrated_conn();
        let dir = tempfile::tempdir().expect("tempdir");
        let leaked = Box::leak(Box::new(dir));
        let project_id =
            crate::projects::resolve_or_create(&mut conn, leaked.path(), Some("ep-exp"), at())
                .expect("project")
                .id;
        let session = crate::projects::create_session(
            &conn,
            &project_id,
            lam_core::AgentKind::Cli,
            Some("s-old"),
            None,
            at(),
        )
        .expect("session");
        conn.execute(
            "INSERT INTO episodes (id, session_id, abstract, summary, topics, quality, expires_at)
             VALUES ('ep-old-1', ?1, 'Old abstract', 'Old summary text', 'checkpoint', 0.5, '2026-11-01T09:00:00+00:00')",
            rusqlite::params![session.id.to_string()],
        )
        .expect("insert");
        conn.execute(
            "INSERT INTO episode_fts (episode_id, abstract, summary, topics) VALUES ('ep-old-1', 'Old abstract', 'Old summary text', 'checkpoint')",
            [],
        )
        .expect("fts");
        let hits = search_episodes(&conn, &project_id, "Old summary", 5, at()).expect("search");
        assert!(hits.is_empty());
    }

    fn stop_event(
        session: &str,
        cwd: &std::path::Path,
        message: &str,
    ) -> lam_core::NormalizedEvent {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "host": "claude-code",
            "event_type": "session.stop",
            "external_session_id": session,
            "event_id": format!("stop-{session}-{}", message.len()),
            "cwd": cwd.to_string_lossy(),
            "git_branch": null,
            "timestamp": "2026-11-02T09:00:00Z",
            "payload": {"last_message_excerpt": message},
        }))
        .expect("event")
    }

    fn end_event(session: &str, cwd: &std::path::Path) -> lam_core::NormalizedEvent {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "host": "claude-code",
            "event_type": "session.end",
            "external_session_id": session,
            "event_id": format!("end-{session}"),
            "cwd": cwd.to_string_lossy(),
            "git_branch": null,
            "timestamp": "2026-11-02T09:05:00Z",
            "payload": {},
        }))
        .expect("event")
    }

    #[test]
    fn recall_returns_previous_session_work_not_session_end_marker() {
        let mut conn = migrated_conn();
        let dir = tempfile::tempdir().expect("tempdir");
        let mut stop = stop_event("s-old", dir.path(), "Fixed the UDP media timeout in worker");
        crate::capture::ingest_normalized(&mut conn, &mut stop, 365, at()).expect("ingest");
        let mut end = end_event("s-old", dir.path());
        crate::capture::ingest_normalized(&mut conn, &mut end, 365, at()).expect("ingest");
        let mut current = stop_event("s-new", dir.path(), "Unrelated reply in current session");
        crate::capture::ingest_normalized(&mut conn, &mut current, 365, at()).expect("ingest");
        let project_id = crate::projects::resolve_existing_by_path(&conn, dir.path())
            .expect("project")
            .id;

        let recalled = recall_episodes(&conn, &project_id, "", "s-new", 3, at()).expect("recall");

        assert_eq!(recalled.len(), 1);
        assert!(recalled[0].summary.contains("UDP media timeout"));
    }

    #[test]
    fn recall_ranks_query_match_before_newer_episodes() {
        let mut conn = migrated_conn();
        let dir = tempfile::tempdir().expect("tempdir");
        for (session, message) in [
            ("s-1", "Rotated the staging database credentials"),
            ("s-2", "Renamed the billing dashboard widgets"),
            ("s-3", "Bumped the linter version"),
        ] {
            let mut stop = stop_event(session, dir.path(), message);
            crate::capture::ingest_normalized(&mut conn, &mut stop, 365, at()).expect("ingest");
        }
        let project_id = crate::projects::resolve_existing_by_path(&conn, dir.path())
            .expect("project")
            .id;

        let recalled = recall_episodes(&conn, &project_id, "staging credentials", "s-now", 2, at())
            .expect("recall");

        assert_eq!(recalled.len(), 2);
        assert!(recalled[0].summary.contains("staging database credentials"));
        assert!(recalled[1].summary.contains("linter"));
    }
}
