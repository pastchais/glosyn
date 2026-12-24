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

const EMBEDDED_MAGIC: &[u8; 8] = b"GLOSDICT";
const EMBEDDED_VERSION: u32 = 1;
const EMBEDDED_HEADER_LEN: usize = 64;
const EMBEDDED_ENTRY_LEN: usize = 20;
const EMBEDDED_TERM_LEN: usize = 16;
const EMBEDDED_CANDIDATE_LEN: usize = 8;
const CANDIDATE_BUCKET_COUNT: usize = 34;
const OVERLAY_FILES: [(&str, u8); 3] = [
    ("dictionary.csv", b','),
    ("custom_dict.csv", b','),
    ("custom_dict.tsv", b'\t'),
];

#[derive(Clone)]
struct RawEntry {
    phonetic: String,
    meanings: String,
}

type DictMap = HashMap<String, RawEntry>;

#[derive(Clone, Copy)]
struct EntryView<'a> {
    phonetic: &'a str,
    meanings: &'a str,
}

trait WordSource {
    fn meanings(&self, key: &str) -> Option<&str>;
}

impl WordSource for DictMap {
    fn meanings(&self, key: &str) -> Option<&str> {
        self.get(key).map(|entry| entry.meanings.as_str())
    }
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes(slice.try_into().ok()?))
}

fn section_end(offset: usize, count: usize, item_size: usize, len: usize) -> Result<usize, String> {
    offset
        .checked_add(
            count
                .checked_mul(item_size)
                .ok_or_else(|| "内嵌词典二进制偏移溢出。".to_owned())?,
        )
        .filter(|end| *end <= len)
        .ok_or_else(|| "内嵌词典二进制分区越界。".to_owned())
}

/// Read-only view over `OUT_DIR/ecdict.bin`, compiled by `build.rs` and mapped
/// straight from the executable image without allocating a heap dictionary.
#[derive(Clone, Copy)]
struct EmbeddedDict {
    bytes: &'static [u8],
    entry_count: usize,
    entries_off: usize,
    buckets_off: usize,
    candidates_off: usize,
    candidate_count: usize,
    terms_off: usize,
    term_count: usize,
    postings_off: usize,
    posting_count: usize,
}

impl EmbeddedDict {
    fn parse(bytes: &'static [u8]) -> Result<Self, String> {
        if bytes.len() < EMBEDDED_HEADER_LEN {
            return Err("内嵌词典二进制头长度不足。".into());
        }
        if &bytes[..EMBEDDED_MAGIC.len()] != EMBEDDED_MAGIC {
            return Err("内嵌词典二进制魔数不匹配。".into());
        }
        let header_u32 = |offset: usize| {
            read_u32(bytes, offset).ok_or_else(|| "内嵌词典二进制头不完整。".to_owned())
        };
        let version = header_u32(8)?;
        if version != EMBEDDED_VERSION {
            return Err(format!("内嵌词典二进制版本不支持：{version}"));
        }
        let entry_count = header_u32(12)? as usize;
        let entries_off = header_u32(16)? as usize;
        let pool_off = header_u32(20)? as usize;
        let pool_len = header_u32(24)? as usize;
        let buckets_off = header_u32(28)? as usize;
        let candidates_off = header_u32(32)? as usize;
        let candidate_count = header_u32(36)? as usize;
        let terms_off = header_u32(40)? as usize;
        let term_count = header_u32(44)? as usize;
        let postings_off = header_u32(48)? as usize;
        let posting_count = header_u32(52)? as usize;
        if entries_off < EMBEDDED_HEADER_LEN || pool_off < EMBEDDED_HEADER_LEN {
            return Err("内嵌词典二进制分区偏移非法。".into());
        }
        section_end(entries_off, entry_count, EMBEDDED_ENTRY_LEN, bytes.len())?;
        section_end(buckets_off, CANDIDATE_BUCKET_COUNT, 4, bytes.len())?;
        section_end(
            candidates_off,
            candidate_count,
            EMBEDDED_CANDIDATE_LEN,
            bytes.len(),
        )?;
        section_end(terms_off, term_count, EMBEDDED_TERM_LEN, bytes.len())?;
        section_end(postings_off, posting_count, 4, bytes.len())?;
        let pool_end = pool_off
            .checked_add(pool_len)
            .ok_or_else(|| "内嵌词典字符串池偏移溢出。".to_owned())?;
        if pool_end != bytes.len() {
            return Err("内嵌词典字符串池范围非法。".into());
        }
        Ok(Self {
            bytes,
            entry_count,
            entries_off,
            buckets_off,
            candidates_off,
            candidate_count,
            terms_off,
            term_count,
            postings_off,
            posting_count,
        })
    }

    fn entry_field_u32(&self, index: usize, field: usize) -> Option<u32> {
        if index >= self.entry_count {
            return None;
        }
        let offset = self
            .entries_off
            .checked_add(index.checked_mul(EMBEDDED_ENTRY_LEN)?)?
            .checked_add(field)?;
        read_u32(self.bytes, offset)
    }

    fn entry_field_u16(&self, index: usize, field: usize) -> Option<u16> {
        if index >= self.entry_count {
            return None;
        }
        let offset = self
            .entries_off
            .checked_add(index.checked_mul(EMBEDDED_ENTRY_LEN)?)?
            .checked_add(field)?;
        read_u16(self.bytes, offset)
    }

    fn key_bytes_at(&self, index: usize) -> Option<&'static [u8]> {
        let bytes: &'static [u8] = self.bytes;
        let offset = self.entry_field_u32(index, 0)? as usize;
        let len = self.entry_field_u16(index, 12)? as usize;
        bytes.get(offset..offset.checked_add(len)?)
    }

    fn key_str_at(&self, index: usize) -> Option<&'static str> {
        std::str::from_utf8(self.key_bytes_at(index)?).ok()
    }

    fn field_str(
        &self,
        index: usize,
        offset_field: usize,
        len_field: usize,
    ) -> Option<&'static str> {
        let bytes: &'static [u8] = self.bytes;
        let offset = self.entry_field_u32(index, offset_field)? as usize;
        let len = self.entry_field_u16(index, len_field)? as usize;
        std::str::from_utf8(bytes.get(offset..offset.checked_add(len)?)?).ok()
    }

    fn meanings_at(&self, index: usize) -> Option<&'static str> {
        self.field_str(index, 8, 16)
    }

    fn entry(&self, key: &str) -> Option<EntryView<'static>> {
        let index = self.find_key(key)?;
        Some(EntryView {
            phonetic: self.field_str(index, 4, 14)?,
            meanings: self.meanings_at(index)?,
        })
    }

    fn find_key(&self, key: &str) -> Option<usize> {
        let target = key.as_bytes();
        let (mut low, mut high) = (0usize, self.entry_count);
        while low < high {
            let middle = low + (high - low) / 2;
            let current = self.key_bytes_at(middle)?;
            match current.cmp(target) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return Some(middle),
            }
        }
        None
    }

    fn lower_bound(&self, target: &[u8]) -> Option<usize> {
        let (mut low, mut high) = (0usize, self.entry_count);
        while low < high {
            let middle = low + (high - low) / 2;
            let current = self.key_bytes_at(middle)?;
            if current < target {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Some(low)
    }

    fn bucket_range(&self, len: usize) -> Option<(usize, usize)> {
        if !(3..=32).contains(&len) {
            return None;
        }
        let start_off = self.buckets_off.checked_add(len.checked_mul(4)?)?;
        let end_off = self
            .buckets_off
            .checked_add(len.checked_add(1)?.checked_mul(4)?)?;
        let start = read_u32(self.bytes, start_off)? as usize;
        let end = read_u32(self.bytes, end_off)? as usize;
        if start > end || end > self.candidate_count {
            return None;
        }
        Some((start, end))
    }

    fn candidate(&self, index: usize) -> Option<(usize, u32)> {
        if index >= self.candidate_count {
            return None;
        }
        let offset = self
            .candidates_off
            .checked_add(index.checked_mul(EMBEDDED_CANDIDATE_LEN)?)?;
        let entry = read_u32(self.bytes, offset)? as usize;
        let mask = read_u32(self.bytes, offset.checked_add(4)?)?;
        (entry < self.entry_count).then_some((entry, mask))
    }

    fn term_meta(&self, index: usize) -> Option<(&'static [u8], u32, u32)> {
        let bytes: &'static [u8] = self.bytes;
        if index >= self.term_count {
            return None;
        }
        let offset = self
            .terms_off
            .checked_add(index.checked_mul(EMBEDDED_TERM_LEN)?)?;
        let term_offset = read_u32(bytes, offset)? as usize;
        let term_len = read_u32(bytes, offset.checked_add(4)?)? as usize;
        let post_start = read_u32(bytes, offset.checked_add(8)?)?;
        let post_count = read_u32(bytes, offset.checked_add(12)?)?;
        let term = bytes.get(term_offset..term_offset.checked_add(term_len)?)?;
        Some((term, post_start, post_count))
    }

    fn find_term(&self, term: &str) -> Option<usize> {
        let target = term.as_bytes();
        let (mut low, mut high) = (0usize, self.term_count);
        while low < high {
            let middle = low + (high - low) / 2;
            let (current, _, _) = self.term_meta(middle)?;
            match current.cmp(target) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return Some(middle),
            }
        }
        None
    }

    fn posting(&self, index: usize) -> Option<u32> {
        if index >= self.posting_count {
            return None;
        }
        read_u32(
            self.bytes,
            self.postings_off.checked_add(index.checked_mul(4)?)?,
        )
    }

    fn posting_range(&self, post_start: u32, post_count: u32) -> Option<std::ops::Range<usize>> {
        let start = post_start as usize;
        let end = start.checked_add(post_count as usize)?;
        (end <= self.posting_count).then_some(start..end)
    }
}

fn embedded() -> Result<&'static EmbeddedDict, String> {
    static PARSED: OnceLock<Result<EmbeddedDict, String>> = OnceLock::new();
    let bytes: &'static [u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ecdict.bin"));
    PARSED
        .get_or_init(|| EmbeddedDict::parse(bytes))
        .as_ref()
        .map_err(|error| format!("内嵌词典加载失败：{error}"))
}

type GlossIndex = HashMap<String, Vec<(usize, Arc<str>)>>;

struct ExternalDictionary {
    words: DictMap,
    reverse: OnceLock<GlossIndex>,
}

enum BaseDictionary {
    Embedded(EmbeddedDict),
    External(ExternalDictionary),
}

struct Dictionary {
    base: BaseDictionary,
    overlay: DictMap,
    overlay_reverse: OnceLock<HashMap<String, Vec<(u8, String)>>>,
}

impl Dictionary {
    fn embedded_default() -> Result<Self, String> {
        Ok(Self {
            base: BaseDictionary::Embedded(*embedded()?),
            overlay: DictMap::new(),
            overlay_reverse: OnceLock::new(),
        })
    }

    fn entry<'a>(&'a self, key: &str) -> Option<EntryView<'a>> {
        if let Some(raw) = self.overlay.get(key) {
            return Some(EntryView {
                phonetic: &raw.phonetic,
                meanings: &raw.meanings,
            });
        }
        match &self.base {
            BaseDictionary::Embedded(embedded) => embedded.entry(key),
            BaseDictionary::External(external) => external.words.get(key).map(|raw| EntryView {
                phonetic: &raw.phonetic,
                meanings: &raw.meanings,
            }),
        }
    }

    #[cfg(test)]
    fn contains_key(&self, key: &str) -> bool {
        if self.overlay.contains_key(key) {
            return true;
        }
        match &self.base {
            BaseDictionary::Embedded(embedded) => embedded.find_key(key).is_some(),
            BaseDictionary::External(external) => external.words.contains_key(key),
        }
    }

    #[cfg(test)]
    fn word_count(&self) -> usize {
        match &self.base {
            BaseDictionary::Embedded(embedded) => {
                embedded.entry_count
                    + self
                        .overlay
                        .keys()
                        .filter(|key| embedded.find_key(key.as_str()).is_none())
                        .count()
            }
            BaseDictionary::External(external) => external.words.len(),
        }
    }

    fn overlay(&self) -> Option<&DictMap> {
        (!self.overlay.is_empty()).then_some(&self.overlay)
    }

    fn overlay_reverse(&self) -> &HashMap<String, Vec<(u8, String)>> {
        self.overlay_reverse
            .get_or_init(|| build_overlay_reverse(&self.overlay))
    }

    fn suggest_corrections(&self, word: &str, limit: usize) -> Vec<String> {
        match &self.base {
            BaseDictionary::Embedded(embedded) => {
                suggest_corrections_embedded(embedded, self.overlay(), word, limit)
            }
            BaseDictionary::External(external) => {
                suggest_corrections_in(&external.words, word, limit)
            }
        }
    }

    fn prefix_completions(&self, prefix: &str, limit: usize) -> Vec<(String, String)> {
        match &self.base {
            BaseDictionary::Embedded(embedded) => {
                prefix_completions_embedded(embedded, self.overlay(), prefix, limit)
            }
            BaseDictionary::External(external) => {
                prefix_completions_in(&external.words, prefix, limit)
            }
        }
    }
}

impl WordSource for Dictionary {
    fn meanings(&self, key: &str) -> Option<&str> {
        self.entry(key).map(|entry| entry.meanings)
    }
}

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
        let dictionary = match build_dictionary_from_dir(dir) {
            Ok(dictionary) => dictionary,
            Err(error) => {
                *self.warning.lock().expect("dictionary warning") =
                    Some(format!("外部词典加载失败，已使用内嵌词典：{error}"));
                Dictionary::embedded_default()?
            }
        };
        let current = Arc::new(dictionary);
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
        let dictionary = match result {
            Ok(dictionary) => dictionary,
            Err(error) => {
                *self.warning.lock().expect("dictionary warning") =
                    Some(format!("词典重新加载失败，继续使用原词典：{error}"));
                return Err(error);
            }
        };
        *self.current.write().expect("dictionary snapshot") = Some(Arc::new(dictionary));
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
    if left.len().abs_diff(right.len()) > 2 || left.len() > 32 || right.len() > 32 {
        return None;
    }
    let mut previous_previous = [0u8; 33];
    let mut previous = [0u8; 33];
    let mut current = [0u8; 33];
    for (index, slot) in previous[..=right.len()].iter_mut().enumerate() {
        *slot = index as u8;
    }
    for left_index in 1..=left.len() {
        current[0] = left_index as u8;
        for right_index in 1..=right.len() {
            let mut distance = previous[right_index]
                .saturating_add(1)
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
                distance = distance.min(previous_previous[right_index - 2].saturating_add(1));
            }
            current[right_index] = distance;
        }
        previous_previous = previous;
        previous = current;
    }
    let distance = previous[right.len()];
    (distance <= 2).then_some(distance)
}

fn letter_mask(word: &[u8]) -> u32 {
    word.iter()
        .filter(|byte| byte.is_ascii_alphabetic())
        .fold(0u32, |mask, byte| {
            mask | (1u32 << (byte.to_ascii_lowercase() - b'a'))
        })
}

fn levenshtein_peq(pattern: &[u8]) -> [u64; 26] {
    let mut peq = [0u64; 26];
    for (index, &byte) in pattern.iter().enumerate() {
        peq[(byte - b'a') as usize] |= 1u64 << index;
    }
    peq
}

/// Myers bit-parallel Levenshtein distance for patterns up to 32 bytes.
fn levenshtein_distance(pattern_len: usize, peq: &[u64; 26], text: &[u8]) -> usize {
    if pattern_len == 0 {
        return text.len();
    }
    let last = 1u64 << (pattern_len - 1);
    let mut positive = !0u64;
    let mut negative = 0u64;
    let mut score = pattern_len;
    for &byte in text {
        let eq = if byte.is_ascii_lowercase() {
            peq[(byte - b'a') as usize]
        } else {
            0
        };
        let xv = eq | negative;
        let xh = (((eq & positive).wrapping_add(positive)) ^ positive) | eq;
        let ph = negative | !(xh | positive);
        let mh = positive & xh;
        if ph & last != 0 {
            score += 1;
        }
        if mh & last != 0 {
            score -= 1;
        }
        let ph = (ph << 1) | 1;
        positive = (mh << 1) | !(xv | ph);
        negative = ph & xv;
    }
    score
}

/// OSA distance <= 2 implies Levenshtein distance <= 4, so the bit-parallel
/// bound cheaply rejects distant candidates before the exact DP.
fn bounded_damerau_pruned(query: &[u8], peq: &[u64; 26], candidate: &[u8]) -> Option<u8> {
    if levenshtein_distance(query.len(), peq, candidate) > 4 {
        return None;
    }
    bounded_damerau(query, candidate)
}

fn first_meaning(meanings: &str) -> String {
    meanings
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .take(96)
        .collect()
}

fn suggest_corrections_embedded(
    embedded: &EmbeddedDict,
    overlay: Option<&DictMap>,
    word: &str,
    limit: usize,
) -> Vec<String> {
    if limit == 0 || !valid_ascii_word(word, 3, 32) {
        return Vec::new();
    }
    let query = word.to_ascii_lowercase();
    let query_bytes = query.as_bytes();
    let query_mask = letter_mask(query_bytes);
    let query_peq = levenshtein_peq(query_bytes);
    let min_len = query.len().saturating_sub(2).max(3);
    let max_len = (query.len() + 2).min(32);
    let mut hits: Vec<(u8, &str)> = Vec::new();
    for len in min_len..=max_len {
        let Some((start, end)) = embedded.bucket_range(len) else {
            continue;
        };
        for bucket_index in start..end {
            let Some((entry_index, mask)) = embedded.candidate(bucket_index) else {
                continue;
            };
            if (mask ^ query_mask).count_ones() > 4 {
                continue;
            }
            let Some(candidate) = embedded.key_str_at(entry_index) else {
                continue;
            };
            if overlay.is_some_and(|overlay| overlay.contains_key(candidate)) {
                continue;
            }
            if let Some(distance) =
                bounded_damerau_pruned(query_bytes, &query_peq, candidate.as_bytes())
            {
                hits.push((distance, candidate));
            }
        }
    }
    if let Some(overlay) = overlay {
        for candidate in overlay.keys() {
            if !valid_ascii_word(candidate, 3, 32)
                || candidate.len().abs_diff(query.len()) > 2
                || (letter_mask(candidate.as_bytes()) ^ query_mask).count_ones() > 4
            {
                continue;
            }
            if let Some(distance) =
                bounded_damerau_pruned(query_bytes, &query_peq, candidate.as_bytes())
            {
                hits.push((distance, candidate.as_str()));
            }
        }
    }
    hits.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.len().cmp(&right.1.len()))
            .then_with(|| left.1.cmp(right.1))
    });
    hits.into_iter()
        .take(limit)
        .map(|(_, candidate)| candidate.to_owned())
        .collect()
}

pub fn suggest_corrections(word: &str, limit: usize) -> Vec<String> {
    if limit == 0 || !valid_ascii_word(word, 3, 32) {
        return Vec::new();
    }
    let snapshot = slot().current.read().expect("dictionary snapshot");
    if let Some(dictionary) = snapshot.as_ref() {
        return dictionary.suggest_corrections(word, limit);
    }
    drop(snapshot);
    match embedded() {
        Ok(embedded) => suggest_corrections_embedded(embedded, None, word, limit),
        Err(_) => Vec::new(),
    }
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

fn prefix_completions_embedded(
    embedded: &EmbeddedDict,
    overlay: Option<&DictMap>,
    prefix: &str,
    limit: usize,
) -> Vec<(String, String)> {
    if limit == 0 || !valid_ascii_word(prefix, 3, 24) {
        return Vec::new();
    }
    let prefix = prefix.to_ascii_lowercase();
    let prefix_bytes = prefix.as_bytes();
    let mut matches = Vec::new();
    if let Some(start) = embedded.lower_bound(prefix_bytes) {
        for index in start..embedded.entry_count {
            let Some(key_bytes) = embedded.key_bytes_at(index) else {
                break;
            };
            if !key_bytes.starts_with(prefix_bytes) {
                break;
            }
            if key_bytes.len() > 32 || !key_bytes.iter().all(u8::is_ascii_alphabetic) {
                continue;
            }
            let Some(key) = std::str::from_utf8(key_bytes).ok() else {
                continue;
            };
            if overlay.is_some_and(|overlay| overlay.contains_key(key)) {
                continue;
            }
            let Some(meanings) = embedded.meanings_at(index) else {
                continue;
            };
            matches.push((key.to_owned(), first_meaning(meanings)));
        }
    }
    if let Some(overlay) = overlay {
        for (key, entry) in overlay {
            if key.len() <= 32
                && key.bytes().all(|byte| byte.is_ascii_alphabetic())
                && key.starts_with(&prefix)
            {
                matches.push((key.clone(), first_meaning(&entry.meanings)));
            }
        }
    }
    matches.sort_by(|left, right| {
        left.0
            .len()
            .cmp(&right.0.len())
            .then_with(|| left.0.cmp(&right.0))
    });
    matches.into_iter().take(limit).collect()
}

pub fn prefix_completions(prefix: &str, limit: usize) -> Vec<(String, String)> {
    if limit == 0 || !valid_ascii_word(prefix, 3, 24) {
        return Vec::new();
    }
    let snapshot = slot().current.read().expect("dictionary snapshot");
    if let Some(dictionary) = snapshot.as_ref() {
        return dictionary.prefix_completions(prefix, limit);
    }
    drop(snapshot);
    match embedded() {
        Ok(embedded) => prefix_completions_embedded(embedded, None, prefix, limit),
        Err(_) => Vec::new(),
    }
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
        .map(|(word, entry)| (word.clone(), first_meaning(&entry.meanings)))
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

fn build_dictionary_from_dir(dir: &Path) -> Result<Dictionary, String> {
    let mut external = DictMap::new();
    let mut external_base = false;
    for name in ["ecdict.csv.gz", "ecdict.csv"] {
        if load_dictionary_file(&dir.join(name), b',', false, &mut external)? {
            external_base = true;
            if external.is_empty() {
                return Err(format!("{}：没有有效词条。", dir.join(name).display()));
            }
            break;
        }
    }
    if external_base {
        for (name, delimiter) in OVERLAY_FILES {
            load_dictionary_file(&dir.join(name), delimiter, true, &mut external)?;
        }
        return Ok(Dictionary {
            base: BaseDictionary::External(ExternalDictionary {
                words: external,
                reverse: OnceLock::new(),
            }),
            overlay: DictMap::new(),
            overlay_reverse: OnceLock::new(),
        });
    }

    let mut overlay = DictMap::new();
    for (name, delimiter) in OVERLAY_FILES {
        load_dictionary_file(&dir.join(name), delimiter, true, &mut overlay)?;
    }
    Ok(Dictionary {
        base: BaseDictionary::Embedded(*embedded()?),
        overlay,
        overlay_reverse: OnceLock::new(),
    })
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
fn discover_offline_derivatives<W: WordSource + ?Sized>(
    lemma: &str,
    map: &W,
) -> Vec<(String, String)> {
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
        let Some(meanings) = map.meanings(&cand) else {
            continue;
        };
        let items = parse_pos_items(meanings);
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
fn discover_offline_word_forms<W: WordSource + ?Sized>(
    lemma: &str,
    map: &W,
) -> Vec<(String, String)> {
    if lemma.len() < 2 || lemma.contains(' ') {
        return Vec::new();
    }
    let Some(base_meanings) = map.meanings(lemma) else {
        return Vec::new();
    };
    let mut noun = false;
    let mut verb = false;
    for (pos, _) in base_meanings.lines().filter_map(super::split_pos_line) {
        noun |= pos == "n.";
        verb |= pos.starts_with('v');
    }
    let mut forms = Vec::new();
    let mut add = |label: &str, candidates: Vec<String>| {
        if let Some(word) = candidates.into_iter().find(|candidate| {
            map.meanings(candidate).is_some_and(|meanings| {
                extract_stub_lemma(meanings).is_none_or(|base| base == lemma)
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

    if let Some(exact) = dictionary.entry(&key) {
        let mut meanings = exact.meanings.to_owned();
        let mut phonetic = exact.phonetic.to_owned();
        let mut base_lemma = None;
        let mut pos_items = parse_pos_items(&meanings);
        let has_real_pos = pos_items.iter().any(|i| !i.pos.is_empty());

        // If exact hit is only an inflection stub (e.g. `ran -> run的过去式`), enrich from lemma.
        if !has_real_pos
            && let Some(lemma) = extract_stub_lemma(&meanings)
            && let Some(base) = dictionary.entry(&lemma)
        {
            base_lemma = Some(lemma);
            if phonetic.is_empty() {
                phonetic = base.phonetic.to_owned();
            }
            meanings = format!("{meanings}\n{}", base.meanings);
            pos_items = parse_pos_items(&meanings);
        }

        let target_for_rel = base_lemma.as_deref().unwrap_or(&key);
        let word_forms = discover_offline_word_forms(target_for_rel, dictionary.as_ref());
        let derivatives = discover_offline_derivatives(target_for_rel, dictionary.as_ref());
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
        if let Some(base) = dictionary.entry(&lemma) {
            let base_meanings = base.meanings.to_owned();
            let pos_items = parse_pos_items(&base_meanings);
            let mut word_forms = vec![(relation.to_owned(), cleaned.clone())];
            for (lbl, wf) in discover_offline_word_forms(&lemma, dictionary.as_ref()) {
                if !word_forms.iter().any(|(_, existing)| existing == &wf) {
                    word_forms.push((lbl, wf));
                }
            }
            let derivatives = discover_offline_derivatives(&lemma, dictionary.as_ref());
            return Ok(DictionaryEntry {
                headword: cleaned,
                base_lemma: Some(lemma),
                meanings: base_meanings,
                pos_items,
                phonetic: base.phonetic.to_owned(),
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

fn build_overlay_reverse(overlay: &DictMap) -> HashMap<String, Vec<(u8, String)>> {
    let mut index: HashMap<String, Vec<(u8, String)>> = HashMap::new();
    for (eng_word, raw) in overlay {
        if eng_word.len() < 2 || eng_word.len() > 18 || eng_word.contains([' ', '-', '\'']) {
            continue;
        }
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
                        .push((rank as u8, eng_word.clone()));
                }
            }
        }
    }
    for hits in index.values_mut() {
        hits.sort_unstable_by(|(a, x), (b, y)| (*a, x.len(), x).cmp(&(*b, y.len(), y)));
        hits.dedup();
    }
    index
}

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

fn reverse_entry_from_hits<'a, I>(term: &str, hits: I) -> Option<DictionaryEntry>
where
    I: IntoIterator<Item = (u8, &'a str)>,
{
    let mut iter = hits.into_iter().peekable();
    let mut pos_items = Vec::new();
    let mut lines = Vec::new();
    while let Some(&(rank, _)) = iter.peek() {
        let pos = *REVERSE_POS.get(rank as usize)?;
        let mut words = Vec::with_capacity(5);
        while let Some(&(next_rank, word)) = iter.peek() {
            if next_rank != rank {
                break;
            }
            iter.next();
            if words.len() < 5 {
                words.push(word);
            }
        }
        let joined = words.join(" / ");
        lines.push(format!("{pos} {joined}"));
        pos_items.push(PosItem::simple(pos, joined));
    }
    Some(DictionaryEntry {
        headword: term.to_owned(),
        meanings: lines.join("\n"),
        pos_items,
        ..Default::default()
    })
}

fn embedded_reverse_entry(embedded: &EmbeddedDict, term: &str) -> Option<DictionaryEntry> {
    let term_index = embedded.find_term(term)?;
    let (_, post_start, post_count) = embedded.term_meta(term_index)?;
    let range = embedded.posting_range(post_start, post_count)?;
    let mut pos_items = Vec::new();
    let mut lines = Vec::new();
    let mut index = range.start;
    while index < range.end {
        let first = embedded.posting(index)?;
        let rank = (first >> 24) as u8;
        let pos = *REVERSE_POS.get(rank as usize)?;
        let mut words = Vec::with_capacity(5);
        while index < range.end && words.len() < 5 {
            let posting = embedded.posting(index)?;
            if (posting >> 24) as u8 != rank {
                break;
            }
            let entry_index = (posting & 0x00FF_FFFF) as usize;
            words.push(embedded.key_str_at(entry_index)?);
            index += 1;
        }
        while index < range.end {
            let posting = embedded.posting(index)?;
            if (posting >> 24) as u8 != rank {
                break;
            }
            index += 1;
        }
        let joined = words.join(" / ");
        lines.push(format!("{pos} {joined}"));
        pos_items.push(PosItem::simple(pos, joined));
    }
    Some(DictionaryEntry {
        headword: term.to_owned(),
        meanings: lines.join("\n"),
        pos_items,
        ..Default::default()
    })
}

fn merged_reverse_entry(
    dictionary: &Dictionary,
    embedded: &EmbeddedDict,
    term: &str,
) -> Option<DictionaryEntry> {
    let mut hits: Vec<(u8, String)> = Vec::new();
    if let Some(term_index) = embedded.find_term(term) {
        let (_, post_start, post_count) = embedded.term_meta(term_index)?;
        for index in embedded.posting_range(post_start, post_count)? {
            let posting = embedded.posting(index)?;
            let rank = (posting >> 24) as u8;
            let entry_index = (posting & 0x00FF_FFFF) as usize;
            let word = embedded.key_str_at(entry_index)?;
            if dictionary.overlay.contains_key(word) {
                continue;
            }
            hits.push((rank, word.to_owned()));
        }
    }
    if let Some(overlay_hits) = dictionary.overlay_reverse().get(term) {
        hits.extend(overlay_hits.iter().cloned());
    }
    if hits.is_empty() {
        return None;
    }
    hits.sort_unstable_by(|(a, x), (b, y)| (*a, x.len(), x).cmp(&(*b, y.len(), y)));
    hits.dedup();
    reverse_entry_from_hits(term, hits.iter().map(|(rank, word)| (*rank, word.as_str())))
}

fn external_reverse_entry(external: &ExternalDictionary, term: &str) -> Option<DictionaryEntry> {
    let hits = external
        .reverse
        .get_or_init(|| build_gloss_index(&external.words))
        .get(term)?;
    reverse_entry_from_hits(
        term,
        hits.iter().map(|(rank, word)| (*rank as u8, word.as_ref())),
    )
}

pub fn lookup_cjk_pos(cjk_word: &str) -> Result<Option<DictionaryEntry>, TranslateError> {
    let term = clean_lookup_word(cjk_word);
    if !is_short_cjk_word_query(term) {
        return Ok(None);
    }
    let dictionary = entries()?;
    let entry = match &dictionary.base {
        BaseDictionary::Embedded(embedded) => {
            if dictionary.overlay.is_empty() {
                embedded_reverse_entry(embedded, term)
            } else {
                merged_reverse_entry(&dictionary, embedded, term)
            }
        }
        BaseDictionary::External(external) => external_reverse_entry(external, term),
    };
    Ok(entry)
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
            prop_assert_eq!(original.word_count(), meanings.len());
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
            prop_assert_eq!(updated.word_count(), meanings.len());
            prop_assert_eq!(updated.entry("word0").unwrap().meanings, "final");
            prop_assert_eq!(
                original.entry("word0").unwrap().meanings,
                format!("n. {}", meanings[0])
            );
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
            assert!(current.contains_key("world"));
            assert!(current.word_count() > 40_000);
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
            cache
                .load(new.path())
                .unwrap()
                .entry("word")
                .unwrap()
                .meanings,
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

        let dictionary = build_dictionary_from_dir(&tmp_dir).unwrap();
        assert!(dictionary.entry("word").unwrap().meanings.contains('词'));
        assert_eq!(
            dictionary
                .entry("glosyn_custom_term")
                .map(|entry| entry.meanings),
            Some("n. 自定义词库测试释义")
        );
        assert_eq!(
            dictionary.entry("hello").map(|entry| entry.meanings),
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

    #[test]
    fn embedded_binary_rejects_corrupt_headers_and_truncation() {
        let original = embedded().unwrap().bytes;
        assert_eq!(&original[..8], b"GLOSDICT");
        let parsed = EmbeddedDict::parse(original).unwrap();
        assert!(parsed.entry_count > 40_000);
        let leak = |bytes: Vec<u8>| -> &'static [u8] { Box::leak(bytes.into_boxed_slice()) };

        let mut bad_magic = original.to_vec();
        bad_magic[0] ^= 1;
        assert!(EmbeddedDict::parse(leak(bad_magic)).is_err());

        let mut bad_version = original.to_vec();
        bad_version[8..12].copy_from_slice(&99u32.to_le_bytes());
        assert!(
            EmbeddedDict::parse(leak(bad_version))
                .err()
                .unwrap()
                .contains("版本")
        );

        let truncated = original[..original.len() - 10].to_vec();
        assert!(EmbeddedDict::parse(leak(truncated)).is_err());

        let mut bad_pool = original.to_vec();
        let pool_len = u32::from_le_bytes(original[24..28].try_into().unwrap());
        bad_pool[24..28].copy_from_slice(&(pool_len - 1).to_le_bytes());
        assert!(EmbeddedDict::parse(leak(bad_pool)).is_err());
    }

    #[test]
    fn embedded_completion_and_correction_match_legacy_full_scan() {
        let mut legacy = DictMap::new();
        parse_csv_into(
            GzDecoder::new(&include_bytes!("../../assets/ecdict.csv.gz")[..]),
            b',',
            false,
            &mut legacy,
        )
        .unwrap();
        let embedded = embedded().unwrap();
        for prefix in ["config", "ephem", "wor", "runn", "hello", "z", ""] {
            for limit in [0, 1, 4, 8, 64] {
                assert_eq!(
                    prefix_completions_embedded(embedded, None, prefix, limit),
                    prefix_completions_in(&legacy, prefix, limit),
                    "prefix={prefix} limit={limit}"
                );
            }
        }
        for word in [
            "ephemerl",
            "recieve",
            "configured",
            "helllo",
            "worl",
            "abc",
            "xyzzy",
            "teh",
        ] {
            for limit in [0, 1, 4, 8, 64] {
                assert_eq!(
                    suggest_corrections_embedded(embedded, None, word, limit),
                    suggest_corrections_in(&legacy, word, limit),
                    "word={word} limit={limit}"
                );
            }
        }
    }

    #[test]
    fn embedded_overlay_applies_to_lookup_reverse_completion_and_corrections() {
        let embedded = embedded().unwrap();
        let term_index = embedded.find_term("记录").expect("reverse term 记录");
        let (_, post_start, _) = embedded.term_meta(term_index).unwrap();
        let posting = embedded.posting(post_start as usize).unwrap();
        let overridden = embedded
            .key_str_at((posting & 0x00FF_FFFF) as usize)
            .unwrap()
            .to_owned();

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("custom_dict.csv"),
            format!(
                "{overridden},n. 无关释义\nconfigure,n. 覆盖配置\nglosyword,\"n. 叠加测试\nsecond line\"\n"
            ),
        )
        .unwrap();
        let dictionary = build_dictionary_from_dir(dir.path()).unwrap();
        assert_eq!(
            dictionary.entry("configure").unwrap().meanings,
            "n. 覆盖配置"
        );
        assert_eq!(
            dictionary.entry("glosyword").unwrap().meanings,
            "n. 叠加测试\nsecond line"
        );

        let stale = merged_reverse_entry(&dictionary, embedded, "记录").unwrap();
        let words: Vec<&str> = stale
            .pos_items
            .iter()
            .flat_map(|item| item.meaning.split(" / ").map(str::trim))
            .collect();
        assert!(!words.contains(&overridden.as_str()));

        let overlay_reverse = merged_reverse_entry(&dictionary, embedded, "叠加测试").unwrap();
        assert!(
            overlay_reverse
                .pos_items
                .iter()
                .any(|item| item.meaning == "glosyword")
        );

        let prefix = prefix_completions_embedded(embedded, dictionary.overlay(), "config", 8);
        assert_eq!(
            prefix
                .iter()
                .filter(|(word, _)| word == "configure")
                .cloned()
                .collect::<Vec<_>>(),
            vec![("configure".to_owned(), "n. 覆盖配置".to_owned())]
        );
        let overlay_prefix =
            prefix_completions_embedded(embedded, dictionary.overlay(), "glosy", 8);
        assert_eq!(
            overlay_prefix,
            vec![("glosyword".to_owned(), "n. 叠加测试".to_owned())]
        );
        let corrections =
            suggest_corrections_embedded(embedded, dictionary.overlay(), "glosywrd", 4);
        assert!(corrections.contains(&"glosyword".to_owned()));
    }

    #[test]
    fn bounded_damerau_uses_bounded_stack_storage_for_long_words() {
        assert_eq!(bounded_damerau(b"recieve", b"receive"), Some(1));
        assert_eq!(bounded_damerau(b"a", b"a"), Some(0));
        let longest = [b'a'; 32];
        assert_eq!(bounded_damerau(&longest, &longest), Some(0));
        let too_long = [b'a'; 33];
        assert_eq!(bounded_damerau(&too_long, &too_long), None);
        assert!(
            prefix_completions("config", 8)
                .iter()
                .any(|(w, _)| w == "configure")
        );
        assert!(suggest_corrections("ephemerl", 4).contains(&"ephemeral".to_owned()));
    }

    #[test]
    fn bit_parallel_levenshtein_and_pruned_osa_match_reference() {
        fn reference_levenshtein(left: &[u8], right: &[u8]) -> usize {
            let mut previous: Vec<usize> = (0..=right.len()).collect();
            for (left_index, left_byte) in left.iter().enumerate() {
                let mut current = vec![left_index + 1];
                for (right_index, right_byte) in right.iter().enumerate() {
                    current.push(
                        (previous[right_index + 1] + 1)
                            .min(current[right_index] + 1)
                            .min(previous[right_index] + usize::from(left_byte != right_byte)),
                    );
                }
                previous = current;
            }
            previous[right.len()]
        }

        let pairs = [
            ("ephemerl", "ephemeral"),
            ("recieve", "receive"),
            ("abcd", "badc"),
            ("abcdef", "fedcba"),
            ("abcdefgh", "abcdefgi"),
            ("abcdefgh", "bcdefghi"),
            ("configured", "configuration"),
            ("hello", "yellow"),
            ("zzzzzzzz", "zzzzzzzz"),
        ];
        for (query, candidate) in pairs {
            let peq = levenshtein_peq(query.as_bytes());
            assert_eq!(
                levenshtein_distance(query.len(), &peq, candidate.as_bytes()),
                reference_levenshtein(query.as_bytes(), candidate.as_bytes()),
                "query={query} candidate={candidate}"
            );
            assert_eq!(
                bounded_damerau_pruned(query.as_bytes(), &peq, candidate.as_bytes()),
                bounded_damerau(query.as_bytes(), candidate.as_bytes()),
                "query={query} candidate={candidate}"
            );
        }
        let longest = [b'a'; 32];
        let peq = levenshtein_peq(&longest);
        assert_eq!(levenshtein_distance(32, &peq, &longest), 0);
        let last_changed = [b'a'; 31].into_iter().chain(*b"b").collect::<Vec<_>>();
        assert_eq!(
            bounded_damerau_pruned(&longest, &peq, &last_changed),
            Some(1)
        );
    }
}
