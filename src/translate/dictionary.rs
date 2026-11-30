//! Local offline English-Chinese dictionary backed by embedded ECDICT, with
//! external dictionary overrides, English inflection lemmatization, verb/noun
//! derivational family discovery, and CJK-to-English lexical reverse lookup.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};

use flate2::read::GzDecoder;

use super::{DictionaryEntry, PosItem, Request, TranslateError, parse_pos_items};

#[derive(Clone)]
struct RawEntry {
    phonetic: String,
    meanings: String,
}

type DictMap = HashMap<String, RawEntry>;

static ENTRIES: OnceLock<RwLock<Option<Arc<DictMap>>>> = OnceLock::new();

fn slot() -> &'static RwLock<Option<Arc<DictMap>>> {
    ENTRIES.get_or_init(|| RwLock::new(None))
}

fn parse_csv_into<R: Read>(reader: R, delimiter: u8, overwrite: bool, map: &mut DictMap) {
    let mut csv_reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .comment(Some(b'#'))
        .flexible(true)
        .from_reader(reader);
    let mut translation_column = None;
    for record in csv_reader.records().flatten() {
        let word = record.get(0).unwrap_or("").trim();
        if word.eq_ignore_ascii_case("word") {
            translation_column = record
                .iter()
                .position(|s| s.trim().eq_ignore_ascii_case("translation"));
            continue;
        }
        if word.is_empty() {
            continue;
        }
        let (raw_phonetic, raw_meanings) = if record.len() >= 3 {
            (
                record.get(1).unwrap_or("").trim(),
                record
                    .get(translation_column.unwrap_or(2))
                    .unwrap_or("")
                    .trim(),
            )
        } else {
            ("", record.get(1).unwrap_or("").trim())
        };
        if raw_meanings.is_empty() {
            continue;
        }
        let entry = RawEntry {
            phonetic: raw_phonetic.to_string(),
            meanings: raw_meanings.replace("\\n", "\n").replace("\\r", ""),
        };
        let key = word.to_ascii_lowercase();
        if overwrite {
            map.insert(key, entry);
        } else {
            map.entry(key).or_insert(entry);
        }
    }
}

fn build_dictionary_from_dir(dir: &Path) -> DictMap {
    let mut map = DictMap::new();

    // 1. Base dictionary: prefer external `ecdict.csv.gz` or `ecdict.csv` in `dir`,
    //    falling back to the compiled-in ECDICT archive.
    let gz_path = dir.join("ecdict.csv.gz");
    let csv_path = dir.join("ecdict.csv");
    if gz_path.is_file()
        && let Ok(file) = File::open(&gz_path)
    {
        parse_csv_into(GzDecoder::new(BufReader::new(file)), b',', false, &mut map);
    } else if csv_path.is_file()
        && let Ok(file) = File::open(&csv_path)
    {
        parse_csv_into(BufReader::new(file), b',', false, &mut map);
    }
    if map.is_empty() {
        let bytes: &[u8] = include_bytes!("../../assets/ecdict.csv.gz");
        parse_csv_into(GzDecoder::new(bytes), b',', false, &mut map);
    }

    // 2. Overlay custom user vocabulary files (`word,phonetic,meanings` or `word,meanings`).
    for (file_name, delim) in [
        ("dictionary.csv", b','),
        ("custom_dict.csv", b','),
        ("custom_dict.tsv", b'\t'),
    ] {
        let path = dir.join(file_name);
        if path.is_file()
            && let Ok(file) = File::open(&path)
        {
            parse_csv_into(BufReader::new(file), delim, true, &mut map);
        }
    }

    map
}

fn entries() -> Arc<DictMap> {
    if let Ok(guard) = slot().read()
        && let Some(existing) = guard.as_ref()
    {
        return Arc::clone(existing);
    }
    let built = Arc::new(build_dictionary_from_dir(&crate::config::dictionary_dir()));
    if let Ok(mut guard) = slot().write() {
        return guard.get_or_insert_with(|| Arc::clone(&built)).clone();
    }
    built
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

pub fn is_english_word_query(raw: &str) -> bool {
    let text = clean_lookup_word(raw);
    if text.is_empty() || text.chars().count() > 45 || text.contains('\n') {
        return false;
    }
    if text.split_whitespace().count() > 3 {
        return false;
    }
    text.chars().any(|c| c.is_ascii_alphabetic())
        && text
            .chars()
            .all(|c| c.is_ascii_alphabetic() || matches!(c, '-' | '\'' | '’' | ' '))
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

pub fn allows_english_lookup(req: &Request) -> bool {
    if crate::languages::canonical(&req.target_lang) != crate::languages::ZH_HANS
        || !(req.source_lang.is_empty() || req.source_lang == "auto" || req.source_lang == "en")
    {
        return false;
    }
    is_english_word_query(&req.text)
}

pub fn warm_up() {
    std::thread::spawn(|| {
        let _ = entries();
    });
}

/// Reload the base + custom dictionary asynchronously after changing `dictionary_dir`.
pub fn reload() {
    let dir = crate::config::dictionary_dir();
    std::thread::spawn(move || {
        let rebuilt = Arc::new(build_dictionary_from_dir(&dir));
        if let Ok(mut guard) = slot().write() {
            *guard = Some(rebuilt);
        }
    });
}

fn irregular_lemma(word: &str) -> Option<(&'static str, &'static str)> {
    Some(match word {
        "ran" => ("run", "过去式"),
        "went" => ("go", "过去式"),
        "gone" => ("go", "过去分词"),
        "did" => ("do", "过去式"),
        "done" => ("do", "过去分词"),
        "had" => ("have", "过去式/分词"),
        "has" => ("have", "第三人称单数"),
        "was" | "were" => ("be", "过去式"),
        "been" => ("be", "过去分词"),
        "wrote" => ("write", "过去式"),
        "written" => ("write", "过去分词"),
        "took" => ("take", "过去式"),
        "taken" => ("take", "过去分词"),
        "saw" => ("see", "过去式"),
        "seen" => ("see", "过去分词"),
        "came" => ("come", "过去式"),
        "made" => ("make", "过去式/分词"),
        "said" => ("say", "过去式/分词"),
        "paid" => ("pay", "过去式/分词"),
        "laid" => ("lay", "过去式/分词"),
        "bought" => ("buy", "过去式/分词"),
        "brought" => ("bring", "过去式/分词"),
        "thought" => ("think", "过去式/分词"),
        "fought" => ("fight", "过去式/分词"),
        "caught" => ("catch", "过去式/分词"),
        "taught" => ("teach", "过去式/分词"),
        "sought" => ("seek", "过去式/分词"),
        "built" => ("build", "过去式/分词"),
        "sent" => ("send", "过去式/分词"),
        "spent" => ("spend", "过去式/分词"),
        "lent" => ("lend", "过去式/分词"),
        "meant" => ("mean", "过去式/分词"),
        "kept" => ("keep", "过去式/分词"),
        "slept" => ("sleep", "过去式/分词"),
        "left" => ("leave", "过去式/分词"),
        "felt" => ("feel", "过去式/分词"),
        "found" => ("find", "过去式/分词"),
        "held" => ("hold", "过去式/分词"),
        "told" => ("tell", "过去式/分词"),
        "sold" => ("sell", "过去式/分词"),
        "stood" => ("stand", "过去式/分词"),
        "understood" => ("understand", "过去式/分词"),
        "lost" => ("lose", "过去式/分词"),
        "won" => ("win", "过去式/分词"),
        "began" => ("begin", "过去式"),
        "begun" => ("begin", "过去分词"),
        "sang" => ("sing", "过去式"),
        "sung" => ("sing", "过去分词"),
        "drank" => ("drink", "过去式"),
        "drunk" => ("drink", "过去分词"),
        "spoke" => ("speak", "过去式"),
        "spoken" => ("speak", "过去分词"),
        "broke" => ("break", "过去式"),
        "broken" => ("break", "过去分词"),
        "chose" => ("choose", "过去式"),
        "chosen" => ("choose", "过去分词"),
        "froze" => ("freeze", "过去式"),
        "frozen" => ("freeze", "过去分词"),
        "drove" => ("drive", "过去式"),
        "driven" => ("drive", "过去分词"),
        "gave" => ("give", "过去式"),
        "given" => ("give", "过去分词"),
        "knew" => ("know", "过去式"),
        "known" => ("know", "过去分词"),
        "grew" => ("grow", "过去式"),
        "grown" => ("grow", "过去分词"),
        "threw" => ("throw", "过去式"),
        "thrown" => ("throw", "过去分词"),
        "flew" => ("fly", "过去式"),
        "flown" => ("fly", "过去分词"),
        "drew" => ("draw", "过去式"),
        "drawn" => ("draw", "过去分词"),
        "children" => ("child", "复数"),
        "men" => ("man", "复数"),
        "women" => ("woman", "复数"),
        "mice" => ("mouse", "复数"),
        "teeth" => ("tooth", "复数"),
        "feet" => ("foot", "复数"),
        "geese" => ("goose", "复数"),
        "leaves" => ("leaf", "复数"),
        "wolves" => ("wolf", "复数"),
        "halves" => ("half", "复数"),
        "knives" => ("knife", "复数"),
        "wives" => ("wife", "复数"),
        "lives" => ("life", "复数/三单"),
        "better" => ("good", "比较级"),
        "best" => ("good", "最高级"),
        "worse" => ("bad", "比较级"),
        "worst" => ("bad", "最高级"),
        _ => return None,
    })
}

/// Generate candidate base lemmas and morphological relation labels for an English word.
fn lemma_candidates(word: &str) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    if let Some((lemma, rel)) = irregular_lemma(word) {
        out.push((lemma.to_owned(), rel));
    }
    let len = word.len();
    if len <= 3 {
        return out;
    }

    if let Some(stem) = word.strip_suffix("ies")
        && stem.len() >= 2
    {
        out.push((format!("{stem}y"), "复数/三单"));
    }
    if let Some(stem) = word.strip_suffix("ied")
        && stem.len() >= 2
    {
        out.push((format!("{stem}y"), "过去式/分词"));
    }
    if let Some(stem) = word.strip_suffix("iest")
        && stem.len() >= 2
    {
        out.push((format!("{stem}y"), "最高级"));
    }
    if let Some(stem) = word.strip_suffix("ier")
        && stem.len() >= 2
    {
        out.push((format!("{stem}y"), "比较级"));
    }
    if let Some(stem) = word.strip_suffix("ing")
        && stem.len() >= 2
    {
        out.push((stem.to_owned(), "现在分词"));
        out.push((format!("{stem}e"), "现在分词"));
        if stem.len() >= 3 {
            let b = stem.as_bytes();
            if b[b.len() - 1] == b[b.len() - 2] {
                out.push((stem[..stem.len() - 1].to_owned(), "现在分词"));
            }
        }
    }
    if let Some(stem) = word.strip_suffix("ed")
        && stem.len() >= 2
    {
        out.push((format!("{stem}e"), "过去式/分词"));
        out.push((stem.to_owned(), "过去式/分词"));
        if stem.len() >= 3 {
            let b = stem.as_bytes();
            if b[b.len() - 1] == b[b.len() - 2] {
                out.push((stem[..stem.len() - 1].to_owned(), "过去式/分词"));
            }
        }
    }
    if let Some(stem) = word.strip_suffix("es")
        && stem.len() >= 2
    {
        out.push((stem.to_owned(), "复数/三单"));
        out.push((format!("{stem}e"), "复数/三单"));
        if let Some(is_stem) = word.strip_suffix("ses")
            && is_stem.len() >= 3
        {
            out.push((format!("{is_stem}sis"), "复数"));
        }
    }
    if let Some(stem) = word.strip_suffix('s')
        && !word.ends_with("ss")
        && !word.ends_with("us")
        && !word.ends_with("is")
        && stem.len() >= 2
    {
        out.push((stem.to_owned(), "复数/三单"));
    }
    if let Some(stem) = word.strip_suffix("est")
        && stem.len() >= 3
    {
        out.push((stem.to_owned(), "最高级"));
        out.push((format!("{stem}e"), "最高级"));
        let b = stem.as_bytes();
        if b[b.len() - 1] == b[b.len() - 2] {
            out.push((stem[..stem.len() - 1].to_owned(), "最高级"));
        }
    }
    if let Some(stem) = word.strip_suffix("er")
        && stem.len() >= 3
    {
        out.push((stem.to_owned(), "比较级"));
        out.push((format!("{stem}e"), "比较级"));
        let b = stem.as_bytes();
        if b[b.len() - 1] == b[b.len() - 2] {
            out.push((stem[..stem.len() - 1].to_owned(), "比较级"));
        }
    }
    out
}

/// Extract base word when an ECDICT stub only says e.g. `"run的过去式"`.
fn extract_stub_lemma(meanings: &str) -> Option<String> {
    for line in meanings.lines() {
        let trimmed = line.trim();
        for marker in [
            "的过去式",
            "的过去分词",
            "的现在分词",
            "的复数",
            "的第三人称单数",
        ] {
            if let Some((prefix, _)) = trimmed.split_once(marker) {
                let word = prefix
                    .rsplit([' ', '(', '（'])
                    .next()
                    .unwrap_or(prefix)
                    .trim();
                if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphabetic()) {
                    return Some(word.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

/// Fast O(1) hash probes against ECDICT to surface sibling verb/noun/adjective
/// derivatives (e.g. `configure` <-> `configuration` / `configurable`).
fn discover_offline_derivatives(lemma: &str, map: &DictMap) -> Vec<(String, String)> {
    if lemma.len() < 3 || lemma.contains(' ') {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    let push_uniq = |list: &mut Vec<String>, w: String| {
        if w != lemma && w.len() >= 3 && !list.contains(&w) {
            list.push(w);
        }
    };

    // Forward derivations (verb/adj -> noun/adj/adv)
    push_uniq(&mut candidates, format!("{lemma}tion"));
    push_uniq(&mut candidates, format!("{lemma}ation"));
    push_uniq(&mut candidates, format!("{lemma}ment"));
    push_uniq(&mut candidates, format!("{lemma}ance"));
    push_uniq(&mut candidates, format!("{lemma}ence"));
    push_uniq(&mut candidates, format!("{lemma}ness"));
    push_uniq(&mut candidates, format!("{lemma}ity"));
    push_uniq(&mut candidates, format!("{lemma}able"));
    push_uniq(&mut candidates, format!("{lemma}ive"));
    push_uniq(&mut candidates, format!("{lemma}er"));
    push_uniq(&mut candidates, format!("{lemma}or"));
    if let Some(no_e) = lemma.strip_suffix('e') {
        push_uniq(&mut candidates, format!("{no_e}ation"));
        push_uniq(&mut candidates, format!("{no_e}tion"));
        push_uniq(&mut candidates, format!("{no_e}ing"));
        push_uniq(&mut candidates, format!("{no_e}able"));
        push_uniq(&mut candidates, format!("{no_e}ive"));
        push_uniq(&mut candidates, format!("{no_e}or"));
        push_uniq(&mut candidates, format!("{no_e}er"));
    }

    // Reverse derivations (noun/adj -> base verb/noun)
    for suf in [
        "ation", "ition", "tion", "sion", "ment", "ance", "ence", "ness", "able", "ible", "ive",
    ] {
        if let Some(stem) = lemma.strip_suffix(suf)
            && stem.len() >= 3
        {
            push_uniq(&mut candidates, stem.to_owned());
            push_uniq(&mut candidates, format!("{stem}e"));
            push_uniq(&mut candidates, format!("{stem}ate"));
        }
    }

    let mut out = Vec::new();
    for cand in candidates {
        let Some(raw) = map.get(&cand) else {
            continue;
        };
        let items = parse_pos_items(&raw.meanings);
        if let Some(first_pos) = items.iter().find(|i| !i.pos.is_empty()) {
            let brief = first_pos
                .meaning
                .split([',', '，', ';', '；'])
                .take(2)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("，");
            if !brief.is_empty() {
                out.push((first_pos.pos.clone(), format!("{cand} {brief}")));
            }
        }
        if out.len() >= 4 {
            break;
        }
    }
    out
}

/// Discover standard inflected forms present in ECDICT for a base lemma.
fn discover_offline_word_forms(lemma: &str, map: &DictMap) -> Vec<(String, String)> {
    if lemma.len() < 2 || lemma.contains(' ') {
        return Vec::new();
    }
    let mut forms = Vec::new();
    let plural_cands = if let Some(stem) = lemma.strip_suffix('y') {
        vec![format!("{stem}ies"), format!("{lemma}s")]
    } else {
        vec![format!("{lemma}s"), format!("{lemma}es")]
    };
    for p in plural_cands {
        if map.contains_key(&p) {
            forms.push(("复数/三单".to_owned(), p));
            break;
        }
    }
    let past_cands = if lemma.ends_with('e') {
        vec![format!("{lemma}d")]
    } else if let Some(stem) = lemma.strip_suffix('y') {
        vec![format!("{stem}ied"), format!("{lemma}ed")]
    } else {
        vec![format!("{lemma}ed")]
    };
    for ed in past_cands {
        if map.contains_key(&ed) {
            forms.push(("过去式/分词".to_owned(), ed));
            break;
        }
    }
    let ing_cands = if let Some(no_e) = lemma.strip_suffix('e') {
        vec![format!("{no_e}ing"), format!("{lemma}ing")]
    } else {
        vec![format!("{lemma}ing")]
    };
    for ing in ing_cands {
        if map.contains_key(&ing) {
            forms.push(("现在分词".to_owned(), ing));
            break;
        }
    }
    forms
}

pub fn lookup(word: &str) -> Result<DictionaryEntry, TranslateError> {
    let cleaned = clean_lookup_word(word).replace('’', "'");
    if cleaned.is_empty() {
        return Err(TranslateError::Skip);
    }
    let key = cleaned.to_ascii_lowercase();
    let map = entries();

    if let Some(exact) = map.get(&key) {
        let mut meanings = exact.meanings.clone();
        let mut phonetic = exact.phonetic.clone();
        let mut base_lemma = None;
        let mut pos_items = parse_pos_items(&meanings);
        let has_real_pos = pos_items.iter().any(|i| !i.pos.is_empty());

        // If exact hit is only an inflection stub (e.g. `ran -> run的过去式`), enrich from lemma.
        if !has_real_pos
            && let Some(lemma) = extract_stub_lemma(&meanings)
            && let Some(base) = map.get(&lemma)
        {
            base_lemma = Some(lemma.clone());
            if phonetic.is_empty() {
                phonetic = base.phonetic.clone();
            }
            meanings = format!("{meanings}\n{}", base.meanings);
            pos_items = parse_pos_items(&meanings);
        }

        let target_for_rel = base_lemma.as_deref().unwrap_or(&key);
        let word_forms = discover_offline_word_forms(target_for_rel, &map);
        let derivatives = discover_offline_derivatives(target_for_rel, &map);
        return Ok(DictionaryEntry {
            headword: cleaned,
            base_lemma,
            meanings,
            pos_items,
            phonetic,
            uk_phonetic: String::new(),
            us_phonetic: String::new(),
            word_forms,
            derivatives,
        });
    }

    // Fallback to morphological lemmatization (`configured` -> `configure`, `runs` -> `run`).
    for (lemma, relation) in lemma_candidates(&key) {
        if let Some(base) = map.get(&lemma) {
            let pos_items = parse_pos_items(&base.meanings);
            let mut word_forms = vec![(relation.to_owned(), cleaned.clone())];
            for (lbl, wf) in discover_offline_word_forms(&lemma, &map) {
                if !word_forms.iter().any(|(_, existing)| existing == &wf) {
                    word_forms.push((lbl, wf));
                }
            }
            let derivatives = discover_offline_derivatives(&lemma, &map);
            return Ok(DictionaryEntry {
                headword: cleaned,
                base_lemma: Some(lemma),
                meanings: base.meanings.clone(),
                pos_items,
                phonetic: base.phonetic.clone(),
                uk_phonetic: String::new(),
                us_phonetic: String::new(),
                word_forms,
                derivatives,
            });
        }
    }

    Err(TranslateError::Skip)
}

/// Offline CJK -> English POS reverse lookup: given a short Chinese term (e.g. `"配置"`, `"记录"`),
/// scans ECDICT for high-signal English words whose gloss matches the exact Chinese term,
/// grouping results by POS (`v.`, `n.`, `adj.`, `adv.`).
pub fn lookup_cjk_pos(cjk_word: &str) -> Option<DictionaryEntry> {
    let term = clean_lookup_word(cjk_word);
    if !is_short_cjk_word_query(term) {
        return None;
    }
    let map = entries();
    let mut by_pos: HashMap<String, Vec<String>> = HashMap::new();

    for (eng_word, raw) in map.iter() {
        if eng_word.len() < 2 || eng_word.len() > 18 || eng_word.contains([' ', '-', '\'']) {
            continue;
        }
        if !raw.meanings.contains(term) {
            continue;
        }
        for line in raw.meanings.lines() {
            let Some((pos, rest)) = super::split_pos_line(line) else {
                continue;
            };
            let canonical_pos = match pos.as_str() {
                "vt." | "vi." | "vt./vi." | "vt.&vi." => "v.".to_owned(),
                other => other.to_owned(),
            };
            let exact_gloss_match = rest
                .split([',', '，', ';', '；', '(', '（', ')', '）', ']'])
                .map(str::trim)
                .any(|seg| seg == term);
            if exact_gloss_match {
                by_pos
                    .entry(canonical_pos)
                    .or_default()
                    .push(eng_word.clone());
            }
        }
    }

    if by_pos.is_empty() {
        return None;
    }

    let order = ["v.", "n.", "adj.", "adv.", "prep.", "conj.", "pron."];
    let mut pos_items = Vec::new();
    let mut lines = Vec::new();
    for &pos_key in &order {
        if let Some(mut words) = by_pos.remove(pos_key) {
            words.sort_by_key(|w| (w.len(), w.clone()));
            words.dedup();
            words.truncate(5);
            let joined = words.join(" / ");
            lines.push(format!("{pos_key} {joined}"));
            pos_items.push(PosItem::simple(pos_key, joined));
        }
    }
    if pos_items.is_empty() {
        return None;
    }
    Some(DictionaryEntry {
        headword: term.to_owned(),
        meanings: lines.join("\n"),
        pos_items,
        ..Default::default()
    })
}

pub fn translate(req: &Request) -> Result<super::ProviderResult, TranslateError> {
    if allows_english_lookup(req) {
        let entry = lookup(&req.text)?;
        return Ok(super::ProviderResult {
            text: entry.display_text(),
            detected_lang: "en".into(),
            dictionary: Some(entry),
        });
    }
    if is_short_cjk_word_query(&req.text)
        && req.target_lang == "en"
        && (matches!(req.source_lang.as_str(), "" | "auto")
            || crate::languages::canonical(&req.source_lang) == crate::languages::ZH_HANS)
    {
        let entry = lookup_cjk_pos(&req.text).ok_or(TranslateError::Skip)?;
        return Ok(super::ProviderResult {
            text: entry.display_text(),
            detected_lang: "zh-HANS".into(),
            dictionary: Some(entry),
        });
    }
    Err(TranslateError::Skip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_ecdict_uses_translation_column_and_respects_target_language() {
        let csv = "word,phonetic,definition,translation,pos\nhello,,a greeting,你好,int.\n";
        let mut map = DictMap::new();
        parse_csv_into(csv.as_bytes(), b',', false, &mut map);
        assert_eq!(map["hello"].meanings, "你好");
        let req = Request {
            text: "hello".into(),
            source_lang: "en".into(),
            target_lang: "fr".into(),
            translation_only: true,
        };
        assert!(matches!(translate(&req), Err(TranslateError::Skip)));
    }

    #[test]
    fn minimal_mode_returns_offline_hits() {
        for (text, target) in [("hello", "zh-HANS"), ("配置", "en")] {
            let req = Request {
                text: text.into(),
                source_lang: "auto".into(),
                target_lang: target.into(),
                translation_only: true,
            };
            let result = translate(&req).unwrap();
            assert!(result.dictionary.is_some() && !result.text.is_empty());
        }
    }

    #[test]
    fn custom_dict_overlays_embedded_entries() {
        let tmp_dir = std::env::temp_dir().join(format!("glosyn-dict-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        std::fs::write(
            tmp_dir.join("custom_dict.csv"),
            "# comment\nglosyn_custom_term,ɡlɒs,n. 自定义词库测试释义\nhello,həˈləʊ,int. 自定义覆盖问候\n",
        )
        .unwrap();

        let map = build_dictionary_from_dir(&tmp_dir);
        assert_eq!(
            map.get("glosyn_custom_term").map(|e| e.meanings.as_str()),
            Some("n. 自定义词库测试释义")
        );
        assert_eq!(
            map.get("hello").map(|e| e.meanings.as_str()),
            Some("int. 自定义覆盖问候")
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn lemmatizes_inflected_english_words_and_discovers_derivatives() {
        let configured = lookup("configured,").expect("lemmatize configured");
        assert_eq!(configured.base_lemma.as_deref(), Some("configure"));
        assert!(!configured.pos_items.is_empty());
        assert!(
            configured
                .derivatives
                .iter()
                .any(|(pos, text)| pos == "n." && text.contains("configuration"))
        );

        let runs = lookup("runs.").expect("lemmatize runs");
        assert_eq!(runs.base_lemma.as_deref(), Some("run"));

        let ran = lookup("ran").expect("enrich stub ran");
        assert!(
            ran.pos_items
                .iter()
                .any(|p| p.pos.starts_with('v') || p.pos == "n.")
        );
    }

    #[test]
    fn reverse_looks_up_cjk_verb_and_noun_entries() {
        let entry = lookup_cjk_pos("记录").expect("cjk lookup 记录");
        assert!(entry.pos_items.iter().any(|i| i.pos == "n."));
        assert!(entry.pos_items.iter().any(|i| i.pos == "v."));
    }
}
