use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use super::RemoteUsage;

pub const HOOKS_OFF_ENV: &str = "AGENT_MEMORY_HOOKS_OFF";
pub const UNAVAILABLE: &str = "unavailable";

pub struct ClaudeCliExtractor {
    program: PathBuf,
    model: String,
    timeout: Duration,
    last_usage: Mutex<Option<RemoteUsage>>,
    last_failure: Mutex<Option<String>>,
}

impl ClaudeCliExtractor {
    pub fn new(program: PathBuf, model: &str, timeout_ms: u64) -> Self {
        Self {
            program,
            model: model.trim().to_string(),
            timeout: Duration::from_millis(timeout_ms.clamp(500, 110_000)),
            last_usage: Mutex::new(None),
            last_failure: Mutex::new(None),
        }
    }

    fn failed(&self, reason: &str) -> lam_core::LamError {
        if let Ok(mut slot) = self.last_failure.lock() {
            *slot = Some(reason.to_string());
        }
        lam_core::LamError::validation(
            "E_PROVIDER_UNAVAILABLE",
            format!("claude cli extraction failed: {reason}"),
        )
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(["-p", "--safe-mode", "--strict-mcp-config"])
            .args(["--no-session-persistence", "--disable-slash-commands"])
            .args(["--tools", "", "--output-format", "json"])
            .args(["--model", &self.model])
            .args(["--system-prompt", crate::extract::schema_prompt()])
            .current_dir(std::env::temp_dir())
            .env_remove("CLAUDECODE")
            .env(HOOKS_OFF_ENV, "1");
        command
    }
}

impl super::Extractor for ClaudeCliExtractor {
    fn name(&self) -> &'static str {
        "claude-cli"
    }

    fn extract(
        &self,
        input: &crate::ExtractInput,
    ) -> Result<Vec<super::Candidate>, lam_core::LamError> {
        let (scrubbed, redactions) = lam_adapters::redact::scrub_text(&input.text);
        if let Ok(mut slot) = self.last_usage.lock() {
            *slot = Some(RemoteUsage {
                provider: self.name().to_string(),
                model: self.model.clone(),
                endpoint_host: "claude-cli".to_string(),
                payload_bytes: scrubbed.len(),
                redactions,
            });
        }
        let finished =
            crate::extract::run_with_input(&mut self.command(), scrubbed.as_bytes(), self.timeout)
                .map_err(|_| self.failed(UNAVAILABLE))?;
        if finished.timed_out {
            return Err(self.failed("timeout"));
        }
        let envelope: serde_json::Value =
            serde_json::from_slice(&finished.stdout).map_err(|_| self.failed(UNAVAILABLE))?;
        if envelope["is_error"].as_bool().unwrap_or(true) {
            return Err(self.failed(UNAVAILABLE));
        }
        let answer = envelope["result"].as_str().unwrap_or_default();
        let value: serde_json::Value =
            serde_json::from_str(json_object_in(answer)).map_err(|_| self.failed("schema"))?;
        super::validate_candidates(&value).map_err(|_| self.failed("schema"))
    }

    fn remote_usage(&self) -> Option<RemoteUsage> {
        self.last_usage.lock().ok()?.clone()
    }

    fn last_remote_failure(&self) -> Option<String> {
        self.last_failure.lock().ok()?.clone()
    }
}

fn json_object_in(answer: &str) -> &str {
    match (answer.find('{'), answer.rfind('}')) {
        (Some(start), Some(end)) if start < end => &answer[start..=end],
        _ => answer,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::Extractor;
    use std::os::unix::fs::PermissionsExt;

    fn fake_claude(dir: &std::path::Path, body: &str) -> PathBuf {
        let path = dir.join("claude");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("mode");
        path
    }

    fn input(text: &str) -> crate::ExtractInput {
        crate::ExtractInput {
            text: text.to_string(),
            source_ref: "ep-1".to_string(),
            session_id: None,
        }
    }

    #[test]
    fn parses_fenced_answer_and_runs_isolated_with_scrubbed_input() {
        let dir = tempfile::tempdir().expect("tempdir");
        let seen = dir.path().join("seen");
        let answer = serde_json::json!({
            "is_error": false,
            "result": "```json\n{\"schema_version\":1,\"candidate_memories\":[{\"kind\":\"fact\",\"statement\":\"Worker reads config from Vault\",\"confidence\":0.8,\"epistemic_status\":\"observed\",\"sources\":[\"ep-1\"],\"recommended_action\":\"review\"}]}\n```"
        });
        std::fs::write(dir.path().join("answer"), answer.to_string()).expect("answer");
        let script = format!(
            "{{ echo \"$AGENT_MEMORY_HOOKS_OFF $*\"; cat; }} > '{}'\ncat '{}'",
            seen.display(),
            dir.path().join("answer").display()
        );
        let extractor = ClaudeCliExtractor::new(fake_claude(dir.path(), &script), "haiku", 10_000);

        let found = extractor
            .extract(&input(
                "export API_KEY=oc_sk_000000000000_FAKEfakeFAKEfakeFAKE",
            ))
            .expect("extract");

        assert_eq!(found[0].statement, "Worker reads config from Vault");
        let sent = std::fs::read_to_string(seen).expect("seen");
        assert!(sent.starts_with("1 -p --safe-mode"));
        assert!(!sent.contains("FAKEfake"));
    }

    #[test]
    fn cli_errors_are_reported_as_unavailable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = "cat >/dev/null; echo '{\"is_error\":true,\"result\":\"limit reached\"}'";
        let extractor = ClaudeCliExtractor::new(fake_claude(dir.path(), script), "haiku", 10_000);
        assert!(extractor.extract(&input("text")).is_err());
        assert_eq!(
            extractor.last_remote_failure().as_deref(),
            Some(UNAVAILABLE)
        );
    }
}
