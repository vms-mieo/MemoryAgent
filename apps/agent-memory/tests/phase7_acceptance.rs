#![cfg(unix)]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;

struct Sandbox {
    root: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let sandbox = Self {
            root: tempfile::tempdir().expect("tempdir"),
        };
        std::fs::create_dir_all(sandbox.project()).expect("project");
        std::fs::create_dir_all(sandbox.bin()).expect("bin");
        assert!(sandbox.run(&["init"], "", &[]).status.success());
        let config_path = sandbox.home().join("config.toml");
        let config = std::fs::read_to_string(&config_path).expect("config");
        let start = config.find("[models.extraction]").expect("section");
        let rest = &config[start + 1..];
        let end = rest
            .find("\n[")
            .map(|at| start + 1 + at)
            .unwrap_or(config.len());
        let section = "[models.extraction]\nprovider = \"claude-cli\"\nmodel = \"haiku\"\nendpoint = \"https://api.anthropic.com\"\nallow_remote = true\nauto_download = false\n";
        std::fs::write(
            &config_path,
            format!("{}{section}{}", &config[..start], &config[end..]),
        )
        .expect("write config");
        sandbox
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn project(&self) -> PathBuf {
        self.root.path().join("repo")
    }

    fn bin(&self) -> PathBuf {
        self.root.path().join("bin")
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.root.path().join("calls")).unwrap_or_default()
    }

    fn fake_claude(&self, envelope: &serde_json::Value) {
        let answer = self.root.path().join("answer");
        std::fs::write(&answer, envelope.to_string()).expect("answer");
        let script = format!(
            "#!/bin/sh\n{{ echo CALL; cat; }} >> '{}'\ncat '{}'\n",
            self.root.path().join("calls").display(),
            answer.display()
        );
        let path = self.bin().join("claude");
        std::fs::write(&path, script).expect("script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("mode");
    }

    fn run(&self, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> std::process::Output {
        let path = format!(
            "{}:{}",
            self.bin().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut child = Command::new(env!("CARGO_BIN_EXE_agent-memory"))
            .arg("--home")
            .arg(self.home())
            .args(args)
            .env("PATH", path)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        let _ = child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin.as_bytes());
        child.wait_with_output().expect("wait")
    }

    fn stop(&self, host: &str, session: &str, message: &str, env: &[(&str, &str)]) {
        let event = serde_json::json!({
            "session_id": session,
            "turn_id": message,
            "transcript_path": "/tmp/t.jsonl",
            "cwd": self.project(),
            "hook_event_name": "Stop",
            "last_assistant_message": message,
        });
        let args = ["hook", "ingest", "--host", host, "--event", "Stop"];
        assert!(self.run(&args, &event.to_string(), env).status.success());
    }

    fn edit_hook(&self, session: &str, event: &str, file: &Path) -> String {
        let sub = if event == "PreToolUse" {
            "context"
        } else {
            "ingest"
        };
        let input = serde_json::json!({
            "session_id": session,
            "transcript_path": "/tmp/t.jsonl",
            "cwd": self.project(),
            "hook_event_name": event,
            "tool_name": "Edit",
            "tool_use_id": format!("{session}-{event}"),
            "tool_input": {"file_path": file, "old_string": "secret body", "new_string": "error"},
            "tool_response": {"filePath": file},
        });
        let args = ["hook", sub, "--host", "claude-code", "--event", event];
        let output = self.run(&args, &input.to_string(), &[]);
        String::from_utf8(output.stdout).expect("utf8")
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.home().join("memory.db")).expect("db")
    }

    fn count(&self, sql: &str) -> i64 {
        self.db()
            .query_row(sql, [], |row| row.get(0))
            .expect("count")
    }

    fn maintain_when_due(&self) {
        self.db()
            .execute(
                "UPDATE maintenance_jobs SET due_at = '2020-01-01T00:00:00+00:00'",
                [],
            )
            .expect("due");
        let args = ["maintain", "--budget-ms", "20000"];
        assert!(self.run(&args, "", &[]).status.success());
    }
}

const PENDING: &str =
    "SELECT COUNT(*) FROM maintenance_jobs WHERE kind = 'fact_extract' AND state = 'pending'";

fn answer(statement: &str) -> serde_json::Value {
    let result = serde_json::json!({
        "schema_version": 1,
        "candidate_memories": [{
            "kind": "lesson",
            "statement": statement,
            "confidence": 0.8,
            "epistemic_status": "observed",
            "sources": ["made-up"],
            "entities": [],
            "recommended_action": "review",
        }],
    });
    serde_json::json!({"is_error": false, "result": result.to_string()})
}

#[test]
fn one_claude_call_covers_a_whole_session_and_other_hosts_are_not_sent() {
    let sandbox = Sandbox::new();
    sandbox.fake_claude(&answer("Uploader retries need an idempotency key"));
    sandbox.stop("claude-code", "s-1", "Uploader failed on retry", &[]);
    sandbox.stop(
        "claude-code",
        "s-1",
        "Added an idempotency key to the uploader",
        &[],
    );
    sandbox.stop("codex", "s-2", "Codex only message", &[]);
    assert_eq!(sandbox.calls(), "", "hooks must never call the model");

    sandbox.maintain_when_due();

    let calls = sandbox.calls();
    assert_eq!(calls.matches("CALL").count(), 1);
    assert!(calls.contains("failed on retry") && calls.contains("Added an idempotency key"));
    assert!(calls.contains("session_date: 20"));
    assert!(!calls.contains("Codex only"));
    assert_eq!(sandbox.count(PENDING), 0);
    assert_eq!(
        sandbox.count("SELECT COUNT(*) FROM memory_revisions WHERE status = 'proposed'"),
        1
    );
    assert_eq!(
        sandbox
            .count("SELECT COUNT(*) FROM memory_sources m JOIN episodes e ON e.id = m.source_ref"),
        1
    );
}

#[test]
fn exhausted_quota_keeps_every_job_and_stops_after_one_call() {
    let sandbox = Sandbox::new();
    sandbox.fake_claude(&serde_json::json!({"is_error": true, "result": "limit reached"}));
    sandbox.stop("claude-code", "s-1", "First session message", &[]);
    sandbox.stop("claude-code", "s-2", "Second session message", &[]);

    sandbox.maintain_when_due();

    assert_eq!(sandbox.calls().matches("CALL").count(), 1);
    assert_eq!(sandbox.count(PENDING), 2);
    assert_eq!(
        sandbox.count("SELECT MAX(attempts) FROM maintenance_jobs WHERE kind = 'fact_extract'"),
        0
    );
}

#[test]
fn hooks_stay_silent_inside_the_extraction_process() {
    let sandbox = Sandbox::new();
    let off = [("AGENT_MEMORY_HOOKS_OFF", "1")];
    sandbox.stop("claude-code", "s-1", "Message from the nested agent", &off);
    assert_eq!(sandbox.count("SELECT COUNT(*) FROM episodes"), 0);
}

#[test]
fn first_edit_of_a_file_brings_earlier_notes_and_ids_open_the_full_note() {
    let sandbox = Sandbox::new();
    let file = sandbox.project().join("handler/api_guard.go");
    let long_tail = "detail ".repeat(60);
    let message = format!("Fixed the owner check in handler/api_guard.go. {long_tail}THE-END");
    sandbox.stop("claude-code", "s-old", &message, &[]);

    let shown = sandbox.edit_hook("s-new", "PreToolUse", &file);
    let document: serde_json::Value = serde_json::from_str(&shown).expect("json");
    let notes = document["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("context");
    assert!(notes.contains("Fixed the owner check"));
    assert!(document["hookSpecificOutput"]
        .get("permissionDecision")
        .is_none());

    let id = notes
        .split('|')
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .expect("id");
    let full = sandbox.run(&["session", "show", id], "", &[]);
    assert!(String::from_utf8_lossy(&full.stdout).contains("THE-END"));
    assert!(!sandbox
        .run(&["session", "show", "%%%%%%"], "", &[])
        .status
        .success());

    sandbox.edit_hook("s-new", "PostToolUse", &file);
    assert_eq!(sandbox.edit_hook("s-new", "PreToolUse", &file), "");
    let other = sandbox.project().join("handler/unrelated_thing.go");
    assert_eq!(sandbox.edit_hook("s-new", "PreToolUse", &other), "");
    assert_eq!(
        sandbox.count(
            "SELECT COUNT(*) FROM session_events WHERE sanitized_payload LIKE '%secret body%'"
        ),
        0
    );
}

#[test]
fn every_agent_sees_the_notes_of_the_others() {
    let sandbox = Sandbox::new();
    let hosts = ["claude-code", "codex", "hermes", "pi", "omp", "opencode"];
    for host in hosts {
        let message = format!("Gateway timeout fixed by {host} in the proxy config");
        let (event, key) = match host {
            "opencode" => ("session.execution.succeeded", "event"),
            "hermes" => ("post_llm_call", "hook_event_name"),
            _ => ("Stop", "hook_event_name"),
        };
        let input = serde_json::json!({
            key: event,
            "session_id": format!("s-{host}"),
            "cwd": sandbox.project(),
            "last_assistant_message": message,
        });
        let args = ["hook", "ingest", "--host", host, "--event", event];
        assert!(sandbox.run(&args, &input.to_string(), &[]).status.success());
    }
    for host in hosts {
        let (event, key) = match host {
            "opencode" => ("chat.message", "event"),
            "hermes" => ("pre_llm_call", "hook_event_name"),
            _ => ("UserPromptSubmit", "hook_event_name"),
        };
        let input = serde_json::json!({
            key: event,
            "session_id": format!("s-{host}"),
            "cwd": sandbox.project(),
            "prompt": "gateway timeout proxy",
        });
        let args = ["hook", "context", "--host", host, "--event", event];
        let output = sandbox.run(&args, &input.to_string(), &[]);
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        let others = hosts
            .iter()
            .filter(|other| text.contains(&format!("|{other}]")))
            .count();
        assert_eq!(others, 3, "{host} got: {text}");
        assert!(!text.contains(&format!("|{host}]")));
    }
}
