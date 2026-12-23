//! Local offline English-Chinese dictionary backed by embedded ECDICT, with
//! external dictionary overrides, English inflection lemmatization, verb/noun
//! derivational family discovery, and CJK-to-English lexical reverse lookup.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use flate2::read::MultiGzDecoder as GzDecoder;

use super::{DictionaryEntry, PosItem, Request, TranslateError, parse_pos_items};

#[derive(Clone)]
struct RawEntry {
    phonetic: String,
    meanings: String,
}

type DictMap = HashMap<String, RawEntry>;

struct Dictionary {
    words: DictMap,
    reverse: OnceLock<GlossIndex>,
}

type GlossIndex = HashMap<String, Vec<(usize, Arc<str>)>>;
#[derive(Default)]
struct DictionaryCache {
    current: RwLock<Option<Arc<Dictionary>>>,
    loading: Mutex<()>,
    warning: Mutex<Option<String>>,
    reload_requested: AtomicU64,
}

impl DictionaryCache {
    fn load(&self, dir: &Path) -> Result<Arc<Dictionary>, String> {
        if let Some(current) = &*self.current.read().expect("dictionary snapshot") {
            return Ok(current.clone());
        }
        let _loading = self.loading.lock().expect("dictionary load");
        if let Some(current) = &*self.current.read().expect("dictionary snapshot") {
            return Ok(current.clone());
        }
        let words = match build_dictionary_from_dir(dir) {
            Ok(words) => words,
            Err(error) => {
                *self.warning.lock().expect("dictionary warning") =
                    Some(format!("外部词典加载失败，已使用内嵌词典：{error}"));
                embedded_dictionary()?
            }
        };
        let current = Arc::new(Dictionary {
            words,
            reverse: OnceLock::new(),
        });
        *self.current.write().expect("dictionary snapshot") = Some(current.clone());
        Ok(current)
    }

    fn reload(&self, dir: &Path, request: u64) -> Result<(), String> {
        let _loading = self.loading.lock().expect("dictionary load");
        if request != self.reload_requested.load(Ordering::Acquire) {
            return Ok(());
        }
        // Readers retain the last good snapshot while the entire candidate is validated.
        let result = build_dictionary_from_dir(dir);
        if request != self.reload_requested.load(Ordering::Acquire) {
            return Ok(());
        }
        let words = match result {
            Ok(words) => words,
            Err(error) => {
                *self.warning.lock().expect("dictionary warning") =
                    Some(format!("词典重新加载失败，继续使用原词典：{error}"));
                return Err(error);
            }
        };
        *self.current.write().expect("dictionary snapshot") = Some(Arc::new(Dictionary {
            words,
            reverse: OnceLock::new(),
        }));
        *self.warning.lock().expect("dictionary warning") = None;
        Ok(())
    }

    fn request_reload(&self) -> u64 {
        self.reload_requested.fetch_add(1, Ordering::AcqRel) + 1
    }
}

fn slot() -> &'static DictionaryCache {
    static ENTRIES: OnceLock<DictionaryCache> = OnceLock::new();
    ENTRIES.get_or_init(Default::default)
}

fn valid_ascii_word(word: &str, min: usize, max: usize) -> bool {
    let len = word.len();
    (min..=max).contains(&len) && word.bytes().all(|byte| byte.is_ascii_alphabetic())
}

fn bounded_damerau(left: &[u8], right: &[u8]) -> Option<u8> {
    if left.len().abs_diff(right.len()) > 2 {
        return None;
    }
    let mut previous_previous = vec![0u8; right.len() + 1];
    let mut previous: Vec<u8> = (0..=right.len()).map(|value| value as u8).collect();
    for left_index in 1..=left.len() {
        let mut current = vec![0u8; right.len() + 1];
        current[0] = left_index as u8;
        for right_index in 1..=right.len() {
            current[right_index] = (previous[right_index].saturating_add(1))
                .min(current[right_index - 1].saturating_add(1))
                .min(
                    previous[right_index - 1]
                        .saturating_add(u8::from(left[left_index - 1] != right[right_index - 1])),
                );
            if left_index > 1
                && right_index > 1
                && left[left_index - 1] == right[right_index - 2]
                && left[left_index - 2] == right[right_index - 1]
            {
                current[right_index] =
                    current[right_index].min(previous_previous[right_index - 2].saturating_add(1));
            }
        }
        previous_previous = previous;
        previous = current;
    }
    (previous[right.len()] <= 2).then_some(previous[right.len()])
}

#[allow(dead_code)]
pub fn suggest_corrections(word: &str, limit: usize) -> Vec<String> {
    if limit == 0 || !valid_ascii_word(word, 3, 32) {
        return Vec::new();
    }
    let snapshot = slot().current.read().expect("dictionary snapshot");
    let Some(dictionary) = snapshot.as_ref() else {
        return Vec::new();
    };
    suggest_corrections_in(&dictionary.words, word, limit)
}

fn suggest_corrections_in(words: &DictMap, word: &str, limit: usize) -> Vec<String> {
    if limit == 0 || !valid_ascii_word(word, 3, 32) {
        return Vec::new();
    }
    let query = word.to_ascii_lowercase();
    let mut suggestions: Vec<(u8, String)> = words
        .keys()
        .filter(|candidate| {
            candidate.len().abs_diff(query.len()) <= 2
                && candidate.len() >= 3
                && candidate.len() <= 32
                && candidate.bytes().all(|byte| byte.is_ascii_alphabetic())
        })
        .filter_map(|candidate| {
            bounded_damerau(query.as_bytes(), candidate.as_bytes())
                .map(|distance| (distance, candidate.clone()))
        })
        .collect();
    suggestions.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.len().cmp(&right.1.len()))
            .then_with(|| left.1.cmp(&right.1))
    });
    suggestions
        .into_iter()
        .take(limit)
        .map(|(_, word)| word)
        .collect()
}

#[allow(dead_code)]
pub fn prefix_completions(prefix: &str, limit: usize) -> Vec<(String, String)> {
    if limit == 0 || !valid_ascii_word(prefix, 3, 24) {
        return Vec::new();
    }
    let snapshot = slot().current.read().expect("dictionary snapshot");
    let Some(dictionary) = snapshot.as_ref() else {
        return Vec::new();
    };
    prefix_completions_in(&dictionary.words, prefix, limit)
}

fn prefix_completions_in(words: &DictMap, prefix: &str, limit: usize) -> Vec<(String, String)> {
    if limit == 0 || !valid_ascii_word(prefix, 3, 24) {
        return Vec::new();
    }
    let prefix = prefix.to_ascii_lowercase();
    let mut matches: Vec<_> = words
        .iter()
        .filter(|(word, _)| {
            word.len() <= 32
                && word.bytes().all(|byte| byte.is_ascii_alphabetic())
                && word.starts_with(&prefix)
        })
        .map(|(word, entry)| {
            let meaning = entry
                .meanings
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or_default()
                .chars()
                .take(96)
                .collect();
            (word.clone(), meaning)
        })
        .collect();
    matches.sort_by(|left, right| {
        left.0
            .len()
            .cmp(&right.0.len())
            .then_with(|| left.0.cmp(&right.0))
    });
    matches.into_iter().take(limit).collect()
}

fn parse_csv_into<R: Read>(
    reader: R,
    delimiter: u8,
    overwrite: bool,
    map: &mut DictMap,
) -> Result<(), String> {
    let mut csv_reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .comment(Some(b'#'))
        .flexible(true)
        .from_reader(reader);
    let mut translation_column = None;
    let mut first_record = true;
    for record in csv_reader.records() {
        let record = record.map_err(|error| format!("词典 CSV 读取失败：{error}"))?;
        let word = record.get(0).unwrap_or("").trim();
        let line = record.position().map_or(0, |position| position.line());
        let Some(second) = record.get(1) else {
            return Err(format!("词典第 {line} 行缺少释义字段。"));
        };
        if word.is_empty() {
            return Err(format!("词典第 {line} 行缺少单词。"));
        }
        if std::mem::take(&mut first_record)
            && word.eq_ignore_ascii_case("word")
            && [
                "phonetic",
                "definition",
                "translation",
                "meaning",
                "meanings",
            ]
            .iter()
            .any(|name| second.trim().eq_ignore_ascii_case(name))
        {
            translation_column = record
                .iter()
                .position(|s| s.trim().eq_ignore_ascii_case("translation"));
            continue;
        }
        if translation_column.is_some_and(|column| record.len() <= column) {
            return Err(format!("词典第 {line} 行缺少 translation 字段。"));
        }
        let (raw_phonetic, raw_meanings) = if record.len() >= 3 {
            (
                second.trim(),
                record
                    .get(translation_column.unwrap_or(2))
                    .ok_or_else(|| format!("词典第 {line} 行缺少 translation 字段。"))?
                    .trim(),
            )
        } else {
            ("", second.trim())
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
    Ok(())
}

fn embedded_dictionary() -> Result<DictMap, String> {
    let mut map = DictMap::new();
    parse_csv_into(
        GzDecoder::new(&include_bytes!("../../assets/ecdict.csv.gz")[..]),
        b',',
        false,
        &mut map,
    )
    .map_err(|error| format!("内嵌词典加载失败：{error}"))?;
    Ok(map)
}

fn load_dictionary_file(
    path: &Path,
    delimiter: u8,
    overwrite: bool,
    map: &mut DictMap,
) -> Result<bool, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("{}：{error}", path.display())),
    };
    let reader: Box<dyn Read> = if path.extension().is_some_and(|ext| ext == "gz") {
        Box::new(GzDecoder::new(BufReader::new(file)))
    } else {
        Box::new(BufReader::new(file))
    };
    parse_csv_into(reader, delimiter, overwrite, map)
        .map_err(|error| format!("{}：{error}", path.display()))?;
    Ok(true)
}

fn build_dictionary_from_dir(dir: &Path) -> Result<DictMap, String> {
    let mut map = DictMap::new();
    let mut external_base = false;
    for name in ["ecdict.csv.gz", "ecdict.csv"] {
        if load_dictionary_file(&dir.join(name), b',', false, &mut map)? {
            external_base = true;
            if map.is_empty() {
                return Err(format!("{}：没有有效词条。", dir.join(name).display()));
            }
            break;
        }
    }
    if !external_base {
        map = embedded_dictionary()?;
    }
    for (name, delimiter) in [
        ("dictionary.csv", b','),
        ("custom_dict.csv", b','),
        ("custom_dict.tsv", b'\t'),
    ] {
        load_dictionary_file(&dir.join(name), delimiter, true, &mut map)?;
    }
    Ok(map)
}

fn entries() -> Result<Arc<Dictionary>, TranslateError> {
    slot()
        .load(&crate::config::dictionary_dir())
        .map_err(TranslateError::Message)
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

pub fn warm_up(wake: impl FnOnce() + Send + 'static) {
    let dir = crate::config::dictionary_dir();
    std::thread::spawn(move || {
        if let Err(error) = slot().load(&dir) {
            *slot().warning.lock().expect("dictionary warning") = Some(error);
        }
        wake();
    });
}

pub async fn in_background<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    static QUERIES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    // Hold the permit in the blocking job so aborting its async caller cannot free it early.
    let permit = QUERIES
        .acquire()
        .await
        .expect("dictionary semaphore stays open");
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job()
    })
    .await
    .map_err(|e| format!("离线查词失败：{e}"))
}

/// Validate in the background; failed reloads retain the last good snapshot.
pub fn reload(wake: impl FnOnce() + Send + 'static) {
    let dir = crate::config::dictionary_dir();
    let request = slot().request_reload();
    std::thread::spawn(move || {
        // The cache retains a visible warning on failure.
        let _ = slot().reload(&dir, request);
        wake();
    });
}

pub fn take_warning() -> Option<String> {
    slot().warning.lock().expect("dictionary warning").take()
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
    let Some(base) = map.get(lemma) else {
        return Vec::new();
    };
    let mut noun = false;
    let mut verb = false;
    for (pos, _) in base.meanings.lines().filter_map(super::split_pos_line) {
        noun |= pos == "n.";
        verb |= pos.starts_with('v');
    }
    let mut forms = Vec::new();
    let mut add = |label: &str, candidates: Vec<String>| {
        if let Some(word) = candidates.into_iter().find(|s| {
            map.get(s).is_some_and(|entry| {
                extract_stub_lemma(&entry.meanings).is_none_or(|base| base == lemma)
            })
        }) {
            forms.push((label.to_owned(), word));
        }
    };
    let vowel = |c: char| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u');
    let consonant_y = lemma.strip_suffix('y').filter(|s| !s.ends_with(vowel));
    if noun || verb {
        let plural = if let Some(stem) = consonant_y {
            format!("{stem}ies")
        } else if ["s", "x", "z", "ch", "sh"]
            .iter()
            .any(|end| lemma.ends_with(end))
        {
            format!("{lemma}es")
        } else {
            format!("{lemma}s")
        };
        add("复数/三单", vec![plural]);
    }
    if verb {
        let last = lemma.chars().last().unwrap();
        let mut past = if let Some(stem) = consonant_y {
            vec![format!("{stem}ied")]
        } else if lemma.ends_with('e') {
            vec![format!("{lemma}d")]
        } else {
            vec![format!("{lemma}ed")]
        };
        let mut present = if let Some(stem) = lemma.strip_suffix("ie") {
            vec![format!("{stem}ying")]
        } else if let Some(stem) = lemma.strip_suffix('e').filter(|s| !s.ends_with('e')) {
            vec![format!("{stem}ing"), format!("{lemma}ing")]
        } else {
            vec![format!("{lemma}ing")]
        };
        if last.is_ascii_lowercase()
            && !vowel(last)
            && !matches!(last, 'w' | 'x' | 'y')
            && lemma[..lemma.len() - 1].ends_with(vowel)
        {
            past.push(format!("{lemma}{last}ed"));
            present.push(format!("{lemma}{last}ing"));
        }
        add("过去式/分词", past);
        add("现在分词", present);
    }
    forms
}

pub fn lookup(word: &str) -> Result<DictionaryEntry, TranslateError> {
    let cleaned = clean_lookup_word(word).replace('’', "'");
    if cleaned.is_empty() {
        return Err(TranslateError::Skip);
    }
    let key = cleaned.to_ascii_lowercase();
    let dictionary = entries()?;
    let map = &dictionary.words;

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
        let word_forms = discover_offline_word_forms(target_for_rel, map);
        let derivatives = discover_offline_derivatives(target_for_rel, map);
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
            for (lbl, wf) in discover_offline_word_forms(&lemma, map) {
                if !word_forms.iter().any(|(_, existing)| existing == &wf) {
                    word_forms.push((lbl, wf));
                }
            }
            let derivatives = discover_offline_derivatives(&lemma, map);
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

const REVERSE_POS: [&str; 7] = ["v.", "n.", "adj.", "adv.", "prep.", "conj.", "pron."];

fn build_gloss_index(words: &DictMap) -> GlossIndex {
    let mut index = GlossIndex::new();
    for (eng_word, raw) in words {
        if eng_word.len() < 2 || eng_word.len() > 18 || eng_word.contains([' ', '-', '\'']) {
            continue;
        }
        let word: Arc<str> = Arc::from(eng_word.as_str());
        for line in raw.meanings.lines() {
            let Some((pos, rest)) = super::split_pos_line(line) else {
                continue;
            };
            let pos = match pos.as_str() {
                "vt." | "vi." | "vt./vi." | "vt.&vi." => "v.",
                other => other,
            };
            let Some(rank) = REVERSE_POS.iter().position(|&p| p == pos) else {
                continue;
            };
            for term in rest
                .split([',', '，', '、', ';', '；', '(', '（', ')', '）', ']'])
                .map(str::trim)
            {
                if is_short_cjk_word_query(term) && clean_lookup_word(term) == term {
                    index
                        .entry(term.to_owned())
                        .or_default()
                        .push((rank, word.clone()));
                }
            }
        }
    }
    for hits in index.values_mut() {
        hits.sort_unstable_by(|(a, x), (b, y)| (a, x.len(), x).cmp(&(b, y.len(), y)));
        hits.dedup();
    }
    index
}

pub fn lookup_cjk_pos(cjk_word: &str) -> Result<Option<DictionaryEntry>, TranslateError> {
    let term = clean_lookup_word(cjk_word);
    if !is_short_cjk_word_query(term) {
        return Ok(None);
    }
    let dictionary = entries()?;
    let Some(hits) = dictionary
        .reverse
        .get_or_init(|| build_gloss_index(&dictionary.words))
        .get(term)
    else {
        return Ok(None);
    };
    let mut pos_items = Vec::new();
    let mut lines = Vec::new();
    for group in hits.chunk_by(|a, b| a.0 == b.0) {
        let pos = REVERSE_POS[group[0].0];
        let joined = group
            .iter()
            .take(5)
            .map(|(_, word)| word.as_ref())
            .collect::<Vec<_>>()
            .join(" / ");
        lines.push(format!("{pos} {joined}"));
        pos_items.push(PosItem::simple(pos, joined));
    }
    Ok(Some(DictionaryEntry {
        headword: term.to_owned(),
        meanings: lines.join("\n"),
        pos_items,
        ..Default::default()
    }))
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
        let entry = lookup_cjk_pos(&req.text)?.ok_or(TranslateError::Skip)?;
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
    fn local_corrections_and_prefix_completion_are_bounded_and_sorted() {
        let mut words = DictMap::new();
        words.insert(
            "ephemeral".into(),
            RawEntry {
                phonetic: String::new(),
                meanings: "adj. 短暂的\nsecond meaning".into(),
            },
        );
        words.insert(
            "ephemeris".into(),
            RawEntry {
                phonetic: String::new(),
                meanings: "n. 星历表".into(),
            },
        );
        words.insert(
            "receive".into(),
            RawEntry {
                phonetic: String::new(),
                meanings: "v. 收到".into(),
            },
        );
        assert!(suggest_corrections_in(&words, "ephemerl", 5).contains(&"ephemeral".into()));
        assert!(suggest_corrections_in(&words, "recieve", 5).contains(&"receive".into()));
        assert_eq!(
            prefix_completions_in(&words, "ephem", 5),
            vec![
                ("ephemeral".into(), "adj. 短暂的".into()),
                ("ephemeris".into(), "n. 星历表".into()),
            ]
        );
        assert!(suggest_corrections_in(&words, "a", 5).is_empty());
        assert!(prefix_completions_in(&words, "ab-", 5).is_empty());
        assert_eq!(suggest_corrections_in(&words, "ephemerl", 1).len(), 1);
    }

    #[test]
    fn corrupted_gzip_is_not_a_successful_dictionary_load() {
        use std::io::Write;
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        for n in 0..1000 {
            writeln!(gzip, "word{n},n. 词条{n}").unwrap();
        }
        let bytes = gzip.finish().unwrap();
        let mut map = DictMap::new();
        let result = parse_csv_into(
            GzDecoder::new(&bytes[..bytes.len() - 1]),
            b',',
            false,
            &mut map,
        );
        assert!(result.is_err(), "a missing gzip footer must fail the load");
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(48))]

        #[test]
        fn failed_background_queries_report_errors_and_release_capacity(
            jobs in proptest::collection::vec((proptest::prelude::any::<u64>(), proptest::prelude::any::<bool>()), 1..16),
        ) {
            use proptest::prelude::*;
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                for (value, fail) in jobs.into_iter().chain([(42, false)]) {
                    let result = tokio::time::timeout(std::time::Duration::from_secs(5), in_background(move || {
                        assert!(!fail, "injected dictionary worker panic");
                        value
                    })).await;
                    prop_assert!(result.is_ok(), "a previous failed query must not retain a permit");
                    let result = result.unwrap();
                    if fail {
                        prop_assert!(result.unwrap_err().contains("离线查词失败"));
                    } else {
                        prop_assert_eq!(result.unwrap(), value);
                    }
                }
                Ok(())
            })?;
        }

        #[test]
        fn failed_reload_never_publishes_a_partial_dictionary(
            meanings in proptest::collection::vec("[\\p{L}\\p{N}]{1,20}", 1..30),
            cut_seed in proptest::prelude::any::<usize>(),
        ) {
            use proptest::prelude::*;
            use std::io::Write;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("ecdict.csv.gz");
            let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            for (index, meaning) in meanings.iter().enumerate() {
                writeln!(gzip, "word{index},n. {meaning}").unwrap();
            }
            let bytes = gzip.finish().unwrap();
            std::fs::write(&path, &bytes).unwrap();
            let cache = DictionaryCache::default();
            let original = cache.load(dir.path()).unwrap();
            prop_assert_eq!(original.words.len(), meanings.len());
            let cut = cut_seed % bytes.len();
            std::fs::write(&path, &bytes[..cut]).unwrap();
            let error = cache.reload(dir.path(), cache.request_reload()).unwrap_err();
            prop_assert!(error.contains("ecdict.csv.gz"));
            prop_assert!(Arc::ptr_eq(&original, &cache.load(dir.path()).unwrap()));
            let mut bad_crc = bytes.clone();
            let crc = bad_crc.len() - 8;
            bad_crc[crc] ^= 1;
            std::fs::write(&path, bad_crc).unwrap();
            prop_assert!(cache.reload(dir.path(), cache.request_reload()).is_err());
            prop_assert!(Arc::ptr_eq(&original, &cache.load(dir.path()).unwrap()));
            std::fs::write(&path, bytes).unwrap();
            std::fs::write(dir.path().join("dictionary.csv"), "word0,first\n").unwrap();
            std::fs::write(dir.path().join("custom_dict.csv"), "word0,second\n").unwrap();
            std::fs::write(dir.path().join("custom_dict.tsv"), "word0\tfinal\n").unwrap();
            cache.reload(dir.path(), cache.request_reload()).unwrap();
            let updated = cache.load(dir.path()).unwrap();
            prop_assert_eq!(updated.words.len(), meanings.len());
            prop_assert_eq!(&updated.words["word0"].meanings, "final");
            prop_assert_eq!(&original.words["word0"].meanings, &format!("n. {}", meanings[0]));
        }
    }

    #[test]
    fn invalid_overlay_is_reported_and_cold_start_uses_complete_embedded_dictionary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("custom_dict.csv");
        for invalid in [
            b"hello,valid\nbroken\n".as_slice(),
            b"hello,valid\ninvalid,\xff\n".as_slice(),
        ] {
            std::fs::write(&path, invalid).unwrap();
            let cache = DictionaryCache::default();
            let current = cache.load(dir.path()).unwrap();
            assert!(current.words.contains_key("world"));
            assert!(current.words.len() > 40_000);
            let warning = cache.warning.lock().unwrap().take().unwrap();
            assert!(warning.contains("custom_dict.csv"));
            assert!(warning.contains('2'));
        }
    }

    #[test]
    fn stale_reload_cannot_replace_the_newest_snapshot() {
        let old = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        std::fs::write(old.path().join("ecdict.csv"), "word,old\n").unwrap();
        std::fs::write(new.path().join("ecdict.csv"), "word,new\n").unwrap();
        let cache = DictionaryCache::default();
        let first = cache.request_reload();
        let second = cache.request_reload();
        cache.reload(new.path(), second).unwrap();
        cache.reload(old.path(), first).unwrap();
        assert_eq!(
            cache.load(new.path()).unwrap().words["word"].meanings,
            "new"
        );
    }

    #[test]
    fn word_forms_follow_the_lemma_even_when_an_unrelated_word_exists() {
        let mut map = DictMap::new();
        parse_csv_into("bus,n. 公共汽车\nbuss,n. 接吻\nbuses,bus的复数\nstop,v. 停止\nstopped,stop的过去式\nrun,v. 跑\nrunning,run的现在分词\n".as_bytes(), b',', false, &mut map).unwrap();
        for (lemma, form) in [("bus", "buses"), ("stop", "stopped"), ("run", "running")] {
            assert!(
                discover_offline_word_forms(lemma, &map)
                    .iter()
                    .any(|(_, word)| word == form)
            );
        }
    }

    #[test]
    fn original_ecdict_uses_translation_column_and_respects_target_language() {
        let csv = "word,phonetic,definition,translation,pos\nword,,a lexical unit,单词,n.\nworld,,the earth,世界,n.\n";
        let mut map = DictMap::new();
        parse_csv_into(csv.as_bytes(), b',', false, &mut map).unwrap();
        assert_eq!(map["word"].meanings, "单词");
        assert_eq!(map["world"].meanings, "世界");
        let mut custom = DictMap::new();
        parse_csv_into(
            "# comment\nword\t词语\n".as_bytes(),
            b'\t',
            true,
            &mut custom,
        )
        .unwrap();
        assert_eq!(custom["word"].meanings, "词语");
        parse_csv_into("word,wɜːd,meaning\n".as_bytes(), b',', true, &mut custom).unwrap();
        assert_eq!(custom["word"].meanings, "meaning");
        let req = Request {
            text: "hello".into(),
            source_lang: "en".into(),
            target_lang: "fr".into(),
            translation_only: true,
            polish: false,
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
                polish: false,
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

        let map = build_dictionary_from_dir(&tmp_dir).unwrap();
        assert!(map["word"].meanings.contains('词'));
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
        let mut words = DictMap::new();
        parse_csv_into("record,n. 记录、档案\n".as_bytes(), b',', false, &mut words).unwrap();
        let index = build_gloss_index(&words);
        assert_eq!(index["档案"][0].1.as_ref(), "record");
        assert!(!index.contains_key("案"));
        let entry = lookup_cjk_pos("记录").unwrap().expect("cjk lookup 记录");
        assert!(entry.pos_items.iter().any(|i| i.pos == "n."));
        assert!(entry.pos_items.iter().any(|i| i.pos == "v."));
    }
}
