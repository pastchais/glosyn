pub(super) const REVERSE_POS: [&str; 7] = ["v.", "n.", "adj.", "adv.", "prep.", "conj.", "pron."];

pub fn normalize_pos_tag(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    match trimmed.as_str() {
        "n" | "noun" => "n.".into(),
        "v" | "verb" => "v.".into(),
        "vt" | "transitive verb" => "vt.".into(),
        "vi" | "intransitive verb" => "vi.".into(),
        "a" | "adj" | "adjective" => "adj.".into(),
        "ad" | "adv" | "adverb" => "adv.".into(),
        "prep" | "preposition" => "prep.".into(),
        "conj" | "conjunction" => "conj.".into(),
        "pron" | "pronoun" => "pron.".into(),
        "int" | "interj" | "interjection" => "int.".into(),
        "art" | "article" => "art.".into(),
        "num" | "numeral" => "num.".into(),
        "aux" | "auxiliary" | "auxiliary verb" => "aux.".into(),
        "abbr" | "abbreviation" => "abbr.".into(),
        "pl" | "plural" => "pl.".into(),
        other
            if !other.is_empty()
                && other.len() <= 8
                && other
                    .chars()
                    .all(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '&')) =>
        {
            format!("{other}.")
        }
        _ => raw.trim().to_owned(),
    }
}

pub fn split_pos_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    if let Some(rest_after_open) = trimmed.strip_prefix('[')
        && let Some(close) = rest_after_open.find(']')
        && (1..=12).contains(&close)
    {
        let tag = &trimmed[..=close + 1];
        let rest = rest_after_open[close + 1..].trim_start();
        if !rest.is_empty() {
            return Some((tag.to_owned(), rest.to_owned()));
        }
    }
    let dot = trimmed.find('.')?;
    if dot == 0 || dot > 9 {
        return None;
    }
    let prefix_raw = &trimmed[..dot];
    if !prefix_raw
        .chars()
        .all(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '&'))
    {
        return None;
    }
    let rest = trimmed[dot + 1..].trim_start();
    if rest.is_empty() {
        return None;
    }
    Some((normalize_pos_tag(&trimmed[..=dot]), rest.to_owned()))
}

/// Strip surrounding punctuation/quotes from selected words (`"record,"` -> `"record"`).
pub fn clean_lookup_word(raw: &str) -> &str {
    raw.trim()
        .trim_matches(|c: char| {
            (c.is_ascii_punctuation() && !matches!(c, '-' | '\''))
                || matches!(
                    c,
                    '“' | '”'
                        | '‘'
                        | '’'
                        | '，'
                        | '。'
                        | '；'
                        | '：'
                        | '！'
                        | '？'
                        | '（'
                        | '）'
                        | '【'
                        | '】'
                )
        })
        .trim()
}

pub fn is_short_cjk_word_query(raw: &str) -> bool {
    let text = clean_lookup_word(raw);
    let count = text.chars().count();
    (1..=4).contains(&count)
        && !text.contains(char::is_whitespace)
        && text
            .chars()
            .all(|c| matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF))
}

pub(super) fn is_reverse_headword(word: &str) -> bool {
    (2..=18).contains(&word.len()) && !word.contains([' ', '-', '\''])
}

pub(super) fn visit_reverse_terms(meanings: &str, mut visit: impl FnMut(&str, u8)) {
    for (pos, rest) in meanings.lines().filter_map(split_pos_line) {
        let pos = match pos.as_str() {
            "vt." | "vi." | "vt./vi." | "vt.&vi." => "v.",
            other => other,
        };
        let Some(rank) = REVERSE_POS.iter().position(|&tag| tag == pos) else {
            continue;
        };
        for term in rest
            .split([',', '，', '、', ';', '；', '(', '（', ')', '）', ']'])
            .map(str::trim)
        {
            if is_short_cjk_word_query(term) && clean_lookup_word(term) == term {
                visit(term, rank as u8);
            }
        }
    }
}
