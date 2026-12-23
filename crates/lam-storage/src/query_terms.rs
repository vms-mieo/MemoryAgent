const MAX_TERMS: usize = 24;
const MAX_RAW_TOKENS: usize = 10;
const MIN_TERM_CHARS: usize = 2;
const MIN_PREFIX_CHARS: usize = 4;
const MIN_MATCHED_TERMS: usize = 2;
const EXCERPT_STEP_WORDS: usize = 8;
const MIN_MATCHED_SHARE: f64 = 0.25;
const SYLLABLE_WEIGHT: f64 = 0.5;

const COMMON_WORDS: &str = "
nhé hãy cho có bạn không để lại đi tôi phần xem ở đang và dùng làm này được rồi chưa thì đã như là
vào của các nào muốn sao đó thêm khi vẫn gì với thấy phải vậy bị cần ko nữa trên luôn một mà cả vì
hiện nhưng thể còn lên xong chỗ theo đúng những trong từ sẽ đến chỉ về giờ hết đâu tại khác cũng
trước ra thôi nó anh em mình tiếp tục đc nếu nhiều quá à nên cách hơn đây giúp ạ nha nhá ấy ý thế
rất hay hoặc bằng do lúc sau vừa đều mọi việc cái con người ta họ chúng tất kiểm tra lỗi sửa chạy
tạo tìm thử báo hoàn thành toàn bộ kỹ mới cũ biết nghĩ cứ bắt đầu từng chung nhất thông tin nói hỏi ok oke okay yes no
the an and or of to in on at is are was were be been it this that these those for with from by as
do does did can could should would will please you your we our me my now then so if not but just
let make get need want check fix code commit push test review continue go
";

fn tokens(raw: &str) -> impl Iterator<Item = String> + '_ {
    raw.split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
}

pub(crate) fn salient_terms(raw: &str) -> Vec<String> {
    let common: std::collections::HashSet<&str> = COMMON_WORDS.split_whitespace().collect();
    let mut seen = std::collections::HashSet::new();
    tokens(raw)
        .filter(|token| token.chars().count() >= MIN_TERM_CHARS)
        .filter(|token| !common.contains(token.as_str()))
        .filter(|token| seen.insert(token.clone()))
        .take(MAX_TERMS)
        .collect()
}

pub(crate) fn any_of(terms: &[String]) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    let quoted: Vec<String> = terms.iter().map(|term| format!("\"{term}\"")).collect();
    Some(quoted.join(" OR "))
}

pub(crate) fn fallback_query(raw: &str) -> Option<String> {
    any_of(&salient_terms(raw))
        .or_else(|| any_of(&tokens(raw).take(MAX_RAW_TOKENS).collect::<Vec<_>>()))
}

fn matched_terms(terms: &[String], text: &str) -> Vec<bool> {
    let words: std::collections::HashSet<String> =
        text.lines().map(without_label).flat_map(tokens).collect();
    terms
        .iter()
        .map(|term| words.iter().any(|word| same_stem(word, term)))
        .collect()
}

pub(crate) fn matched_term_count(terms: &[String], text: &str) -> usize {
    matched_terms(terms, text)
        .into_iter()
        .filter(|hit| *hit)
        .count()
}

pub(crate) fn term_weights(
    conn: &rusqlite::Connection,
    index: &str,
    terms: &[String],
) -> Result<Vec<f64>, lam_core::LamError> {
    let storage = |e: rusqlite::Error| lam_core::LamError::storage(e.to_string());
    let total: i64 = conn
        .query_row(&format!("SELECT count(*) FROM {index}"), [], |row| {
            row.get(0)
        })
        .map_err(storage)?;
    let mut statement = conn
        .prepare(&format!(
            "SELECT count(*) FROM {index} WHERE {index} MATCH ?1"
        ))
        .map_err(storage)?;
    terms
        .iter()
        .map(|term| {
            let found: i64 = statement
                .query_row([format!("\"{term}\"")], |row| row.get(0))
                .map_err(storage)?;
            if found == 0 {
                return Ok(0.0);
            }
            let rarity = ((total as f64 + 1.0) / (found as f64 + 0.5)).ln().max(0.1);
            Ok(if term.is_ascii() {
                rarity
            } else {
                rarity * SYLLABLE_WEIGHT
            })
        })
        .collect()
}

pub(crate) fn keep_relevant<T>(
    terms: &[String],
    weights: &[f64],
    candidates: Vec<T>,
    text_of: impl Fn(&T) -> &str,
) -> Vec<T> {
    let total: f64 = weights.iter().sum();
    let mut scored: Vec<(f64, usize, T)> = candidates
        .into_iter()
        .map(|candidate| {
            let matched = matched_terms(terms, text_of(&candidate));
            let count = matched.iter().filter(|hit| **hit).count();
            let weight = matched
                .iter()
                .zip(weights)
                .filter(|(hit, _)| **hit)
                .map(|(_, weight)| weight)
                .sum();
            (weight, count, candidate)
        })
        .collect();
    let best = scored
        .iter()
        .map(|(weight, _, _)| *weight)
        .fold(0.0, f64::max);
    let required_weight = (best / 2.0).max(total * MIN_MATCHED_SHARE);
    let required_count = terms.len().min(MIN_MATCHED_TERMS);
    scored.retain(|(weight, count, _)| *count >= required_count && *weight >= required_weight);
    scored.sort_by(|left, right| right.0.total_cmp(&left.0));
    scored
        .into_iter()
        .map(|(_, _, candidate)| candidate)
        .collect()
}

pub fn focused_excerpt(text: &str, query: &str, limit: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let terms = salient_terms(query);
    let window =
        |start: usize| -> String { words[start..].join(" ").chars().take(limit).collect() };
    let opening = window(0);
    let mut best = (matched_term_count(&terms, &opening), opening);
    for start in (EXCERPT_STEP_WORDS..words.len()).step_by(EXCERPT_STEP_WORDS) {
        let candidate = window(start);
        let matches = matched_term_count(&terms, &candidate);
        if matches > best.0 {
            best = (matches, format!("...{candidate}"));
        }
    }
    best.1
}

fn without_label(line: &str) -> &str {
    match line.split_once(": ") {
        Some((label, rest)) if label.chars().all(|c| c.is_ascii_lowercase() || c == '_') => rest,
        _ => line,
    }
}

fn same_stem(word: &str, term: &str) -> bool {
    word == term
        || (term.chars().count() >= MIN_PREFIX_CHARS && word.starts_with(term))
        || (word.chars().count() >= MIN_PREFIX_CHARS && term.starts_with(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_topic_words_beyond_the_tenth_token() {
        let terms = salient_terms(
            "bạn hãy kiểm tra lại giúp mình xem phần này bị lỗi gì với kafka console topic nhé",
        );
        assert_eq!(terms, ["kafka", "console", "topic"]);
    }

    #[test]
    fn generic_prompts_have_no_salient_terms() {
        for prompt in ["tiếp tục đi", "ok commit push giúp mình", "continue"] {
            assert!(salient_terms(prompt).is_empty(), "{prompt}");
        }
    }

    #[test]
    fn explicit_search_for_a_common_word_still_has_a_query() {
        assert_eq!(fallback_query("lỗi?").as_deref(), Some("\"lỗi\""));
        assert_eq!(fallback_query("?!"), None);
    }

    #[test]
    fn weak_matches_are_dropped_when_a_strong_one_exists() {
        let terms = salient_terms("kafka topic retention cluster broker");
        let weights = vec![1.0; terms.len()];
        let kept = keep_relevant(
            &terms,
            &weights,
            vec!["kafka topic only", "kafka topic retention cluster broker"],
            |text| text,
        );
        assert_eq!(kept, ["kafka topic retention cluster broker"]);
        assert!(keep_relevant(&terms, &weights, vec!["one kafka mention"], |text| text).is_empty());
    }

    #[test]
    fn everyday_words_do_not_outweigh_the_rare_topic_word() {
        let terms: Vec<String> = ["mặc", "định", "giữ", "agentmemory", "hook"]
            .map(String::from)
            .to_vec();
        let weights = [1.4, 1.1, 1.2, 7.0, 4.5];
        let kept = keep_relevant(
            &terms,
            &weights,
            vec!["giữ mức zoom mặc định", "agentmemory hook cũ"],
            |text| text,
        );
        assert_eq!(kept, ["agentmemory hook cũ"]);
        assert!(keep_relevant(&terms, &weights, vec!["zoom mặc định"], |text| text).is_empty());
    }

    #[test]
    fn excerpt_moves_to_the_matching_passage() {
        let text = format!(
            "{} kafka topic retention is seven days",
            "filler ".repeat(60)
        );
        let excerpt = focused_excerpt(&text, "kafka topic", 80);
        assert!(excerpt.contains("kafka topic"), "{excerpt}");
        assert!(excerpt.chars().count() <= 83);
        assert_eq!(focused_excerpt("short note", "", 80), "short note");
    }

    #[test]
    fn storage_labels_do_not_count_as_matches() {
        let terms = salient_terms("user request timeouts");
        assert_eq!(
            matched_term_count(&terms, "user_request: raise the timeout"),
            1
        );
    }
}
