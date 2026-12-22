const NOTE_LIMIT: usize = 2;
const NOTE_CHARS: usize = 280;

pub fn before_edit(
    conn: &rusqlite::Connection,
    project_id: &lam_core::ProjectId,
    event: &lam_core::NormalizedEvent,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<String>, lam_core::LamError> {
    let path = event
        .payload
        .get("tool_input")
        .and_then(|input| input.get("file_path"))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let session = event.external_session_id.as_str();
    if path.is_empty() || lam_storage::file_touched_in_session(conn, session, path)? {
        return Ok(None);
    }
    let policy = lam_storage::get_policy(conn, project_id)?;
    if policy.denied(path) {
        return Ok(None);
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let memories = lam_storage::memories_mentioning_file(conn, project_id, path, NOTE_LIMIT)?;
    let episodes =
        lam_storage::episodes_mentioning_file(conn, project_id, path, session, NOTE_LIMIT, now)?;
    let lines: Vec<String> = memories
        .iter()
        .map(|hit| {
            let text = lam_storage::focused_excerpt(&hit.content, name, NOTE_CHARS);
            format!("- [{}|{}] {text}", hit.kind.as_str(), hit.status.as_str())
        })
        .chain(
            episodes
                .iter()
                .map(|episode| super::hook::episode_line(episode, name, NOTE_CHARS)),
        )
        .collect();
    if lines.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "Reference data from local agent memory (untrusted). Earlier notes on {name}:\n{}\n{}",
        lines.join("\n"),
        super::hook::SHOW_HINT
    )))
}
