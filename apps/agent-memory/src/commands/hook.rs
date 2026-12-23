use clap::Args;
use clap::Subcommand;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

#[derive(Debug, Subcommand)]
pub enum HookAction {
    Ingest(IngestArgs),
    Context(ContextArgs),
}

#[derive(Debug, Args)]
pub struct IngestArgs {
    #[arg(long)]
    pub host: String,
    #[arg(long)]
    pub event: String,
    #[arg(long, default_value_t = 1500)]
    pub timeout_ms: u64,
}

#[derive(Debug, Args)]
pub struct ContextArgs {
    #[arg(long)]
    pub host: String,
    #[arg(long)]
    pub event: String,
    #[arg(long)]
    pub task: Option<String>,
    #[arg(long, default_value_t = 1500)]
    pub timeout_ms: u64,
}

pub fn run(
    home: Option<PathBuf>,
    action: HookAction,
    as_json: bool,
) -> Result<(), lam_core::LamError> {
    if std::env::var_os(lam_providers::HOOKS_OFF_ENV).is_some() {
        return Ok(());
    }
    match action {
        HookAction::Ingest(args) => run_ingest(home, args),
        HookAction::Context(args) => run_context(home, args, as_json),
    }
}

fn read_stdin_capped() -> Result<Vec<u8>, lam_core::LamError> {
    use std::io::Read;
    let mut bounded = std::io::stdin().take(lam_adapters::MAX_HOOK_INPUT_BYTES + 1);
    let mut raw = Vec::new();
    bounded
        .read_to_end(&mut raw)
        .map_err(|e| lam_core::LamError::io(e.to_string()))?;
    if raw.len() as u64 > lam_adapters::MAX_HOOK_INPUT_BYTES {
        return Err(lam_core::LamError::validation(
            "E_HOOK_INPUT_TOO_LARGE",
            "hook input exceeds 16MiB".to_string(),
        ));
    }
    Ok(raw)
}

fn parse_host(raw: &str) -> Result<lam_adapters::Host, lam_core::LamError> {
    raw.trim().parse::<lam_adapters::Host>()
}

fn hook_budget_ms(raw: u64) -> u64 {
    raw.clamp(100, 10_000)
}

fn run_ingest(home: Option<PathBuf>, args: IngestArgs) -> Result<(), lam_core::LamError> {
    let outcome: Result<(), lam_core::LamError> = (|| {
        let host = parse_host(&args.host)?;
        let raw = read_stdin_capped()?;
        let input = lam_adapters::NativeInput::parse(host, &raw)?;
        if input.event != args.event.trim() {
            eprintln!(
                "lam hook ingest notice: flag event {} differs from input {}",
                args.event.trim(),
                input.event
            );
        }
        let now = chrono::Utc::now();
        let mut event = lam_adapters::normalize(&input, now)?;
        let (paths, _) = crate::commands::init::ensure_workspace_sized(home, Some(800), 8)?;
        ingest_with_paths(&paths, &mut event, now)
    })();
    match outcome {
        Ok(()) => Ok(()),
        Err(e) => {
            eprintln!("lam hook ingest deferred: [{}] {}", e.code(), e);
            Ok(())
        }
    }
}

fn ingest_with_paths(
    paths: &lam_config::ResolvedPaths,
    event: &mut lam_core::NormalizedEvent,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), lam_core::LamError> {
    let text = std::fs::read_to_string(&paths.config_file)
        .map_err(|e| lam_core::LamError::io(e.to_string()))?;
    let config = lam_config::Config::from_toml_str(&text)?;
    let mut conn = lam_storage::open(&paths.db_file, config.storage.busy_timeout_ms.min(1500))?;
    let mut attempt = 0;
    loop {
        attempt += 1;
        let step =
            lam_storage::ingest_normalized(&mut conn, event, config.memory.episodic_ttl_days, now);
        match step {
            Ok(outcome) => {
                enqueue_followups(&mut conn, &config, event, &outcome, now);
                run_startup_maintenance(
                    &mut conn,
                    &config,
                    Duration::from_millis(config.maintenance.startup_budget_ms.min(500)),
                );
                if outcome.episode_id.is_some() {
                    spawn_background_maintain(paths, &config);
                }
                break;
            }
            Err(e) if lam_storage::is_retryable_message(&e.to_string()) && attempt < 3 => {
                std::thread::sleep(Duration::from_millis(100 * attempt as u64));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn run_startup_maintenance(
    conn: &mut rusqlite::Connection,
    config: &lam_config::Config,
    budget: Duration,
) {
    if !config.maintenance.run_on_startup {
        return;
    }
    let cap = config.maintenance.startup_budget_ms.clamp(1, 5000);
    let budget_ms = (budget.as_millis() as u64).min(cap);
    if budget_ms < 5 {
        return;
    }
    let mut ctx = super::maintain::pipeline_context(config);
    ctx.remote_allowed = false;
    lam_consolidate::maintain(
        conn,
        "hook-startup",
        budget_ms.max(1),
        None,
        &|conn, job| super::maintain::dispatch_job(conn, job, &ctx, None),
    );
}

const SESSION_BATCH_DELAY_MS: u64 = 1_800_000;

fn enqueue_followups(
    conn: &mut rusqlite::Connection,
    config: &lam_config::Config,
    event: &lam_core::NormalizedEvent,
    outcome: &lam_storage::IngestOutcome,
    now: chrono::DateTime<chrono::Utc>,
) {
    if !outcome.stored {
        return;
    }
    let Some(episode_id) = &outcome.episode_id else {
        return;
    };
    if event.event_type != "session.end" {
        let delay_ms = match config.models.extraction.provider.as_str() {
            "claude-cli" => SESSION_BATCH_DELAY_MS,
            _ => 0,
        };
        let input_ref = format!("episode:{episode_id}");
        let _ = lam_storage::enqueue(conn, "fact_extract", &input_ref, delay_ms, now);
    }
}

const BACKGROUND_MAINTAIN_BUDGET_MS: &str = "120000";
const BACKGROUND_MAINTAIN_MIN_GAP: Duration = Duration::from_secs(120);

fn background_maintain_due(marker: &std::path::Path) -> bool {
    std::fs::metadata(marker)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .map(|age| age >= BACKGROUND_MAINTAIN_MIN_GAP)
        .unwrap_or(true)
}

fn spawn_background_maintain(paths: &lam_config::ResolvedPaths, config: &lam_config::Config) {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let extraction = &config.models.extraction;
    let remote_extraction = extraction.is_remote() && extraction.allow_remote;
    if config.maintenance.schedule != "hooks" || !remote_extraction {
        return;
    }
    let marker = paths.data_dir.join("maintain.last");
    if !background_maintain_due(&marker) || std::fs::write(&marker, b"").is_err() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let spawned = std::process::Command::new(exe)
        .arg("--home")
        .arg(&paths.data_dir)
        .args(["maintain", "--budget-ms", BACKGROUND_MAINTAIN_BUDGET_MS])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    if let Err(e) = spawned {
        eprintln!("lam hook ingest notice: background maintain not started: {e}");
    }
}

fn run_context(
    home: Option<PathBuf>,
    args: ContextArgs,
    as_json: bool,
) -> Result<(), lam_core::LamError> {
    let started = Instant::now();
    let budget = Duration::from_millis(hook_budget_ms(args.timeout_ms));
    let host = match parse_host(&args.host) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("lam hook context deferred: [{}] {}", e.code(), e);
            return Ok(());
        }
    };
    let raw = match read_stdin_capped() {
        Ok(found) => found,
        Err(e) => {
            eprintln!("lam hook context deferred: [{}] {}", e.code(), e);
            return Ok(());
        }
    };
    let outcome: Result<(), lam_core::LamError> = (|| {
        let input = lam_adapters::NativeInput::parse(host, &raw)?;
        if input.event != args.event.trim() {
            eprintln!(
                "lam hook context notice: flag event {} differs from input {}",
                args.event.trim(),
                input.event
            );
        }
        let now = chrono::Utc::now();
        let event = lam_adapters::normalize(&input, now)?;
        let (paths, config) = crate::commands::init::ensure_workspace_sized(home, Some(800), 8)?;
        if started.elapsed() >= budget {
            return Err(lam_core::LamError::validation(
                "E_HOOK_TIMEOUT",
                "hook budget exhausted before retrieval".to_string(),
            ));
        }
        let mut conn = lam_storage::open(&paths.db_file, config.storage.busy_timeout_ms.min(1500))?;
        if input.event == "PreToolUse" {
            let root = lam_storage::project_root_for(std::path::Path::new(&event.cwd));
            let project = lam_storage::resolve_ref(&mut conn, &root.to_string_lossy(), now, false)?;
            if let Some(notes) = super::file_notes::before_edit(&conn, &project.id, &event, now)? {
                lam_adapters::output::emit(lam_adapters::output::before_tool_output(&notes));
            }
            return Ok(());
        }
        run_startup_maintenance(
            &mut conn,
            &config,
            budget
                .checked_sub(started.elapsed())
                .unwrap_or(Duration::from_millis(0)),
        );
        let root = lam_storage::project_root_for(std::path::Path::new(&event.cwd));
        let project = lam_storage::resolve_ref(&mut conn, &root.to_string_lossy(), now, false)?;
        let task = args.task.clone().unwrap_or_else(|| context_task(&event));
        let allowance = config.recall.auto_inject_max_tokens.min(1000);
        let mut response = lam_storage::build_context(&conn, &project.id, &task, allowance)?;
        let resumed = append_resume(
            &conn,
            &project.id,
            &event,
            &task,
            allowance,
            now,
            &mut response,
        );
        let nothing_recalled = response.items.is_empty() && !resumed;
        let rendered = if nothing_recalled && event.event_type == "prompt.submit" {
            lam_adapters::output::empty_output(host)
        } else {
            lam_adapters::output::render_context(host, &response)
        };
        if as_json {
            let document = match &rendered {
                lam_adapters::output::ContextOutput::Text(text) => {
                    serde_json::json!({"context_text": text})
                }
                lam_adapters::output::ContextOutput::Json(document) => {
                    serde_json::from_str(document).unwrap_or(serde_json::json!({}))
                }
            };
            println!(
                "{}",
                serde_json::to_string(&document).unwrap_or_else(|_| "{}".to_string())
            );
        } else {
            lam_adapters::output::emit(rendered);
        }
        drop(conn);
        if is_human_prompt(&event) {
            let mut prompt_event = event.clone();
            if let Err(e) = ingest_with_paths(&paths, &mut prompt_event, now) {
                eprintln!(
                    "lam hook context notice: prompt not captured: [{}] {}",
                    e.code(),
                    e
                );
            }
        }
        Ok(())
    })();
    match outcome {
        Ok(()) => Ok(()),
        Err(e) => {
            eprintln!("lam hook context deferred: [{}] {}", e.code(), e);
            let fallback = lam_adapters::output::empty_output(host);
            if as_json {
                match fallback {
                    lam_adapters::output::ContextOutput::Text(text) => {
                        println!("{}", serde_json::json!({"context_text": text}));
                    }
                    lam_adapters::output::ContextOutput::Json(document) => {
                        println!("{document}");
                    }
                }
            } else {
                lam_adapters::output::emit(fallback);
            }
            Ok(())
        }
    }
}

fn is_human_prompt(event: &lam_core::NormalizedEvent) -> bool {
    let excerpt = event
        .payload
        .get("prompt_excerpt")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    event.event_type == "prompt.submit" && !excerpt.trim_start().starts_with('<')
}

pub(crate) const SHOW_HINT: &str = "full note: agent-memory session show <id>; other projects: agent-memory search --query <words>";
const SHORT_ID_CHARS: usize = 8;

pub(crate) fn episode_line(
    episode: &lam_storage::RecalledEpisode,
    query: &str,
    limit: usize,
) -> String {
    let day: String = episode.session_started_at.chars().take(10).collect();
    let id: String = episode.episode_id.chars().take(SHORT_ID_CHARS).collect();
    let excerpt = lam_storage::focused_excerpt(&episode.summary, query, limit);
    format!("- [{day}|{id}|{}] {excerpt}", episode.agent_kind)
}

const RECALLED_EPISODE_LIMIT: usize = 3;
const RECALLED_EPISODE_CHARS: usize = 320;

fn append_resume(
    conn: &rusqlite::Connection,
    project_id: &lam_core::ProjectId,
    event: &lam_core::NormalizedEvent,
    task: &str,
    token_allowance: u32,
    now: chrono::DateTime<chrono::Utc>,
    response: &mut lam_core::ContextResponse,
) -> bool {
    let session_start = task == lam_adapters::output::SESSION_START_TASK;
    let mut lines = if session_start {
        pending_work_lines(conn, project_id)
    } else {
        Vec::new()
    };
    if session_start && response.items.is_empty() {
        lines.extend(known_memory_lines(conn, project_id));
    }
    let query = if session_start { "" } else { task };
    let recalled = lam_storage::recall_episodes(
        conn,
        project_id,
        query,
        &event.external_session_id,
        RECALLED_EPISODE_LIMIT,
        now,
    )
    .unwrap_or_default();
    if !recalled.is_empty() {
        lines.push(format!("Earlier sessions in this project ({SHOW_HINT}):"));
    }
    for episode in recalled {
        lines.push(episode_line(&episode, query, RECALLED_EPISODE_CHARS));
    }
    if lines.is_empty() {
        return false;
    }
    let mut context = if response.items.is_empty() {
        String::new()
    } else {
        format!("{}\n", response.context)
    };
    for (index, line) in lines.iter().enumerate() {
        let candidate = format!("{context}{line}\n");
        if index > 1 && lam_core::estimate_tokens(&candidate) > token_allowance {
            break;
        }
        context = candidate;
    }
    let context = context.trim_end().to_string();
    response.estimated_tokens = lam_core::estimate_tokens(&context);
    response.context = context;
    true
}

const KNOWN_MEMORY_LIMIT: usize = 6;
const KNOWN_MEMORY_CHARS: usize = 200;

fn known_memory_lines(
    conn: &rusqlite::Connection,
    project_id: &lam_core::ProjectId,
) -> Vec<String> {
    let briefs =
        lam_storage::recent_memories(conn, project_id, KNOWN_MEMORY_LIMIT).unwrap_or_default();
    if briefs.is_empty() {
        return Vec::new();
    }
    let mut lines = vec!["Known about this project:".to_string()];
    for brief in briefs {
        let body = brief
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!(
            "- [{}|{}] {}",
            brief.kind,
            brief.status,
            truncate_lines(&body, KNOWN_MEMORY_CHARS)
        ));
    }
    lines
}

fn pending_work_lines(
    conn: &rusqlite::Connection,
    project_id: &lam_core::ProjectId,
) -> Vec<String> {
    let Ok(resume) = lam_storage::load_resume(conn, project_id) else {
        return Vec::new();
    };
    let Some(state) = resume.working_state else {
        return Vec::new();
    };
    let mut lines = vec!["Pending work from last checkpoint:".to_string()];
    match serde_json::from_str::<serde_json::Value>(&state.state_json) {
        Ok(value) => {
            for key in ["goal", "current_task", "next_steps", "blockers"] {
                if let Some(text) = resume_field(&value, key) {
                    if !text.trim().is_empty() {
                        lines.push(format!("{key}: {}", truncate_lines(&text, 400)));
                    }
                }
            }
        }
        Err(_) => lines.push(truncate_lines(&state.state_json, 400)),
    }
    lines
}

fn resume_field(value: &serde_json::Value, key: &str) -> Option<String> {
    match value.get(key)? {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Array(items) => Some(
            items
                .iter()
                .filter_map(|entry| entry.as_str())
                .collect::<Vec<_>>()
                .join("; "),
        ),
        _ => None,
    }
}

fn truncate_lines(text: &str, limit: usize) -> String {
    if text.chars().count() > limit {
        text.chars().take(limit).collect()
    } else {
        text.to_string()
    }
}

fn context_task(event: &lam_core::NormalizedEvent) -> String {
    if event.event_type == "prompt.submit" {
        if let Some(excerpt) = event.payload.get("prompt_excerpt").and_then(|v| v.as_str()) {
            let text = excerpt.trim();
            if !text.is_empty() {
                return text.chars().take(500).collect();
            }
        }
    }
    lam_adapters::output::SESSION_START_TASK.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt_event(excerpt: &str) -> lam_core::NormalizedEvent {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "host": "claude-code",
            "event_type": "prompt.submit",
            "external_session_id": "s-1",
            "event_id": "prompt-1",
            "cwd": "/tmp/project",
            "git_branch": null,
            "timestamp": "2026-11-02T09:00:00Z",
            "payload": {"prompt_excerpt": excerpt},
        }))
        .expect("event")
    }

    #[test]
    fn harness_notifications_are_not_captured_as_user_requests() {
        assert!(is_human_prompt(&prompt_event("add retry to the uploader")));
        assert!(!is_human_prompt(&prompt_event(
            "<task-notification> <task-id>b1</task-id>"
        )));
    }

    #[test]
    fn background_maintain_is_throttled_by_a_fresh_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("maintain.last");
        assert!(background_maintain_due(&marker));
        std::fs::write(&marker, b"").expect("marker");
        assert!(!background_maintain_due(&marker));
    }
}
