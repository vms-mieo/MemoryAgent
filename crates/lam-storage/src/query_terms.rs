const MAX_TERMS: usize = 24;
const MAX_RAW_TOKENS: usize = 10;
const MIN_TERM_CHARS: usize = 2;
const MIN_PREFIX_CHARS: usize = 4;
const MIN_MATCHED_TERMS: usize = 2;
const EXCERPT_STEP_WORDS: usize = 8;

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

pub(crate) fn matched_term_count(terms: &[String], text: &str) -> usize {
    let words: std::collections::HashSet<String> =
        text.lines().map(without_label).flat_map(tokens).collect();
    terms
        .iter()
        .filter(|term| words.iter().any(|word| same_stem(word, term)))
        .count()
}

pub(crate) fn keep_relevant<T>(
    terms: &[String],
    candidates: Vec<T>,
    text_of: impl Fn(&T) -> &str,
) -> Vec<T> {
    let mut scored: Vec<(usize, T)> = candidates
        .into_iter()
        .map(|candidate| (matched_term_count(terms, text_of(&candidate)), candidate))
        .collect();
    let best = scored
        .iter()
        .map(|(matches, _)| *matches)
        .max()
        .unwrap_or(0);
    let required = terms.len().min(MIN_MATCHED_TERMS).max(best.div_ceil(2));
    scored.retain(|(matches, _)| *matches >= required);
    scored.sort_by_key(|(matches, _)| std::cmp::Reverse(*matches));
    scored.into_iter().map(|(_, candidate)| candidate).collect()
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
        let kept = keep_relevant(
            &terms,
            vec!["kafka topic only", "kafka topic retention cluster broker"],
            |text| text,
        );
        assert_eq!(kept, ["kafka topic retention cluster broker"]);
        assert!(keep_relevant(&terms, vec!["one kafka mention"], |text| text).is_empty());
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
