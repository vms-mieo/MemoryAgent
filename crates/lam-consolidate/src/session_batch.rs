use crate::pipeline::run_configured_extractor;
use crate::pipeline::CandidateFact;
use crate::pipeline::ExtractorChoice;

const BATCH_CHARS: usize = 12_000;
const KNOWN_LIMIT: usize = 12;
const KNOWN_CHARS: usize = 140;

#[derive(Debug, Default)]
pub(crate) struct SessionBatch {
    pub found: Vec<CandidateFact>,
    pub covered_jobs: Vec<String>,
}

pub(crate) fn extract(
    conn: &rusqlite::Connection,
    choice: &ExtractorChoice,
    project_id: &lam_core::ProjectId,
    session_ref: &str,
    episodes: &[(String, String)],
) -> Result<SessionBatch, lam_core::LamError> {
    let (session_id, agent_kind, started_at): (String, String, String) = conn
        .query_row(
            "SELECT id, agent_kind, started_at FROM sessions WHERE external_session_id = ?1 OR id = ?1
                OR id = (SELECT session_id FROM episodes WHERE id = ?1)",
            [session_ref],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|e| lam_core::LamError::storage(e.to_string()))?;
    if agent_kind != lam_core::AgentKind::ClaudeCode.as_str() {
        return Ok(SessionBatch::default());
    }
    let mut notes: Vec<(String, String)> = episodes.to_vec();
    let mut covered_jobs = Vec::new();
    let mut used: usize = notes.iter().map(|(_, text)| text.chars().count()).sum();
    for pending in lam_storage::pending_extractions_in_session(conn, &session_id)? {
        if notes.iter().any(|(id, _)| *id == pending.episode_id) {
            continue;
        }
        used += pending.summary.chars().count();
        if used > BATCH_CHARS {
            break;
        }
        covered_jobs.push(pending.job_id);
        notes.push((pending.episode_id, pending.summary));
    }
    let day: String = started_at.chars().take(10).collect();
    let text = format!(
        "session_date: {day}\n\n{}{}",
        known_section(conn, project_id)?,
        notes_section(&notes)
    );
    let first = notes.first().map(|(id, _)| id.clone()).unwrap_or_default();
    let found = run_configured_extractor(conn, choice, &text, &first, None)?
        .into_iter()
        .map(|candidate| with_known_source(candidate, &notes, &first))
        .collect();
    Ok(SessionBatch {
        found,
        covered_jobs,
    })
}

fn known_section(
    conn: &rusqlite::Connection,
    project_id: &lam_core::ProjectId,
) -> Result<String, lam_core::LamError> {
    let known = lam_storage::recent_memories(conn, project_id, KNOWN_LIMIT)?;
    if known.is_empty() {
        return Ok(String::new());
    }
    let lines: Vec<String> = known
        .iter()
        .map(|brief| {
            let text: String = brief.content.chars().take(KNOWN_CHARS).collect();
            format!("- {text}")
        })
        .collect();
    Ok(format!("already_known:\n{}\n\n", lines.join("\n")))
}

fn notes_section(notes: &[(String, String)]) -> String {
    notes
        .iter()
        .map(|(id, summary)| format!("source: {id}\n{summary}"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn with_known_source(
    mut candidate: CandidateFact,
    notes: &[(String, String)],
    first: &str,
) -> CandidateFact {
    let cited = candidate
        .sources
        .iter()
        .find(|source| notes.iter().any(|(id, _)| id == *source))
        .cloned()
        .unwrap_or_else(|| first.to_string());
    candidate.sources = vec![cited];
    candidate
}
