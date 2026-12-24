//! Developer identifier splitting, candidate extraction, and WYSIWYG case conversion
//! (`camelCase`, `PascalCase`, `snake_case`, `CONSTANT_CASE`, `kebab-case`).

pub fn styles() -> Vec<&'static str> {
    vec!["lowerCamel", "upperCamel", "snake", "constant", "kebab"]
}

pub fn label(style: &str) -> &'static str {
    match style {
        "lowerCamel" => "小驼峰",
        "upperCamel" => "大驼峰",
        "snake" => "下划线",
        "constant" => "常量",
        "kebab" => "短横线",
        _ => "",
    }
}

fn strip_trailing_cjk_annotation(s: &str) -> &str {
    for (open, close) in [('(', ')'), ('（', '）'), ('[', ']'), ('【', '】')] {
        if let Some(rest) = s.strip_suffix(close)
            && let Some(idx) = rest.rfind(open)
        {
            let inside = &rest[idx + open.len_utf8()..];
            if !inside.is_ascii() {
                return rest[..idx].trim();
            }
        }
    }
    s
}

fn strip_leading_pos_prefix(s: &str) -> &str {
    let trimmed = s.trim();
    if let Some(dot) = trimmed.find('.')
        && (1..=6).contains(&dot)
        && trimmed[..dot]
            .chars()
            .all(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '&'))
    {
        let prefix_lower = trimmed[..dot].to_ascii_lowercase();
        if matches!(
            prefix_lower.as_str(),
            "n" | "v"
                | "vt"
                | "vi"
                | "a"
                | "adj"
                | "ad"
                | "adv"
                | "prep"
                | "conj"
                | "pron"
                | "v/n"
                | "n/v"
                | "vt/vi"
        ) {
            return trimmed[dot + 1..].trim_start();
        }
    }
    trimmed
}

/// Extract a clean identifier candidate from single-line or multi-line translator /
/// dictionary outputs (e.g. `"Get user's config."`, `` `user.profile.id` ``,
/// `"v. configure / deploy"`, or `"Get user config (获取用户配置)"`).
pub fn sanitize_candidate(raw: &str) -> Option<String> {
    let trimmed_all = raw.trim();
    if trimmed_all.is_empty() {
        return None;
    }

    // Pick the primary translation line when output is a dictionary entry (`/ipa/\n...`)
    // or an AI Explain-mode response (`Translation\n\n- bullet`), while rejecting plain
    // multi-line paragraphs (`First line\nSecond line`).
    let candidate_line = if !trimmed_all.contains('\n') {
        trimmed_all
    } else {
        let first_non_empty = trimmed_all.lines().map(str::trim).find(|l| !l.is_empty())?;
        let is_ipa_header = first_non_empty.starts_with('/')
            && first_non_empty.ends_with('/')
            && first_non_empty.len() > 2;
        let has_explain_break = trimmed_all.contains("\n\n");
        if is_ipa_header {
            trimmed_all
                .lines()
                .map(str::trim)
                .skip(1)
                .find(|l| !l.is_empty() && l.chars().any(|c| c.is_ascii_alphabetic()))?
        } else if has_explain_break {
            first_non_empty
        } else {
            return None;
        }
    };

    let mut s = strip_trailing_cjk_annotation(candidate_line);
    s = strip_leading_pos_prefix(s);

    // If a dictionary line lists multiple synonyms separated by `/` or `;` or `,`
    // (e.g. `"configure / deploy"` or `"configuration; setup"`), take the primary one
    // unless it looks like a conversational sentence (`Hello, how are you?`).
    if !s.ends_with(['?', '!', '？', '！']) {
        if let Some((first, _)) = s.split_once([';', '；']) {
            s = first.trim();
        }
        if s.contains(" / ")
            && let Some((first, _)) = s.split_once(" / ")
        {
            s = first.trim();
        }
    }

    // Reject conversational questions/exclamations or comma-separated sentences.
    if s.contains(['?', '!', '？', '！', ',', '，']) {
        return None;
    }

    let trim_chars = |c: char| {
        matches!(
            c,
            '.' | ':' | '"' | '\'' | '`' | '“' | '”' | '‘' | '’' | '。' | '：' | '$' | '@'
        )
    };
    s = s.trim_matches(trim_chars).trim();
    if s.is_empty() || s.len() > 96 {
        return None;
    }

    // Merge English possessives (`user's` -> `users`, `users'` -> `users`).
    let normalized = s
        .replace("’s", "s")
        .replace("'s", "s")
        .replace("’S", "S")
        .replace("'S", "S")
        .replace(['’', '\''], "")
        .replace("::", " ");

    if !normalized.chars().any(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    if !normalized
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' ' | '/' | '.'))
    {
        return None;
    }
    Some(normalized)
}

/// Split an identifier or phrase into clean alphanumeric words. Handles
/// separators (`_`, `-`, `/`, `.`, `::`, space), camelCase, digits, and acronym
/// boundaries such as `HTTPServer` -> `HTTP`, `Server`.
pub fn split_words(text: &str) -> Vec<String> {
    let cleaned = sanitize_candidate(text).unwrap_or_else(|| {
        text.replace("’s", "s")
            .replace("'s", "s")
            .replace(['’', '\''], "")
            .replace("::", " ")
    });
    let has_spaces = cleaned.contains(' ');
    let chars: Vec<char> = cleaned.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();

    let flush = |current: &mut String, words: &mut Vec<String>| {
        if !current.is_empty() {
            words.push(std::mem::take(current));
        }
    };

    for (i, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            flush(&mut current, &mut words);
            continue;
        }
        if !current.is_empty() {
            let prev = current.chars().last().unwrap_or(c);
            let next = chars.get(i + 1).copied();
            let camel_boundary = c.is_uppercase()
                && (prev.is_lowercase()
                    || prev.is_ascii_digit()
                    || (prev.is_uppercase() && next.is_some_and(|n| n.is_lowercase())));
            let digit_boundary = (c.is_ascii_digit() && prev.is_alphabetic())
                || (c.is_alphabetic() && prev.is_ascii_digit());
            if camel_boundary || digit_boundary {
                flush(&mut current, &mut words);
            }
        }
        current.push(c);
    }
    flush(&mut current, &mut words);

    // Strip noise articles (`a`, `an`, `the`) and leading infinitive `to` only in
    // space-separated natural English phrases (`"To get the user config"` -> `get`, `user`, `config`).
    if has_spaces && words.len() > 1 {
        let mut filtered = Vec::with_capacity(words.len());
        for (idx, w) in words.iter().enumerate() {
            let lower = w.to_ascii_lowercase();
            if matches!(lower.as_str(), "a" | "an" | "the") {
                continue;
            }
            if idx == 0 && lower == "to" && words.len() >= 2 {
                continue;
            }
            filtered.push(w.clone());
        }
        if !filtered.is_empty() {
            words = filtered;
        }
    }

    words
}

fn sentence_word_score(words: &[&str]) -> f32 {
    let mut score = 0.0;
    for (index, word) in words.iter().enumerate() {
        let lower = word.to_ascii_lowercase();
        if index == 0 && lower == "to" {
            continue;
        }
        if matches!(lower.as_str(), "a" | "an" | "the") {
            score += 0.5;
            continue;
        }
        if matches!(
            lower.as_str(),
            "i" | "me"
                | "my"
                | "mine"
                | "we"
                | "us"
                | "our"
                | "ours"
                | "you"
                | "your"
                | "yours"
                | "he"
                | "him"
                | "his"
                | "she"
                | "her"
                | "hers"
                | "it"
                | "its"
                | "they"
                | "them"
                | "their"
                | "theirs"
                | "this"
                | "that"
                | "these"
                | "those"
                | "who"
                | "whom"
                | "whose"
                | "which"
                | "what"
                | "someone"
                | "something"
                | "anyone"
                | "anything"
                | "everyone"
                | "everything"
                | "nobody"
                | "nothing"
                | "there"
                | "here"
                | "please"
                | "not"
                | "no"
                | "am"
                | "is"
                | "are"
                | "was"
                | "were"
                | "be"
                | "been"
                | "being"
                | "have"
                | "has"
                | "had"
                | "having"
                | "do"
                | "does"
                | "did"
                | "will"
                | "would"
                | "shall"
                | "should"
                | "can"
                | "could"
                | "may"
                | "might"
                | "must"
                | "ought"
                | "when"
                | "while"
                | "because"
                | "if"
                | "unless"
                | "although"
                | "though"
                | "since"
                | "until"
                | "whether"
                | "where"
                | "why"
                | "how"
                | "but"
                | "and"
                | "or"
                | "so"
                | "than"
                | "as"
                | "then"
        ) {
            score += 1.0;
            continue;
        }
        if matches!(
            lower.as_str(),
            "on" | "in"
                | "at"
                | "for"
                | "with"
                | "without"
                | "from"
                | "into"
                | "onto"
                | "of"
                | "by"
                | "about"
                | "after"
                | "before"
                | "during"
                | "between"
                | "among"
                | "through"
                | "over"
                | "under"
                | "against"
                | "upon"
                | "to"
        ) {
            score += 0.5;
        }
    }
    score
}

fn looks_like_english_sentence(raw: &str, cleaned: &str) -> bool {
    if !cleaned.contains(' ')
        || raw.contains('\n')
        || cleaned.contains(['_', '-', '/', '\\', ':', '.'])
    {
        return false;
    }
    let tokens: Vec<&str> = cleaned.split_whitespace().collect();
    let score = sentence_word_score(&tokens);
    let ends_sentence = raw.trim_end().ends_with('.') || raw.contains(". ");
    score >= 2.0
        || (ends_sentence && tokens.len() >= 3 && score >= 1.0)
        || (tokens.len() >= 4 && score >= 1.5)
}

/// Whether `text` (a translation output or phrase) is suitable for showing the
/// developer identifier naming strip.
pub fn is_identifier_like(text: &str) -> bool {
    let Some(cleaned) = sanitize_candidate(text) else {
        return false;
    };
    let words = split_words(&cleaned);
    if !(1..=8).contains(&words.len()) {
        return false;
    }
    !looks_like_english_sentence(text, &cleaned)
}

/// Whether `source` typed/selected by the user is an English word, phrase, or
/// code identifier (`camelCase`, `snake_case`, `kebab-case`, `dot.case`, etc.)
/// that warrants direct naming conversion even when translating into CJK.
pub fn is_convertible_source(text: &str) -> bool {
    // Only show on single-line source inputs so multi-line paragraphs stay clean.
    if text.trim().contains('\n') {
        return false;
    }
    is_identifier_like(text)
}

/// Whether `text` deserves the naming strip in the full composer: code tokens and
/// multi-word phrases qualify, while a single plain English word (e.g. `ephemeral`)
/// stays clean.
pub fn is_convertible_source_strict(text: &str) -> bool {
    is_code_identifier(text) || (is_convertible_source(text) && split_words(text).len() >= 2)
}

/// Only show naming shortcuts in the compact panel for tokens with a visible code boundary.
pub fn is_code_identifier(text: &str) -> bool {
    let token = text.trim().trim_matches('`');
    if token.len() > 96
        || token.contains(['/', '\\', '@'])
        || token.contains(char::is_whitespace)
        || !is_convertible_source(token)
    {
        return false;
    }
    let bytes = token.as_bytes();
    let camel = bytes.windows(2).any(|pair| {
        (pair[0].is_ascii_lowercase() || pair[0].is_ascii_digit()) && pair[1].is_ascii_uppercase()
    });
    let acronym = bytes.windows(3).any(|triple| {
        triple[0].is_ascii_uppercase()
            && triple[1].is_ascii_uppercase()
            && triple[2].is_ascii_lowercase()
    });
    camel
        || acronym
        || token
            .trim_matches(['.', '-', '_', ':'])
            .contains(['.', '-', '_', ':'])
}

/// Whether two identifier/phrase strings resolve to the exact same case-insensitive
/// word sequence, meaning their naming conversion outputs would be identical.
pub fn same_words(a: &str, b: &str) -> bool {
    let wa = split_words(a);
    let wb = split_words(b);
    !wa.is_empty()
        && wa.len() == wb.len()
        && wa.iter().zip(&wb).all(|(x, y)| x.eq_ignore_ascii_case(y))
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => {
            let mut out = first.to_uppercase().collect::<String>();
            out.push_str(&chars.as_str().to_lowercase());
            out
        }
        None => String::new(),
    }
}

#[cfg(test)]
pub fn format(text: &str, style: &str) -> String {
    format_words(&split_words(text), text, style)
}

fn format_words(words: &[String], text: &str, style: &str) -> String {
    if words.is_empty() {
        return String::new();
    }
    match style {
        "lowerCamel" => {
            let mut out = words[0].to_lowercase();
            for word in &words[1..] {
                out.push_str(&capitalize(word));
            }
            out
        }
        "upperCamel" => words.iter().map(|w| capitalize(w)).collect(),
        "snake" => words
            .iter()
            .map(|w| w.to_lowercase())
            .collect::<Vec<_>>()
            .join("_"),
        "constant" => words
            .iter()
            .map(|w| w.to_uppercase())
            .collect::<Vec<_>>()
            .join("_"),
        "kebab" => words
            .iter()
            .map(|w| w.to_lowercase())
            .collect::<Vec<_>>()
            .join("-"),
        _ => text.to_string(),
    }
}

/// Compute `(style, formatted_identifier)` pairs for UI display, deduplicating
/// identical outputs on single-word inputs (`config` / `Config` / `CONFIG`) while
/// keeping all distinct styles on multi-word identifiers.
pub fn format_candidates(text: &str, enabled_styles: &[String]) -> Vec<(String, String)> {
    let words = split_words(text);
    if !(1..=8).contains(&words.len()) {
        return Vec::new();
    }
    let single_word = words.len() == 1;
    let mut out: Vec<(String, String)> = Vec::with_capacity(enabled_styles.len());
    for style in enabled_styles {
        let formatted = format_words(&words, text, style);
        if formatted.is_empty() {
            continue;
        }
        if single_word && out.iter().any(|(_, existing)| existing == &formatted) {
            continue;
        }
        out.push((style.clone(), formatted));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_naming_is_only_available_for_code_tokens() {
        for token in [
            "HTTPServer",
            "retryIntervalMs",
            "user_id",
            "get-user",
            "std::sync::Mutex",
            "app.config",
            "`getValue`",
        ] {
            assert!(is_code_identifier(token), "{token}");
        }
        for text in [
            "configuration",
            "Hello.",
            "HTTP",
            "Get user info",
            "https://example.com",
            "foo@example.com",
            "获取用户配置",
            "user_id is ready",
        ] {
            assert!(!is_code_identifier(text), "{text}");
        }
    }

    #[test]
    fn strict_source_requires_code_token_or_multi_word_phrase() {
        for text in [
            "ephemeral",
            "hello",
            "configuration",
            "Hello.",
            "HTTP",
            "  hello  ",
        ] {
            assert!(!is_convertible_source_strict(text), "{text}");
        }
        for text in [
            "getUserProfile",
            "user.profile.name",
            "user_id",
            "std::sync::Mutex",
            "`getValue`",
            "hello world",
            "Get user info",
            "To get the user's configuration.",
        ] {
            assert!(is_convertible_source_strict(text), "{text}");
        }
        // Strict only narrows the single-word case, never widens the existing gate.
        assert!(is_convertible_source("configuration"));
        assert!(!is_convertible_source_strict("configuration"));
        assert!(!is_convertible_source_strict("first line\nsecond line"));
    }

    #[test]
    fn english_sentences_are_rejected_while_identifiers_and_short_phrases_convert() {
        for sentence in [
            "We will ship the update on Friday.",
            "This function returns an error when the file is missing",
            "This function returns an error when the file is missing.",
            "Please configure the proxy",
            "There is a bug in the parser",
            "The service is unavailable",
            "They test code.",
        ] {
            assert!(!is_identifier_like(sentence), "{sentence}");
            assert!(!is_convertible_source(sentence), "{sentence}");
            assert!(!is_convertible_source_strict(sentence), "{sentence}");
        }
        for identifier in [
            "retry_interval_ms",
            "userId",
            "HTTPServer",
            "kebab-case",
            "dot.case",
            "std::io::Error",
            "getUserProfile",
            "user_id",
            "`getValue`",
        ] {
            assert!(is_identifier_like(identifier), "{identifier}");
            assert!(is_convertible_source(identifier), "{identifier}");
            assert!(is_convertible_source_strict(identifier), "{identifier}");
        }
        for phrase in [
            "get user config",
            "max retry count",
            "create order request",
            "To get the user config",
            "Get user config",
            "hello world",
            "Get user info",
            "User's profile",
            "Get user configuration.",
            "To get the user's configuration.",
        ] {
            assert!(is_identifier_like(phrase), "{phrase}");
            assert!(is_convertible_source(phrase), "{phrase}");
            assert!(is_convertible_source_strict(phrase), "{phrase}");
        }
    }

    #[test]
    fn splits_acronyms_dots_namespaces_and_translator_annotations() {
        assert_eq!(split_words("HTTPServer"), vec!["HTTP", "Server"]);
        assert_eq!(
            split_words("user.profile.id"),
            vec!["user", "profile", "id"]
        );
        assert_eq!(
            split_words("std::sync::Mutex"),
            vec!["std", "sync", "Mutex"]
        );
        assert_eq!(split_words("$user_id"), vec!["user", "id"]);
        assert_eq!(
            split_words("already-kebab-case"),
            vec!["already", "kebab", "case"]
        );
        assert!(is_identifier_like("Get user configuration."));
        assert!(is_identifier_like("Get user configuration (获取用户配置)"));
        assert!(is_identifier_like("/kənˈfɪɡ/\nv. configure / setup"));
        assert!(is_identifier_like("`getUserConfig`"));
        assert!(is_identifier_like("User's profile"));
        assert!(is_convertible_source("getUserProfile"));
        assert!(is_convertible_source("configuration"));
        assert!(is_convertible_source("user.profile.name"));
    }

    #[test]
    fn formats_styles_and_dedupes_single_word_candidates() {
        assert_eq!(format("hello world", "lowerCamel"), "helloWorld");
        assert_eq!(
            format("To get the user's configuration.", "lowerCamel"),
            "getUsersConfiguration"
        );
        assert_eq!(format("isAValidToken", "snake"), "is_a_valid_token");
        assert_eq!(format("hello world", "upperCamel"), "HelloWorld");
        assert_eq!(format("HelloWorld", "snake"), "hello_world");
        assert_eq!(format("HelloWorld", "constant"), "HELLO_WORLD");
        assert_eq!(format("HelloWorld", "kebab"), "hello-world");

        let all_styles: Vec<String> = styles().into_iter().map(str::to_owned).collect();
        let one_word = format_candidates("config", &all_styles);
        assert_eq!(one_word.len(), 3); // config, Config, CONFIG

        let two_words = format_candidates("user config", &all_styles);
        assert_eq!(two_words.len(), 5);

        assert!(!is_identifier_like("Hello, how are you?"));
        assert!(!is_identifier_like("How are you?"));

        assert!(same_words("Glosyn", "glosyn"));
        assert!(same_words("userConfig", "user_config"));
        assert!(same_words("get_user_config", "Get user config"));
        assert!(!same_words("Glosyn", "Gloss"));
        assert!(!same_words("获取用户配置", "get user config"));
    }
}
