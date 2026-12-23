use std::sync::LazyLock;

use regex::Captures;
use regex::Regex;

const NAME: &str = r"(?:[A-Za-z0-9_.-]*[_.-])?(?i:key|token|secret|password|passwd|passphrase|pass|credentials?)(?:_?[0-9]{1,2})?|[A-Za-z0-9_.-]*[_.-](?i:pwd)|pwd|[A-Za-z0-9_.-]*[a-z0-9](?:Key|Token|Secret|Password|Passwd|Passphrase|Pass|Pwd|Credentials?)|[A-Za-z0-9_.-]*(?i:password|passwd|sshpass|apikey|secretkey|accesskey|privatekey|accesstoken|authtoken|clientsecret)";
const VALUE: &str = r#"\\*"[^"\n]*"?|\\*'[^'\n]*'?|`[^`\n]*`?|[^\s,;"'`]+"#;
const REDACTED_MARK: &str = "redacted";
const PRIVATE_KEY: &str = "private-key";
const API_TOKEN: &str = "api-token";
const CREDENTIAL: &str = "credential-assignment";
const AWS_ACCESS_KEY: &str = "aws-access-key";
const DISTINCTIVE_LABELS: &[&str] = &[PRIVATE_KEY, AWS_ACCESS_KEY, API_TOKEN];
const MIN_SPOKEN_SECRET_CHARS: usize = 6;
const AWS_SECRET_CHARS: usize = 40;
const MIN_RANDOM_CHARS: usize = 32;
const MIN_DIGIT_GROUPS: usize = 3;
const PLAIN_VALUES: &[&str] = &["true", "false", "null", "none", "nil", "yes", "no"];
const MIN_RANDOM_ENTROPY: f64 = 4.2;

#[derive(Clone, Copy)]
enum Check {
    Always,
    LooksSecret,
    LooksRandom,
}

struct Rule {
    pattern: Regex,
    kind: &'static str,
    label: &'static str,
    check: Check,
}

fn rule(pattern: &str, kind: &'static str, label: &'static str, check: Check) -> Option<Rule> {
    Regex::new(pattern).ok().map(|pattern| Rule {
        pattern,
        kind,
        label,
        check,
    })
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    use Check::Always;
    use Check::LooksRandom;
    use Check::LooksSecret;
    [
        rule(
            r"(?s)(?P<secret>-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|\z))",
            PRIVATE_KEY,
            PRIVATE_KEY,
            Always,
        ),
        rule(
            r"\b(?P<secret>(?:AKIA|ASIA)[A-Za-z0-9]{16})",
            AWS_ACCESS_KEY,
            AWS_ACCESS_KEY,
            Always,
        ),
        rule(
            r"\b(?P<secret>(?:gh[pousr]_|github_pat_|sk-ant-|sk-proj-)[\w.-]{4,}|(?:xox[a-z]-|xapp-)[\w.-]{3,}|(?:oc_sk_|sk_live_|sk_test_)[\w.-]{8,}|(?:sk-|rk_|glpat-|gldt-|glrt-|glptt-|glcbt-|hf_|npm_|pypi-|dckr_pat_|dop_v1_|hvs\.|ya29\.|ATATT3|SG\.)[\w.-]{12,}|AIza[\w-]{16,}|AGE-SECRET-KEY-1[A-Z0-9]{20,}|[0-9]{8,10}:AA[\w-]{30,}|eyJ[\w-]{8,}\.[\w-]{8,}(?:\.[\w-]*)?)",
            API_TOKEN,
            API_TOKEN,
            Always,
        ),
        rule(
            r#"\b[a-zA-Z][a-zA-Z0-9+.-]*://[^\s:/@"']*:(?P<secret>[^\s/@"']+)@"#,
            CREDENTIAL,
            "credential",
            Always,
        ),
        rule(
            r"[\w.-]+@[\w-]+![\w-]+\W{1,8}(?P<secret>[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12})",
            API_TOKEN,
            API_TOKEN,
            Always,
        ),
        rule(
            r"(?i)\bbearer[\s:]+(?P<secret>[\w.~+/=-]{8,})",
            API_TOKEN,
            "bearer-token",
            Always,
        ),
        rule(
            r"(?i)\bauthorization\W{1,6}basic\s+(?P<secret>[\w+/=-]{8,})",
            API_TOKEN,
            "basic-auth",
            Always,
        ),
        rule(
            &format!(
                r#"\b(?i:name)\\*["']?\s*:\s*\\*["']?(?:{NAME})\\*["']?\s*,?\s*\\*["']?(?i:value)\\*["']?\s*:\s*(?P<secret>{VALUE})"#
            ),
            CREDENTIAL,
            "credential",
            Always,
        ),
        rule(
            &format!(
                r#"(?:^|[^A-Za-z0-9_])(?:{NAME})(?:\\*["'`*]){{0,3}}[ \t]*(?::=|=>|=|:)[ \t*]*(?P<secret>{VALUE})"#
            ),
            CREDENTIAL,
            "credential",
            Always,
        ),
        rule(
            &format!(r"(?:^|\s)--?(?:{NAME})[ \t]+(?P<secret>{VALUE})"),
            CREDENTIAL,
            "credential",
            Always,
        ),
        rule(
            &format!(r"(?i)\bidentified\s+by\s+(?P<secret>{VALUE})"),
            CREDENTIAL,
            "credential",
            Always,
        ),
        rule(
            &format!(r"\bcurl\b[^\n]*?\s(?:-u|--user)[ =]?(?:[\x22'])?[^\s:\x22']+:(?P<secret>{VALUE})"),
            CREDENTIAL,
            "credential",
            Always,
        ),
        rule(
            &format!(r"\bsshpass\s+-p\s*(?P<secret>{VALUE})"),
            CREDENTIAL,
            "credential",
            Always,
        ),
        rule(
            &format!(r"\b(?:mysql|mysqldump|mysqladmin|mariadb)\b[^\n|;]*?\s-p(?P<secret>{VALUE})"),
            CREDENTIAL,
            "credential",
            Always,
        ),
        rule(
            &format!(r"\bredis-cli\b[^\n|;]*?\s-a\s+(?P<secret>{VALUE})"),
            CREDENTIAL,
            "credential",
            Always,
        ),
        rule(
            &format!(
                r"(?i)(?:mật khẩu|mat khau|\bpassword|\bpasswd|\bpass|\btoken|\bsecret|\bkey)[^\n:=|]{{0,24}}?(?:\s(?:là|la|is)\s|\s*[:=|])\W{{0,4}}(?P<secret>{VALUE})"
            ),
            CREDENTIAL,
            "credential",
            LooksSecret,
        ),
        rule(
            r#"(?i)\b(?:key|token|secret|password|passwd|bearer|auth|credential|apikey|api_key)[\s=:"'(\[]{1,16}(?P<secret>[\w+/=.-]{32,})"#,
            API_TOKEN,
            "high-entropy",
            LooksSecret,
        ),
        rule(
            r"(?P<secret>[A-Za-z0-9/+=_-]{32,})",
            API_TOKEN,
            "high-entropy",
            LooksRandom,
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
});

pub fn is_sensitive_name(name: &str) -> bool {
    static WHOLE_NAME: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(&format!("^(?:{NAME})$")).ok());
    WHOLE_NAME
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(name))
}

pub fn scrub_text(text: &str) -> (String, usize) {
    let mut hits = 0;
    let mut current = text.to_string();
    for rule in RULES.iter() {
        let next = rule.pattern.replace_all(&current, |found: &Captures| {
            let whole = found.get(0).map_or("", |all| all.as_str());
            let Some(secret) = leaked_span(rule, found) else {
                return whole.to_string();
            };
            hits += 1;
            let start = secret.start() - found.get(0).map_or(0, |all| all.start());
            let end = start + secret.len();
            format!(
                "{}[REDACTED:{}]{}",
                &whole[..start],
                rule.label,
                &whole[end..]
            )
        });
        if let std::borrow::Cow::Owned(changed) = next {
            current = changed;
        }
    }
    (current, hits)
}

pub fn scrub_json(value: serde_json::Value) -> (serde_json::Value, usize) {
    match value {
        serde_json::Value::String(text) => {
            let (clean, hits) = scrub_text(&text);
            (serde_json::Value::String(clean), hits)
        }
        serde_json::Value::Array(items) => {
            let mut hits = 0;
            let clean = items
                .into_iter()
                .map(|item| {
                    let (next, found) = scrub_json(item);
                    hits += found;
                    next
                })
                .collect();
            (serde_json::Value::Array(clean), hits)
        }
        serde_json::Value::Object(map) => {
            let mut hits = 0;
            let clean = map
                .into_iter()
                .map(|(name, item)| {
                    let (next, found) = scrub_named(&name, item);
                    hits += found;
                    (name, next)
                })
                .collect();
            (serde_json::Value::Object(clean), hits)
        }
        other => (other, 0),
    }
}

pub fn scrub_named(name: &str, value: serde_json::Value) -> (serde_json::Value, usize) {
    match value {
        serde_json::Value::String(text)
            if is_sensitive_name(name) && !text.is_empty() && !already_redacted(&text) =>
        {
            ("[REDACTED:credential]".into(), 1)
        }
        other => scrub_json(other),
    }
}

pub fn find_secret_kind(content: &str) -> Option<&'static str> {
    RULES
        .iter()
        .find(|rule| {
            rule.pattern
                .captures_iter(content)
                .any(|found| leaked_span(rule, &found).is_some())
        })
        .map(|rule| rule.kind)
}

pub fn find_token_format(content: &str) -> Option<&'static str> {
    RULES
        .iter()
        .filter(|rule| DISTINCTIVE_LABELS.contains(&rule.label))
        .find(|rule| rule.pattern.is_match(content))
        .map(|rule| rule.kind)
}

pub fn ensure_no_secrets(content: &str) -> Result<(), crate::error::LamError> {
    if let Some(kind) = find_secret_kind(content) {
        return Err(crate::error::LamError::validation(
            "E_SECRET_DETECTED",
            format!("content looks like a {kind}; refusing to store"),
        ));
    }
    Ok(())
}

fn leaked_span<'t>(rule: &Rule, found: &Captures<'t>) -> Option<regex::Match<'t>> {
    let secret = found.name("secret")?;
    let text = secret.as_str();
    let leaked = !already_redacted(text)
        && match rule.check {
            Check::Always => !is_plain_value(text),
            Check::LooksSecret => looks_secret(text),
            Check::LooksRandom => looks_random(text),
        };
    leaked.then_some(secret)
}

fn already_redacted(text: &str) -> bool {
    text.trim_start_matches(|c: char| !c.is_alphanumeric())
        .get(..REDACTED_MARK.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(REDACTED_MARK))
}

fn is_plain_value(text: &str) -> bool {
    let core = text.trim_matches(|c: char| !c.is_alphanumeric());
    PLAIN_VALUES
        .iter()
        .any(|plain| core.eq_ignore_ascii_case(plain))
}

fn digit_groups(text: &str) -> usize {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|group| !group.is_empty())
        .count()
}

fn looks_secret(text: &str) -> bool {
    let core = text.trim_matches(|c: char| !c.is_alphanumeric());
    core.chars().count() >= MIN_SPOKEN_SECRET_CHARS
        && core.is_ascii()
        && core.chars().any(|c| c.is_ascii_digit())
        && core.chars().any(|c| c.is_ascii_alphabetic())
}

fn looks_random(text: &str) -> bool {
    let has = |test: fn(&char) -> bool| text.chars().any(|c| test(&c));
    let aws_shaped = text.len() == AWS_SECRET_CHARS && !text.contains(['_', '-']);
    let token_shaped = text.len() >= MIN_RANDOM_CHARS && !text.contains('/');
    (aws_shaped || token_shaped)
        && has(char::is_ascii_uppercase)
        && has(char::is_ascii_lowercase)
        && digit_groups(text) >= MIN_DIGIT_GROUPS
        && entropy(text) >= MIN_RANDOM_ENTROPY
}

fn entropy(text: &str) -> f64 {
    let mut counts = [0usize; 256];
    for byte in text.bytes() {
        counts[byte as usize] += 1;
    }
    let total = text.len() as f64;
    counts
        .iter()
        .filter(|count| **count > 0)
        .map(|count| {
            let share = *count as f64 / total;
            -share * share.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_aws_key_shape() {
        assert_eq!(
            find_secret_kind("key AKIAIOSFODNN7EXAMPLE extra"),
            Some("aws-access-key")
        );
        assert!(ensure_no_secrets("key AKIAIOSFODNN7EXAMPLE extra").is_err());
    }
    #[test]
    fn rejects_private_key_block() {
        let block = "-----BEGIN RSA PRIVATE KEY-----\nabc";
        assert_eq!(find_secret_kind(block), Some("private-key"));
    }
    #[test]
    fn rejects_token_prefixes() {
        assert_eq!(find_secret_kind("token ghp_abc123"), Some("api-token"));
        assert_eq!(find_secret_kind("hook xoxb-123"), Some("api-token"));
    }
    #[test]
    fn accepts_ordinary_prose() {
        assert_eq!(
            find_secret_kind("Use Temporal for provisioning workflow"),
            None
        );
        assert!(ensure_no_secrets("Use Temporal for provisioning workflow").is_ok());
    }
    #[test]
    fn accepts_redacted_fixture_text() {
        let text = "Attempted connection with REDACTED credential material";
        assert_eq!(find_secret_kind(text), None);
    }
    #[test]
    fn rejects_opencode_api_key() {
        let key = "oc_sk_000000000000_FAKEfakeFAKEfakeFAKEfakeFAKEfa";
        assert_eq!(
            find_secret_kind(&format!("K='{key}'; curl https://x.example")),
            Some("api-token")
        );
    }
    #[test]
    fn rejects_more_provider_prefixes() {
        for sample in [
            "token sk-ant-abcdefghijklmnopqrst",
            "key sk_test_1234567890abcdefghij",
            "use AIzaSyAbcDefGhIjKlMnOpQrStUvWx012345 here",
            "login glpat-abcdefghijklmnopqr12 ok",
            "model hf_abcdefghijklmnop1234567890 here",
            "npm_abcdefghijklmnop1234567890 token",
            "pypi-AgEIabcdefghijklmnop1234567890 here",
            "key rk_abcdefghijklmnop1234567890 here",
        ] {
            assert_eq!(find_secret_kind(sample), Some("api-token"), "{sample}");
        }
    }
    #[test]
    fn rejects_bearer_and_assignments() {
        assert_eq!(
            find_secret_kind("Authorization: Bearer abcDEF1234567890xyz"),
            Some("api-token")
        );
        assert_eq!(
            find_secret_kind("api_key='abcDEF1234567890xyz'"),
            Some("credential-assignment")
        );
        assert_eq!(
            find_secret_kind("--api-key abcDEF1234567890xyz"),
            Some("credential-assignment")
        );
        assert_eq!(find_secret_kind("Authorization: Bearer $K"), None);
    }
    #[test]
    fn rejects_high_entropy_after_keyword() {
        assert_eq!(
            find_secret_kind("token abcDEF1234567890xyzXYZ0987654321QW extra"),
            Some("api-token")
        );
    }
    #[test]
    fn keeps_innocent_text_verbatim() {
        for text in [
            "Use Temporal for provisioning workflow",
            "the monkey typed notes all day",
            "deploy revision three to staging",
        ] {
            assert_eq!(find_secret_kind(text), None, "{text}");
        }
    }

    const FAKE: &str = "Zq7Rk2Lm9Xw4";
    const DECLARED_RULES: usize = 18;

    #[test]
    fn every_rule_compiles() {
        assert_eq!(RULES.len(), DECLARED_RULES);
        assert!(is_sensitive_name("api-key") && !is_sensitive_name("monkey"));
    }

    #[test]
    fn every_known_leak_shape_is_scrubbed() {
        for sample in [
            "{\"password\": \"FAKE\"}",
            "{\\\"password\\\": \\\"FAKE\\\"}",
            "-----BEGIN RSA PRIVATE KEY-----\nFAKEabc\ndef\n-----END RSA PRIVATE KEY-----",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nFAKEabc",
            "postgres://app:FAKE@10.0.0.5/db",
            "DB_PASS=FAKE",
            "PGPASSWORD=FAKE psql",
            "clientSecret: FAKE",
            "secretAccessKey = \"FAKE\"",
            "- name: DB_PASSWORD\n  value: FAKE",
            "[{\"name\":\"DB_PASSWORD\",\"value\":\"FAKE\"}]",
            "mật khẩu là FAKE",
            "mật khẩu root: `FAKE`",
            "the password is FAKE now",
            "| password | FAKE |",
            "**Password:** FAKE",
            "curl -u admin:FAKE https://x",
            "sshpass -p 'FAKE' ssh root@h",
            "mysql -uroot -pFAKE app",
            "redis-cli -a FAKE ping",
            "CREATE USER a IDENTIFIED BY 'FAKE'",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiFAKE.FAKEabcdefghij",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiFAKE",
            "Authorization: Basic YWRtaW46FAKE",
        ] {
            let raw = sample.replace("FAKE", FAKE);
            let (clean, hits) = scrub_text(&raw);
            assert!(hits > 0 && !clean.contains(FAKE), "{raw} -> {clean}");
            assert!(find_secret_kind(&raw).is_some(), "{raw}");
            assert_eq!(scrub_text(&clean), (clean.clone(), 0), "stable: {clean}");
            assert_eq!(find_secret_kind(&clean), None, "{clean}");
        }
    }

    #[test]
    fn proxmox_token_is_scrubbed() {
        let (clean, _) = scrub_text("svc@pve!ci=a1b2c3d4-1111-4222-8333-944445555666");
        assert_eq!(clean, "svc@pve![REDACTED:api-token]".replace("!", "!ci="));
    }

    #[test]
    fn technical_notes_survive() {
        for text in [
            "commit 94fc5bb1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f6a7 pushed",
            "session bfe307c4-abad-4d6c-8755-53c6b04125e1",
            "/Users/dev/codecommit/MemoryAgent/crates/lam-core/src/secrets.rs:120",
            "risk-assessment-framework-for-teams",
            "http://localhost:4000/@vite/client",
            "Quên mật khẩu thì vào trang đăng nhập",
            "token hết hạn sau 24 giờ",
            "mật khẩu: không đổi",
            "docker run -v $PWD:/work and IsTempKey: false",
            "--- FAIL: TestLoadBalancerListenerKeepsRules2Targets",
            "every_agent_sees_the_notes_of_the_others passed",
        ] {
            assert_eq!(scrub_text(text), (text.to_string(), 0));
        }
    }

    #[test]
    fn json_values_under_sensitive_names_are_scrubbed() {
        let (clean, hits) = scrub_json(serde_json::json!({
            "dbPassword": "letmein", "max_tokens": 5, "nested": [{"api_key": "plain"}], "name": "svc"
        }));
        assert_eq!(hits, 2);
        assert_eq!(clean["dbPassword"], "[REDACTED:credential]");
        assert_eq!(clean["nested"][0]["api_key"], "[REDACTED:credential]");
        assert_eq!(clean["name"], "svc");
    }
}
