use chrono::DateTime;
use chrono::Utc;

use crate::episodes::recalled_rows;
use crate::episodes::spread_across_sessions;
use crate::episodes::RecalledEpisode;
use crate::episodes::RECALL_COLUMNS;
use crate::episodes::RECALL_FILTER;

const MIN_ID_PREFIX: usize = 6;
const FILE_CANDIDATE_POOL: i64 = 20;
const MIN_DISTINCT_STEM: usize = 5;
const GENERIC_STEMS: &[&str] = &[
    "index",
    "types",
    "utils",
    "config",
    "layout",
    "routes",
    "server",
    "client",
    "readme",
    "package",
    "values",
    "handler",
    "service",
    "variables",
    "outputs",
    "terraform",
];

pub fn episode_with_neighbors(
    conn: &rusqlite::Connection,
    id_prefix: &str,
) -> Result<Vec<RecalledEpisode>, lam_core::LamError> {
    let prefix = id_prefix.trim();
    let well_formed = prefix
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-');
    if prefix.len() < MIN_ID_PREFIX || !well_formed {
        return Err(lam_core::LamError::validation(
            "E_EPISODE_ID_INVALID",
            format!("episode id needs at least {MIN_ID_PREFIX} characters of a valid id"),
        ));
    }
    let select =
        format!("SELECT {RECALL_COLUMNS} FROM episodes e JOIN sessions s ON s.id = e.session_id");
    let found = recalled_rows(
        conn,
        &format!("{select} WHERE e.id LIKE ?1 LIMIT 2"),
        [format!("{prefix}%")],
    )?;
    let [episode] = found.as_slice() else {
        let reason = if found.is_empty() {
            "unknown"
        } else {
            "ambiguous"
        };
        return Err(lam_core::LamError::validation(
            "E_EPISODE_NOT_FOUND",
            format!("{reason} episode id {prefix}"),
        ));
    };
    recalled_rows(
        conn,
        &format!(
            "{select} WHERE e.session_id = ?1 AND e.rowid IN (
                SELECT rowid FROM episodes WHERE id = ?2
                UNION SELECT MAX(rowid) FROM episodes WHERE session_id = ?1
                    AND rowid < (SELECT rowid FROM episodes WHERE id = ?2)
                UNION SELECT MIN(rowid) FROM episodes WHERE session_id = ?1
                    AND rowid > (SELECT rowid FROM episodes WHERE id = ?2))
             ORDER BY e.rowid"
        ),
        [&episode.session_id, &episode.episode_id],
    )
}

pub fn file_phrases(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let Some(name) = parts.last() else {
        return Vec::new();
    };
    let quoted = |text: &str| format!("\"{}\"", text.replace('"', ""));
    let mut phrases = Vec::new();
    if parts.len() >= 2 {
        phrases.push(quoted(&parts[parts.len() - 2..].join("/")));
    }
    let stem = name.split('.').next().unwrap_or(name).to_lowercase();
    if stem.chars().count() >= MIN_DISTINCT_STEM && !GENERIC_STEMS.contains(&stem.as_str()) {
        phrases.push(quoted(name));
    }
    phrases
}

pub fn episodes_mentioning_file(
    conn: &rusqlite::Connection,
    project_id: &lam_core::ProjectId,
    path: &str,
    exclude_external_session: &str,
    limit: usize,
    now: DateTime<Utc>,
) -> Result<Vec<RecalledEpisode>, lam_core::LamError> {
    let sql = format!(
        "SELECT {RECALL_COLUMNS} FROM episode_fts
         JOIN episodes e ON e.id = episode_fts.episode_id
         JOIN sessions s ON s.id = e.session_id
         WHERE {RECALL_FILTER} AND episode_fts MATCH ?4
         ORDER BY e.rowid DESC LIMIT ?5"
    );
    for phrase in file_phrases(path) {
        let found = recalled_rows(
            conn,
            &sql,
            rusqlite::params![
                project_id.to_string_value(),
                exclude_external_session,
                now.to_rfc3339(),
                format!("summary : {phrase}"),
                FILE_CANDIDATE_POOL
            ],
        )?;
        if !found.is_empty() {
            return Ok(spread_across_sessions(found, limit));
        }
    }
    Ok(Vec::new())
}

pub fn file_touched_in_session(
    conn: &rusqlite::Connection,
    external_session: &str,
    path: &str,
) -> Result<bool, lam_core::LamError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_events ev JOIN sessions s ON s.id = ev.session_id
             WHERE s.external_session_id = ?1 AND ev.kind = 'tool.use'
               AND json_extract(ev.sanitized_payload, '$.tool_input.file_path') = ?2)",
        [external_session, path],
        |row| row.get(0),
    )
    .map_err(|e| lam_core::LamError::storage(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_file_names_are_only_matched_with_their_folder() {
        assert_eq!(file_phrases("/repo/src/index.ts"), ["\"src/index.ts\""]);
        assert_eq!(
            file_phrases("/repo/handler/api_guard.go"),
            ["\"handler/api_guard.go\"", "\"api_guard.go\""]
        );
        assert!(file_phrases("").is_empty());
    }
}
