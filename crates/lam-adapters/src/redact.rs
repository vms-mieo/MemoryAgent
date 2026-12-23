use std::collections::HashMap;

use lam_core::secrets::scrub_named;
pub use lam_core::secrets::scrub_text;

pub struct Sanitized {
    pub value: HashMap<String, serde_json::Value>,
    pub redactions: usize,
}

const NOTE_KEY: &str = "last_message_excerpt";
pub const NOTE_CAP: usize = 6000;
const STRING_CAP: usize = 2000;
const ARRAY_CAP: usize = 64;
const TAIL_SHARE: usize = 3;
const CUT_MARK: &str = "\n[...]\n";
const PAYLOAD_CAP: usize = 32768;

fn denied_key(key: &str) -> bool {
    matches!(
        key,
        "transcript"
            | "full_transcript"
            | "transcript_path"
            | "raw_output"
            | "full_output"
            | "messages"
    )
}

pub fn sanitize_payload(payload: HashMap<String, serde_json::Value>) -> Sanitized {
    let mut redactions = 0;
    let mut value = HashMap::with_capacity(payload.len());
    for (key, item) in payload {
        if denied_key(&key) {
            redactions += 1;
            continue;
        }
        let (clean, hits) = scrub_named(&key, item);
        let cap = if key == NOTE_KEY {
            NOTE_CAP
        } else {
            STRING_CAP
        };
        let (compact, dropped) = compact_value(clean, cap);
        redactions += hits + dropped;
        value.insert(key, compact);
    }
    enforce_budget(&mut value);
    Sanitized { value, redactions }
}

fn compact_value(item: serde_json::Value, cap: usize) -> (serde_json::Value, usize) {
    match item {
        serde_json::Value::String(text) => (keep_ends(&text, cap).into(), 0),
        serde_json::Value::Array(items) => {
            let mut dropped = 0;
            let compact = items
                .into_iter()
                .take(ARRAY_CAP)
                .map(|entry| {
                    let (next, count) = compact_value(entry, cap);
                    dropped += count;
                    next
                })
                .collect();
            (serde_json::Value::Array(compact), dropped)
        }
        serde_json::Value::Object(map) => {
            let mut dropped = 0;
            let mut compact = serde_json::Map::with_capacity(map.len());
            for (key, entry) in map {
                if denied_key(&key) {
                    dropped += 1;
                    continue;
                }
                let (next, count) = compact_value(entry, cap);
                dropped += count;
                compact.insert(key, next);
            }
            (serde_json::Value::Object(compact), dropped)
        }
        other => (other, 0),
    }
}

pub fn keep_ends(text: &str, cap: usize) -> String {
    let total = text.chars().count();
    if total <= cap {
        return text.to_string();
    }
    let tail = cap / TAIL_SHARE;
    let head = cap.saturating_sub(tail + CUT_MARK.chars().count());
    text.chars()
        .take(head)
        .chain(CUT_MARK.chars())
        .chain(text.chars().skip(total - tail))
        .collect()
}

fn enforce_budget(value: &mut HashMap<String, serde_json::Value>) {
    let mut serialized = serde_json::to_string(value).map(|s| s.len()).unwrap_or(0);
    while serialized > PAYLOAD_CAP {
        let target = value
            .iter()
            .filter_map(|(key, item)| match item {
                serde_json::Value::String(text) if text.len() > 500 => {
                    Some((key.clone(), text.len()))
                }
                _ => None,
            })
            .max_by_key(|(_, len)| *len)
            .map(|(key, _)| key);
        match target {
            Some(key) => {
                if let Some(serde_json::Value::String(text)) = value.get_mut(&key) {
                    *text = text.chars().take(500).collect();
                }
                serialized = serde_json::to_string(value).map(|s| s.len()).unwrap_or(0);
            }
            None => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload_of(pairs: Vec<(&str, serde_json::Value)>) -> Vec<(String, serde_json::Value)> {
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect()
    }

    fn scrubbed(input: &HashMap<String, serde_json::Value>) -> HashMap<String, serde_json::Value> {
        sanitize_payload(input.clone()).value
    }

    fn scrubbed_text(input: &HashMap<String, serde_json::Value>) -> String {
        scrubbed(input)
            .get("notes")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn drops_transcript_blobs() {
        let input = payload_of(vec![
            ("transcript", serde_json::json!("huge blob")),
            ("summary", serde_json::json!("kept")),
        ]);
        let result = sanitize_payload(input.into_iter().collect());
        assert!(!result.value.contains_key("transcript"));
        assert!(result.value.contains_key("summary"));
        assert!(result.redactions >= 1);
    }

    #[test]
    fn scrubs_token_spans() {
        let input = payload_of(vec![(
            "notes",
            serde_json::json!("token ghp_fixture0000000000000000000000 leaked"),
        )]);
        let text = scrubbed_text(&input.into_iter().collect());
        assert!(!text.contains("ghp_fixture0000000000000000000000"));
        assert!(text.contains("[REDACTED:api-token]"));
    }

    #[test]
    fn scrubs_assignment_values() {
        let input = payload_of(vec![(
            "notes",
            serde_json::json!("connect with password=hunter2 now"),
        )]);
        let text = scrubbed_text(&input.into_iter().collect());
        assert!(text.contains("[REDACTED:credential]"));
        assert!(!text.contains("hunter2"));
    }

    #[test]
    fn truncates_long_strings() {
        let long = "x".repeat(5000);
        let input = payload_of(vec![("notes", serde_json::json!(long))]);
        let result = sanitize_payload(input.into_iter().collect());
        let text = result.value["notes"].as_str().expect("string");
        assert_eq!(text.chars().count(), 2000);
    }

    #[test]
    fn long_replies_keep_their_opening_and_their_ending() {
        let reply = format!("opening {} next steps", "x".repeat(9000));
        let input = payload_of(vec![("last_message_excerpt", serde_json::json!(reply))]);
        let result = sanitize_payload(input.into_iter().collect());
        let text = result.value["last_message_excerpt"].as_str().expect("text");
        assert_eq!(text.chars().count(), NOTE_CAP);
        assert!(text.starts_with("opening") && text.ends_with("next steps"));
    }

    #[test]
    fn values_under_sensitive_names_are_dropped() {
        let input = payload_of(vec![(
            "tool_input",
            serde_json::json!({"db_password": "letmein"}),
        )]);
        let result = sanitize_payload(input.into_iter().collect());
        assert!(!result.value["tool_input"].to_string().contains("letmein"));
    }

    #[test]
    fn keeps_innocent_text_verbatim() {
        let input = payload_of(vec![(
            "summary",
            serde_json::json!("Use Temporal for provisioning workflow"),
        )]);
        let result = sanitize_payload(input.into_iter().collect());
        assert_eq!(
            result.value["summary"].as_str(),
            Some("Use Temporal for provisioning workflow")
        );
        assert_eq!(result.redactions, 0);
    }

    #[test]
    fn leaves_redacted_markers_alone() {
        let input = payload_of(vec![(
            "notes",
            serde_json::json!("Attempted connection with REDACTED credential material"),
        )]);
        let out = sanitize_payload(input.into_iter().collect());
        assert_eq!(out.redactions, 0);
    }

    #[test]
    fn scrubs_opencode_api_key() {
        let key = "oc_sk_000000000000_FAKEfakeFAKEfakeFAKEfakeFAKEfa";
        let input = payload_of(vec![(
            "notes",
            serde_json::json!(format!(
                "K='{key}'; curl https://x.example -H \"Authorization: Bearer $K\""
            )),
        )]);
        let text = scrubbed_text(&input.into_iter().collect());
        assert!(!text.contains("oc_sk_"), "prefix must be scrubbed");
        assert!(
            !text.contains("FAKEfakeFAKE"),
            "token body must be scrubbed"
        );
        assert!(text.contains("[REDACTED:api-token]"));
        assert!(text.contains("$K"), "variable reference is not a leak");
    }

    #[test]
    fn scrubs_export_assignment_with_quotes() {
        let key = "oc_sk_000000000000_FAKEfakeFAKEfakeFAKEfakeFAKEfa";
        let input = payload_of(vec![(
            "notes",
            serde_json::json!(format!(
                "printf 'export LAM_OPENAI_COMPAT_API_KEY=%s\\n' '{key}'"
            )),
        )]);
        let text = scrubbed_text(&input.into_iter().collect());
        assert!(!text.contains(key));
        assert!(!text.contains("FAKEfakeFAKE"));
        assert!(text.contains("REDACTED"));
    }

    #[test]
    fn scrubs_bearer_literal_but_not_variable() {
        let input = payload_of(vec![(
            "notes",
            serde_json::json!("Authorization: Bearer abcDEF1234567890xyz"),
        )]);
        let text = scrubbed_text(&input.into_iter().collect());
        assert!(!text.contains("abcDEF1234567890xyz"));
        let kept = payload_of(vec![(
            "notes",
            serde_json::json!("Authorization: Bearer $K"),
        )]);
        assert!(scrubbed_text(&kept.into_iter().collect()).contains("$K"));
    }

    #[test]
    fn scrubs_flag_values_and_quoted_assignments() {
        for raw in [
            "--api-key abcDEF1234567890xyz",
            "--api-key=abcDEF1234567890xyz",
            "api_key='abcDEF1234567890xyz'",
            "TOKEN=\"abcDEF1234567890xyz\"",
        ] {
            let input = payload_of(vec![("notes", serde_json::json!(raw))]);
            let text = scrubbed_text(&input.into_iter().collect());
            assert!(
                !text.contains("abcDEF1234567890xyz"),
                "value must be scrubbed in {raw}"
            );
            assert!(text.contains("REDACTED"), "marker missing in {raw}");
        }
    }

    #[test]
    fn scrubs_known_provider_prefixes() {
        for raw in [
            "token sk-ant-abcdefghijklmnopqrst leaked",
            "key sk_test_1234567890abcdefghij here",
            "use AIzaSyAbcDefGhIjKlMnOpQrStUvWx012345 here",
            "login glpat-abcdefghijklmnopqr12 here",
            "model hf_abcdefghijklmnop1234567890 here",
            "npm_abcdefghijklmnop1234567890 token",
            "pypi-AgEIabcdefghijklmnop1234567890 here",
            "key rk_abcdefghijklmnop1234567890 here",
        ] {
            let input = payload_of(vec![("notes", serde_json::json!(raw))]);
            let text = scrubbed_text(&input.into_iter().collect());
            assert!(
                text.contains("[REDACTED:api-token]"),
                "prefix must be scrubbed in {raw}: {text}"
            );
        }
    }

    #[test]
    fn scrubs_high_entropy_secret_after_keyword() {
        let input = payload_of(vec![(
            "notes",
            serde_json::json!("token abcDEF1234567890xyzXYZ0987654321QW extra"),
        )]);
        let text = scrubbed_text(&input.into_iter().collect());
        assert!(!text.contains("abcDEF1234567890xyzXYZ0987654321QW"));
        assert!(text.contains("[REDACTED:high-entropy]"));
    }

    #[test]
    fn keeps_ordinary_prose_verbatim() {
        for raw in [
            "Use Temporal for provisioning workflow",
            "the monkey typed notes all day",
            "password: hunter2 is only an example here",
        ] {
            let input = payload_of(vec![("notes", serde_json::json!(raw))]);
            let text = scrubbed_text(&input.into_iter().collect());
            if raw.contains("password") {
                assert!(text.contains("REDACTED"));
                assert!(!text.contains("hunter2"));
            } else {
                assert_eq!(text, raw);
            }
        }
    }
}
