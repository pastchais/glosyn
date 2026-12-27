//! Local offline English-Chinese dictionary backed by embedded ECDICT, with
//! external dictionary overrides, English inflection lemmatization, verb/noun
//! derivational family discovery, and CJK-to-English lexical reverse lookup.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use flate2::read::{DeflateDecoder, MultiGzDecoder as GzDecoder};

use super::{
    DictionaryEntry, DictionaryMeta, PosItem, Request, TranslateError, parse_exchange_forms,
    parse_pos_items,
};

const EMBEDDED_MAGIC: &[u8; 8] = b"GLOSDICT";
const EMBEDDED_VERSION: u32 = 2;
const EMBEDDED_HEADER_LEN: usize = 64;
const EMBEDDED_CANDIDATE_LEN: usize = 8;
const CANDIDATE_BUCKET_COUNT: usize = 34;
const PAYLOAD_BLOCK_SIZE: usize = 128;
const PAYLOAD_CACHE_CAPACITY: usize = 24;
const REVERSE_CACHE_CAPACITY: usize = 12;
const BASE_FILES: [&str; 2] = ["ecdict.csv.gz", "ecdict.csv"];
const OVERLAY_FILES: [(&str, u8); 3] = [
    ("dictionary.csv", b','),
    ("custom_dict.csv", b','),
    ("custom_dict.tsv", b'\t'),
];

#[derive(Clone, Default)]
struct RawEntry {
    phonetic: String,
    meanings: String,
    metadata: DictionaryMeta,
    exchange_forms: Vec<(String, String)>,
}

type DictMap = HashMap<String, RawEntry>;

struct EntryView<'a> {
    phonetic: Cow<'a, str>,
    meanings: Cow<'a, str>,
    metadata: Option<&'a DictionaryMeta>,
    exchange_forms: &'a [(String, String)],
}

trait WordSource {
    fn meanings(&self, key: &str) -> Option<Cow<'_, str>>;
}

impl WordSource for DictMap {
    fn meanings(&self, key: &str) -> Option<Cow<'_, str>> {
        self.get(key)
            .map(|entry| Cow::Borrowed(entry.meanings.as_str()))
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

struct PayloadSlot {
    phon_off: u32,
    phon_len: u16,
    mean_off: u32,
    mean_len: u16,
}

struct PayloadBlock {
    raw: Vec<u8>,
    slots: Vec<PayloadSlot>,
}

const MAX_DECOMPRESSED_BLOCK_BYTES: usize = 512 * 1024;

fn inflate_bounded(compressed: &[u8], initial_cap: usize) -> Option<Vec<u8>> {
    let mut raw = Vec::with_capacity(initial_cap);
    let read = DeflateDecoder::new(compressed)
        .take(MAX_DECOMPRESSED_BLOCK_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if read > MAX_DECOMPRESSED_BLOCK_BYTES {
        return None;
    }
    Some(raw)
}

impl PayloadBlock {
    fn decode(compressed: &[u8]) -> Option<Self> {
        let raw = inflate_bounded(compressed, 4096)?;
        let mut slots = Vec::with_capacity(PAYLOAD_BLOCK_SIZE);
        let mut cursor = 0usize;
        while cursor < raw.len() {
            let phon_len = read_u16(&raw, cursor)? as usize;
            let mean_len = read_u16(&raw, cursor.checked_add(2)?)? as usize;
            let phon_off = cursor.checked_add(4)?;
            let mean_off = phon_off.checked_add(phon_len)?;
            let next = mean_off.checked_add(mean_len)?;
            if next > raw.len() {
                return None;
            }
            slots.push(PayloadSlot {
                phon_off: phon_off as u32,
                phon_len: phon_len as u16,
                mean_off: mean_off as u32,
                mean_len: mean_len as u16,
            });
            cursor = next;
        }
        Some(Self { raw, slots })
    }

    fn entry(&self, slot_idx: usize) -> Option<(&str, &str)> {
        let slot = self.slots.get(slot_idx)?;
        let phon = std::str::from_utf8(
            self.raw
                .get(slot.phon_off as usize..slot.phon_off as usize + slot.phon_len as usize)?,
        )
        .ok()?;
        let mean = std::str::from_utf8(
            self.raw
                .get(slot.mean_off as usize..slot.mean_off as usize + slot.mean_len as usize)?,
        )
        .ok()?;
        Some((phon, mean))
    }

    fn meanings(&self, slot_idx: usize) -> Option<&str> {
        let slot = self.slots.get(slot_idx)?;
        std::str::from_utf8(
            self.raw
                .get(slot.mean_off as usize..slot.mean_off as usize + slot.mean_len as usize)?,
        )
        .ok()
    }
}

struct ReverseBlockEntry {
    term_off: u32,
    term_len: u16,
    postings_start: u32,
    postings_len: u16,
}

struct ReverseBlock {
    terms_raw: Vec<u8>,
    entries: Vec<ReverseBlockEntry>,
    postings: Vec<u32>,
}

impl ReverseBlock {
    fn decode(compressed: &[u8]) -> Option<Self> {
        let raw = inflate_bounded(compressed, 2048)?;
        let mut terms_raw = Vec::new();
        let mut entries = Vec::with_capacity(64);
        let mut postings = Vec::new();
        let mut cursor = 0usize;
        while cursor < raw.len() {
            let term_len = read_u16(&raw, cursor)? as usize;
            let term_start = cursor.checked_add(2)?;
            let term_end = term_start.checked_add(term_len)?;
            let count = read_u16(&raw, term_end)? as usize;
            let post_bytes_start = term_end.checked_add(2)?;
            let post_bytes_end = post_bytes_start.checked_add(count.checked_mul(4)?)?;
            if post_bytes_end > raw.len() {
                return None;
            }
            let term_off = terms_raw.len() as u32;
            terms_raw.extend_from_slice(&raw[term_start..term_end]);
            let postings_start = postings.len() as u32;
            for i in 0..count {
                postings.push(read_u32(&raw, post_bytes_start + i * 4)?);
            }
            entries.push(ReverseBlockEntry {
                term_off,
                term_len: term_len as u16,
                postings_start,
                postings_len: count as u16,
            });
            cursor = post_bytes_end;
        }
        Some(Self {
            terms_raw,
            entries,
            postings,
        })
    }

    fn find(&self, target: &[u8]) -> Option<&[u32]> {
        let (mut low, mut high) = (0usize, self.entries.len());
        while low < high {
            let mid = low + (high - low) / 2;
            let entry = &self.entries[mid];
            let current = &self.terms_raw
                [entry.term_off as usize..entry.term_off as usize + entry.term_len as usize];
            match current.cmp(target) {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid,
                std::cmp::Ordering::Equal => {
                    let start = entry.postings_start as usize;
                    let end = start + entry.postings_len as usize;
                    return self.postings.get(start..end);
                }
            }
        }
        None
    }
}

struct BlockLru<T> {
    capacity: usize,
    items: VecDeque<((usize, usize), Arc<T>)>,
}

impl<T> BlockLru<T> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            items: VecDeque::new(),
        }
    }

    fn get_or_insert(
        &mut self,
        key: (usize, usize),
        decode: impl FnOnce() -> Option<T>,
    ) -> Option<Arc<T>> {
        if let Some(pos) = self.items.iter().position(|(k, _)| *k == key) {
            let pair = self.items.remove(pos)?;
            let value = pair.1.clone();
            self.items.push_back(pair);
            return Some(value);
        }
        let value = Arc::new(decode()?);
        if self.items.len() >= self.capacity {
            self.items.pop_front();
        }
        self.items.push_back((key, value.clone()));
        Some(value)
    }
}

fn payload_cache() -> &'static Mutex<BlockLru<PayloadBlock>> {
    static CACHE: OnceLock<Mutex<BlockLru<PayloadBlock>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BlockLru::new(PAYLOAD_CACHE_CAPACITY)))
}

fn reverse_cache() -> &'static Mutex<BlockLru<ReverseBlock>> {
    static CACHE: OnceLock<Mutex<BlockLru<ReverseBlock>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BlockLru::new(REVERSE_CACHE_CAPACITY)))
}

/// Read-only view over `OUT_DIR/ecdict.bin` (`GLOSDICT v2`), compiled by `build.rs`.
/// Keys and spelling-correction candidates stay uncompressed for sub-microsecond
/// lookups, while phonetic/meaning payloads and CJK reverse blocks are inflated
/// on demand into tiny bounded LRU caches.
#[derive(Clone, Copy)]
struct EmbeddedDict {
    bytes: &'static [u8],
    entry_count: usize,
    key_offs_off: usize,
    key_pool_off: usize,
    key_pool_len: usize,
    buckets_off: usize,
    candidates_off: usize,
    candidate_count: usize,
    payload_block_count: usize,
    payload_offs_off: usize,
    payload_data_off: usize,
    payload_data_len: usize,
    rev_block_count: usize,
    rev_head_offs_off: usize,
    rev_blk_offs_off: usize,
    rev_head_pool_off: usize,
    rev_head_pool_len: usize,
    rev_data_off: usize,
    rev_data_len: usize,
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
        let key_offs_off = header_u32(16)? as usize;
        let key_pool_off = header_u32(20)? as usize;
        let key_pool_len = header_u32(24)? as usize;
        let buckets_off = header_u32(28)? as usize;
        let candidates_off = header_u32(32)? as usize;
        let candidate_count = header_u32(36)? as usize;
        let payload_offs_off = header_u32(40)? as usize;
        let payload_data_off = header_u32(44)? as usize;
        let rev_block_count = header_u32(48)? as usize;
        let rev_head_offs_off = header_u32(52)? as usize;
        let rev_blk_offs_off = header_u32(56)? as usize;
        let rev_data_off = header_u32(60)? as usize;

        if entry_count == 0 || key_offs_off != EMBEDDED_HEADER_LEN || rev_data_off > bytes.len() {
            return Err("内嵌词典二进制分区偏移非法。".into());
        }
        let payload_block_count = entry_count.div_ceil(PAYLOAD_BLOCK_SIZE);
        let key_offs_end = section_end(key_offs_off, entry_count + 1, 4, bytes.len())?;
        let key_pool_end = section_end(key_pool_off, key_pool_len, 1, bytes.len())?;
        let buckets_end = section_end(buckets_off, CANDIDATE_BUCKET_COUNT, 4, bytes.len())?;
        let candidates_end = section_end(
            candidates_off,
            candidate_count,
            EMBEDDED_CANDIDATE_LEN,
            bytes.len(),
        )?;
        let payload_offs_end =
            section_end(payload_offs_off, payload_block_count + 1, 4, bytes.len())?;
        let rev_head_offs_end =
            section_end(rev_head_offs_off, rev_block_count + 1, 4, bytes.len())?;
        let rev_head_pool_off = section_end(rev_blk_offs_off, rev_block_count + 1, 4, bytes.len())?;
        // Enforce canonical sequential, non-overlapping section layout.
        if key_offs_end != key_pool_off
            || key_pool_end != buckets_off
            || buckets_end != candidates_off
            || candidates_end != payload_offs_off
            || payload_offs_end != payload_data_off
            || payload_data_off > rev_head_offs_off
            || rev_head_offs_end != rev_blk_offs_off
            || rev_head_pool_off > rev_data_off
        {
            return Err("内嵌词典二进制分区顺序非法或存在重叠。".into());
        }
        let payload_data_len = rev_head_offs_off - payload_data_off;
        let rev_head_pool_len = rev_data_off - rev_head_pool_off;
        let rev_data_len = bytes.len() - rev_data_off;

        // Verify sentinel offsets match exact section sizes to catch truncation or corruption.
        let key_sentinel = read_u32(bytes, key_offs_off + entry_count * 4)
            .ok_or_else(|| "内嵌词典键偏移表损坏。".to_owned())?
            as usize;
        if key_sentinel != key_pool_len {
            return Err("内嵌词典字符串池范围非法。".into());
        }
        let payload_sentinel = read_u32(bytes, payload_offs_off + payload_block_count * 4)
            .ok_or_else(|| "内嵌词典释义块偏移表损坏。".to_owned())?
            as usize;
        if payload_sentinel != payload_data_len {
            return Err("内嵌词典释义块范围非法。".into());
        }
        let rev_head_sentinel = read_u32(bytes, rev_head_offs_off + rev_block_count * 4)
            .ok_or_else(|| "内嵌词典倒排头偏移表损坏。".to_owned())?
            as usize;
        if rev_head_sentinel != rev_head_pool_len {
            return Err("内嵌词典倒排头池范围非法。".into());
        }
        let rev_data_sentinel = read_u32(bytes, rev_blk_offs_off + rev_block_count * 4)
            .ok_or_else(|| "内嵌词典倒排块偏移表损坏。".to_owned())?
            as usize;
        if rev_data_sentinel != rev_data_len {
            return Err("内嵌词典倒排块范围非法。".into());
        }

        Ok(Self {
            bytes,
            entry_count,
            key_offs_off,
            key_pool_off,
            key_pool_len,
            buckets_off,
            candidates_off,
            candidate_count,
            payload_block_count,
            payload_offs_off,
            payload_data_off,
            payload_data_len,
            rev_block_count,
            rev_head_offs_off,
            rev_blk_offs_off,
            rev_head_pool_off,
            rev_head_pool_len,
            rev_data_off,
            rev_data_len,
        })
    }

    fn key_bytes_at(&self, index: usize) -> Option<&'static [u8]> {
        if index >= self.entry_count {
            return None;
        }
        let start = read_u32(self.bytes, self.key_offs_off + index * 4)? as usize;
        let end = read_u32(self.bytes, self.key_offs_off + (index + 1) * 4)? as usize;
        if start > end || end > self.key_pool_len {
            return None;
        }
        self.bytes
            .get(self.key_pool_off + start..self.key_pool_off + end)
    }

    fn key_str_at(&self, index: usize) -> Option<&'static str> {
        std::str::from_utf8(self.key_bytes_at(index)?).ok()
    }

    fn payload_block(&self, block_index: usize) -> Option<Arc<PayloadBlock>> {
        if block_index >= self.payload_block_count {
            return None;
        }
        let key = (self.bytes.as_ptr() as usize, block_index);
        let mut cache = payload_cache().lock().ok()?;
        cache.get_or_insert(key, || {
            let start = read_u32(self.bytes, self.payload_offs_off + block_index * 4)? as usize;
            let end = read_u32(self.bytes, self.payload_offs_off + (block_index + 1) * 4)? as usize;
            if start > end || end > self.payload_data_len {
                return None;
            }
            let compressed = self
                .bytes
                .get(self.payload_data_off + start..self.payload_data_off + end)?;
            PayloadBlock::decode(compressed)
        })
    }

    fn meanings_at(&self, index: usize) -> Option<String> {
        if index >= self.entry_count {
            return None;
        }
        let block = self.payload_block(index / PAYLOAD_BLOCK_SIZE)?;
        block
            .meanings(index % PAYLOAD_BLOCK_SIZE)
            .map(str::to_owned)
    }

    fn entry(&self, key: &str) -> Option<EntryView<'static>> {
        let index = self.find_key(key)?;
        let block = self.payload_block(index / PAYLOAD_BLOCK_SIZE)?;
        let (phonetic, meanings) = block.entry(index % PAYLOAD_BLOCK_SIZE)?;
        Some(EntryView {
            phonetic: Cow::Owned(phonetic.to_owned()),
            meanings: Cow::Owned(meanings.to_owned()),
            metadata: None,
            exchange_forms: &[],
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

    fn rev_head_bytes(&self, block_index: usize) -> Option<&'static [u8]> {
        if block_index >= self.rev_block_count {
            return None;
        }
        let start = read_u32(self.bytes, self.rev_head_offs_off + block_index * 4)? as usize;
        let end = read_u32(self.bytes, self.rev_head_offs_off + (block_index + 1) * 4)? as usize;
        if start > end || end > self.rev_head_pool_len {
            return None;
        }
        self.bytes
            .get(self.rev_head_pool_off + start..self.rev_head_pool_off + end)
    }

    fn reverse_block(&self, block_index: usize) -> Option<Arc<ReverseBlock>> {
        if block_index >= self.rev_block_count {
            return None;
        }
        let key = (self.bytes.as_ptr() as usize, block_index);
        let mut cache = reverse_cache().lock().ok()?;
        cache.get_or_insert(key, || {
            let start = read_u32(self.bytes, self.rev_blk_offs_off + block_index * 4)? as usize;
            let end = read_u32(self.bytes, self.rev_blk_offs_off + (block_index + 1) * 4)? as usize;
            if start > end || end > self.rev_data_len {
                return None;
            }
            let compressed = self
                .bytes
                .get(self.rev_data_off + start..self.rev_data_off + end)?;
            ReverseBlock::decode(compressed)
        })
    }

    fn with_reverse_postings<R>(&self, term: &str, f: impl FnOnce(&[u32]) -> R) -> Option<R> {
        if self.rev_block_count == 0 {
            return None;
        }
        let target = term.as_bytes();
        // Find the first block whose head term > target, then step back by 1.
        let (mut low, mut high) = (0usize, self.rev_block_count);
        while low < high {
            let mid = low + (high - low) / 2;
            let head = self.rev_head_bytes(mid)?;
            if head <= target {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low == 0 {
            return None;
        }
        let block = self.reverse_block(low - 1)?;
        let postings = block.find(target)?;
        Some(f(postings))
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
                phonetic: Cow::Borrowed(&raw.phonetic),
                meanings: Cow::Borrowed(&raw.meanings),
                metadata: Some(&raw.metadata),
                exchange_forms: &raw.exchange_forms,
            });
        }
        match &self.base {
            BaseDictionary::Embedded(embedded) => embedded.entry(key),
            BaseDictionary::External(external) => external.words.get(key).map(|raw| EntryView {
                phonetic: Cow::Borrowed(&raw.phonetic),
                meanings: Cow::Borrowed(&raw.meanings),
                metadata: Some(&raw.metadata),
                exchange_forms: &raw.exchange_forms,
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
    fn meanings(&self, key: &str) -> Option<Cow<'_, str>> {
        self.entry(key).map(|entry| entry.meanings)
    }
}

#[derive(Default)]
struct DictionaryCache {
    current: RwLock<Option<Arc<Dictionary>>>,
    cache_id: Mutex<Option<uuid::Uuid>>,
    loading: Mutex<()>,
    warning: Mutex<Option<String>>,
    reload_requested: AtomicU64,
}

impl DictionaryCache {
    fn cache_id(&self) -> uuid::Uuid {
        let mut id = self.cache_id.lock().expect("dictionary cache id");
        *id.get_or_insert_with(|| {
            let dir = crate::config::dictionary_dir();
            let has_files = BASE_FILES
                .into_iter()
                .chain(OVERLAY_FILES.map(|(name, _)| name))
                .any(|name| !matches!(dir.join(name).try_exists(), Ok(false)));
            if has_files {
                uuid::Uuid::new_v4()
            } else {
                uuid::Uuid::nil()
            }
        })
    }

    fn publish(&self, dictionary: Dictionary, reload: bool) -> Arc<Dictionary> {
        let mut id = self.cache_id.lock().expect("dictionary cache id");
        if matches!(dictionary.base, BaseDictionary::Embedded(_)) && dictionary.overlay.is_empty() {
            *id = Some(uuid::Uuid::nil());
        } else if reload || id.is_none_or(|current| current.is_nil()) {
            *id = Some(uuid::Uuid::new_v4());
        }
        let current = Arc::new(dictionary);
        *self.current.write().expect("dictionary snapshot") = Some(current.clone());
        current
    }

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
        Ok(self.publish(dictionary, false))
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
        self.publish(dictionary, true);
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

pub(super) fn cache_id() -> uuid::Uuid {
    slot().cache_id()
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
    enum Source<'a> {
        Embedded(usize),
        Overlay(&'a str),
    }
    let prefix = prefix.to_ascii_lowercase();
    let prefix_bytes = prefix.as_bytes();
    let mut candidates: Vec<(&str, Source<'_>)> = Vec::new();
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
            candidates.push((key, Source::Embedded(index)));
        }
    }
    if let Some(overlay) = overlay {
        for (key, entry) in overlay {
            if key.len() <= 32
                && key.bytes().all(|byte| byte.is_ascii_alphabetic())
                && key.starts_with(&prefix)
            {
                candidates.push((key.as_str(), Source::Overlay(&entry.meanings)));
            }
        }
    }
    candidates.sort_by(|left, right| {
        left.0
            .len()
            .cmp(&right.0.len())
            .then_with(|| left.0.cmp(right.0))
    });
    candidates
        .into_iter()
        .take(limit)
        .filter_map(|(key, source)| match source {
            Source::Embedded(index) => {
                let meanings = embedded.meanings_at(index)?;
                Some((key.to_owned(), first_meaning(&meanings)))
            }
            Source::Overlay(meanings) => Some((key.to_owned(), first_meaning(meanings))),
        })
        .collect()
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

#[derive(Clone, Copy)]
struct CsvLayout {
    phonetic: Option<usize>,
    translation: Option<usize>,
    collins: Option<usize>,
    oxford: Option<usize>,
    tag: Option<usize>,
    bnc: Option<usize>,
    frq: Option<usize>,
    exchange: Option<usize>,
}

impl CsvLayout {
    fn for_len(len: usize) -> Self {
        if len >= 11 {
            // Standard ECDICT 13 columns: word,phonetic,definition,translation,
            // pos,collins,oxford,tag,bnc,frq,exchange,detail,audio.
            Self {
                phonetic: Some(1),
                translation: Some(3),
                collins: Some(5),
                oxford: Some(6),
                tag: Some(7),
                bnc: Some(8),
                frq: Some(9),
                exchange: Some(10),
            }
        } else if len >= 3 {
            Self {
                phonetic: Some(1),
                translation: Some(2),
                collins: None,
                oxford: None,
                tag: None,
                bnc: None,
                frq: None,
                exchange: None,
            }
        } else {
            Self {
                phonetic: None,
                translation: Some(1),
                collins: None,
                oxford: None,
                tag: None,
                bnc: None,
                frq: None,
                exchange: None,
            }
        }
    }

    fn from_header(record: &csv::StringRecord) -> Option<Self> {
        let col = |names: &[&str]| {
            record.iter().position(|cell| {
                let cell = cell.trim();
                names.iter().any(|name| cell.eq_ignore_ascii_case(name))
            })
        };
        let translation = col(&["translation"])?;
        Some(Self {
            phonetic: col(&["phonetic"]),
            translation: Some(translation),
            collins: col(&["collins"]),
            oxford: col(&["oxford"]),
            tag: col(&["tag", "tags"]),
            bnc: col(&["bnc"]),
            frq: col(&["frq"]),
            exchange: col(&["exchange"]),
        })
    }

    fn cell(record: &csv::StringRecord, column: Option<usize>) -> &str {
        column
            .and_then(|index| record.get(index))
            .map(str::trim)
            .unwrap_or("")
    }
}

fn parse_ecdict_rank(raw: &str) -> Option<u32> {
    raw.trim()
        .trim_matches('"')
        .parse::<u32>()
        .ok()
        .filter(|value| *value > 0)
}

fn parse_ecdict_flag(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "1" | "true" | "yes" | "y")
        || lower.parse::<u32>().is_ok_and(|value| value > 0)
}

fn parse_ecdict_collins(raw: &str) -> u8 {
    raw.trim()
        .parse::<u8>()
        .ok()
        .filter(|value| (1..=5).contains(value))
        .unwrap_or(0)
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
    let mut layout = None;
    let mut first_record = true;
    for record in csv_reader.records() {
        let record = record.map_err(|error| format!("词典 CSV 读取失败：{error}"))?;
        let word = record.get(0).unwrap_or("").trim();
        let line = record.position().map_or(0, |position| position.line());
        if word.is_empty() {
            return Err(format!("词典第 {line} 行缺少单词。"));
        }
        if record.len() < 2 {
            return Err(format!("词典第 {line} 行缺少释义字段。"));
        }
        if std::mem::take(&mut first_record) && word.eq_ignore_ascii_case("word") {
            let second = record.get(1).unwrap_or("").trim();
            let second_is_header = [
                "phonetic",
                "definition",
                "translation",
                "meaning",
                "meanings",
            ]
            .iter()
            .any(|name| second.eq_ignore_ascii_case(name));
            if let Some(from_header) = CsvLayout::from_header(&record) {
                layout = Some(from_header);
                continue;
            }
            if second_is_header {
                layout = Some(CsvLayout::for_len(record.len()));
                continue;
            }
        }
        let row_layout = layout.unwrap_or_else(|| CsvLayout::for_len(record.len()));
        let translation_col = row_layout.translation.unwrap_or(1);
        let raw_meanings = record
            .get(translation_col)
            .map(str::trim)
            .ok_or_else(|| format!("词典第 {line} 行缺少 translation 字段。"))?;
        if raw_meanings.is_empty() {
            continue;
        }
        let raw_phonetic = CsvLayout::cell(&record, row_layout.phonetic);
        let mut metadata = DictionaryMeta {
            collins: parse_ecdict_collins(CsvLayout::cell(&record, row_layout.collins)),
            oxford: parse_ecdict_flag(CsvLayout::cell(&record, row_layout.oxford)),
            bnc: parse_ecdict_rank(CsvLayout::cell(&record, row_layout.bnc)),
            frq: parse_ecdict_rank(CsvLayout::cell(&record, row_layout.frq)),
            ..Default::default()
        };
        for tag in CsvLayout::cell(&record, row_layout.tag)
            .split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';' | '，' | '；' | '|'))
        {
            metadata.add_exam_tag(tag);
        }
        let (_, exchange_forms) =
            parse_exchange_forms(CsvLayout::cell(&record, row_layout.exchange));
        let entry = RawEntry {
            phonetic: raw_phonetic.to_string(),
            meanings: raw_meanings.replace("\\n", "\n").replace("\\r", ""),
            metadata,
            exchange_forms,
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
    for name in BASE_FILES {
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
        let items = parse_pos_items(&meanings);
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
                extract_stub_lemma(&meanings).is_none_or(|base| base == lemma)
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
            && !matches!(last, 'w'..='y')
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

fn push_unique_forms(
    target: &mut Vec<(String, String)>,
    forms: impl IntoIterator<Item = (String, String)>,
) {
    for (label, word) in forms {
        if word.trim().is_empty()
            || target
                .iter()
                .any(|(_, existing)| existing.eq_ignore_ascii_case(&word))
        {
            continue;
        }
        target.push((label, word));
        if target.len() >= 12 {
            break;
        }
    }
}

pub fn lookup(word: &str) -> Result<DictionaryEntry, TranslateError> {
    lookup_in(word, entries()?.as_ref())
}

fn lookup_in(word: &str, dictionary: &Dictionary) -> Result<DictionaryEntry, TranslateError> {
    let cleaned = clean_lookup_word(word).replace('’', "'");
    if cleaned.is_empty() {
        return Err(TranslateError::Skip);
    }
    let key = cleaned.to_ascii_lowercase();
    if let Some(exact) = dictionary.entry(&key) {
        let metadata = exact.metadata.cloned().unwrap_or_default();
        let mut word_forms = exact.exchange_forms.to_vec();
        let mut meanings = exact.meanings.into_owned();
        let mut phonetic = exact.phonetic.into_owned();
        let mut base_lemma = None;
        let mut pos_items = parse_pos_items(&meanings);
        let has_real_pos = pos_items.iter().any(|i| !i.pos.is_empty());

        // If exact hit is only an inflection stub (e.g. `ran -> run的过去式`), enrich from lemma.
        if !has_real_pos
            && let Some(lemma) = extract_stub_lemma(&meanings)
            && let Some(base) = dictionary.entry(&lemma)
        {
            base_lemma = Some(lemma);
            let EntryView {
                phonetic: base_phonetic,
                meanings: base_meanings,
                metadata: base_metadata,
                exchange_forms: base_forms,
            } = base;
            if phonetic.is_empty() {
                phonetic = base_phonetic.into_owned();
            }
            let mut metadata = metadata;
            if let Some(base_metadata) = base_metadata {
                metadata.merge_from(base_metadata);
            }
            push_unique_forms(&mut word_forms, base_forms.iter().cloned());
            meanings = format!("{meanings}\n{base_meanings}");
            pos_items = parse_pos_items(&meanings);
            let target_for_rel = base_lemma.as_deref().unwrap_or(&key);
            push_unique_forms(
                &mut word_forms,
                discover_offline_word_forms(target_for_rel, dictionary),
            );
            let derivatives = discover_offline_derivatives(target_for_rel, dictionary);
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
                metadata,
            });
        }

        let target_for_rel = base_lemma.as_deref().unwrap_or(&key);
        push_unique_forms(
            &mut word_forms,
            discover_offline_word_forms(target_for_rel, dictionary),
        );
        let derivatives = discover_offline_derivatives(target_for_rel, dictionary);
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
            metadata,
        });
    }

    // Fallback to morphological lemmatization (`configured` -> `configure`, `runs` -> `run`).
    for (lemma, relation) in lemma_candidates(&key) {
        if let Some(base) = dictionary.entry(&lemma) {
            let EntryView {
                phonetic: base_phonetic,
                meanings: base_meanings,
                metadata: base_metadata,
                exchange_forms: base_forms,
            } = base;
            let pos_items = parse_pos_items(&base_meanings);
            let mut word_forms = vec![(relation.to_owned(), cleaned.clone())];
            push_unique_forms(&mut word_forms, base_forms.iter().cloned());
            push_unique_forms(
                &mut word_forms,
                discover_offline_word_forms(&lemma, dictionary),
            );
            let derivatives = discover_offline_derivatives(&lemma, dictionary);
            return Ok(DictionaryEntry {
                headword: cleaned,
                base_lemma: Some(lemma),
                meanings: base_meanings.into_owned(),
                pos_items,
                phonetic: base_phonetic.into_owned(),
                uk_phonetic: String::new(),
                us_phonetic: String::new(),
                word_forms,
                derivatives,
                metadata: base_metadata.cloned().unwrap_or_default(),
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
    embedded.with_reverse_postings(term, |postings| {
        let mut pos_items = Vec::new();
        let mut lines = Vec::new();
        let mut index = 0usize;
        while index < postings.len() {
            let first = postings[index];
            let rank = (first >> 24) as u8;
            let pos = *REVERSE_POS.get(rank as usize)?;
            let mut words = Vec::with_capacity(5);
            while index < postings.len() && words.len() < 5 {
                let posting = postings[index];
                if (posting >> 24) as u8 != rank {
                    break;
                }
                let entry_index = (posting & 0x00FF_FFFF) as usize;
                words.push(embedded.key_str_at(entry_index)?);
                index += 1;
            }
            while index < postings.len() {
                let posting = postings[index];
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
    })?
}

fn merged_reverse_entry(
    dictionary: &Dictionary,
    embedded: &EmbeddedDict,
    term: &str,
) -> Option<DictionaryEntry> {
    let mut hits: Vec<(u8, String)> = Vec::new();
    let _ = embedded.with_reverse_postings(term, |postings| {
        for &posting in postings {
            let rank = (posting >> 24) as u8;
            let entry_index = (posting & 0x00FF_FFFF) as usize;
            let Some(word) = embedded.key_str_at(entry_index) else {
                continue;
            };
            if dictionary.overlay.contains_key(word) {
                continue;
            }
            hits.push((rank, word.to_owned()));
        }
    });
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

fn allows_chinese_lookup(req: &Request) -> bool {
    is_short_cjk_word_query(&req.text)
        && req.target_lang == "en"
        && (matches!(req.source_lang.as_str(), "" | "auto")
            || crate::languages::canonical(&req.source_lang) == crate::languages::ZH_HANS)
}

pub(crate) fn lookup_embedded(req: &Request) -> Result<DictionaryEntry, TranslateError> {
    if allows_english_lookup(req) {
        let dictionary = Dictionary::embedded_default().map_err(TranslateError::Message)?;
        return lookup_in(&req.text, &dictionary);
    }
    if allows_chinese_lookup(req) {
        let dictionary = embedded().map_err(TranslateError::Message)?;
        return embedded_reverse_entry(dictionary, clean_lookup_word(&req.text))
            .ok_or(TranslateError::Skip);
    }
    Err(TranslateError::Skip)
}

pub fn translate(req: &Request) -> Result<super::ProviderResult, TranslateError> {
    if allows_english_lookup(req) {
        let entry = lookup(&req.text)?;
        return Ok(super::ProviderResult {
            text: entry.display_text(),
            detected_lang: "en".into(),
            dictionary: Some(entry),
            thinking: None,
        });
    }
    if allows_chinese_lookup(req) {
        let entry = lookup_cjk_pos(&req.text)?.ok_or(TranslateError::Skip)?;
        return Ok(super::ProviderResult {
            text: entry.display_text(),
            detected_lang: "zh-HANS".into(),
            dictionary: Some(entry),
            thinking: None,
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
                ..Default::default()
            },
        );
        words.insert(
            "ephemeris".into(),
            RawEntry {
                phonetic: String::new(),
                meanings: "n. 星历表".into(),
                ..Default::default()
            },
        );
        words.insert(
            "receive".into(),
            RawEntry {
                phonetic: String::new(),
                meanings: "v. 收到".into(),
                ..Default::default()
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
    fn dictionary_query_key_tracks_the_last_successful_reload() {
        const CHILD: &str = "GLOSYN_TEST_ISOLATED_DICTIONARY_KEY";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(
                status.success(),
                "isolated dictionary test failed: {status}"
            );
            return;
        }
        crate::config::isolate_data_dir();
        let dir = crate::config::dictionary_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("custom_dict.csv");
        let request = Request {
            text: "hello".into(),
            source_lang: "en".into(),
            target_lang: "zh-HANS".into(),
            translation_only: false,
            polish: false,
        };
        let settings = crate::config::Settings::default();
        let key = || {
            crate::translate::cache::QueryKey::new(
                &request,
                crate::translate::Service::Dictionary,
                &settings,
            )
        };
        let embedded = key();
        let cache = slot();
        cache.load(&dir).unwrap();
        assert_eq!(key(), embedded);
        std::fs::write(&path, "hello,alpha\n").unwrap();
        cache.reload(&dir, cache.request_reload()).unwrap();
        let first = key();
        assert_ne!(first, embedded);
        std::fs::write(&path, "hello,bravo\n").unwrap();
        cache.reload(&dir, cache.request_reload()).unwrap();
        let second = key();
        assert_ne!(first, second);
        std::fs::write(&path, "broken\n").unwrap();
        assert!(cache.reload(&dir, cache.request_reload()).is_err());
        assert_eq!(key(), second);
        std::fs::remove_file(path).unwrap();
        cache.reload(&dir, cache.request_reload()).unwrap();
        assert_eq!(key(), embedded);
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
                .map(|entry| entry.meanings.into_owned()),
            Some("n. 自定义词库测试释义".to_owned())
        );
        assert_eq!(
            dictionary
                .entry("hello")
                .map(|entry| entry.meanings.into_owned()),
            Some("int. 自定义覆盖问候".to_owned())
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

        // Overlapping section offsets must be rejected.
        let mut overlapping = original.to_vec();
        let key_offs_off = u32::from_le_bytes(original[16..20].try_into().unwrap());
        overlapping[20..24].copy_from_slice(&key_offs_off.to_le_bytes());
        assert!(
            EmbeddedDict::parse(leak(overlapping))
                .err()
                .unwrap()
                .contains("重叠")
        );
    }

    fn build_synthetic_v2(
        entries: &[(String, String, String)],
        reverse: &[(String, Vec<u32>)],
    ) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::DeflateEncoder;
        use std::io::Write;

        let compress = |raw: &[u8]| -> Vec<u8> {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(raw).unwrap();
            enc.finish().unwrap()
        };

        let mut key_pool = Vec::new();
        let mut key_offs = Vec::with_capacity(entries.len() + 1);
        for (k, _, _) in entries {
            key_offs.push(key_pool.len() as u32);
            key_pool.extend_from_slice(k.as_bytes());
        }
        key_offs.push(key_pool.len() as u32);

        let mut payload_offs = Vec::new();
        let mut payload_data = Vec::new();
        for chunk in entries.chunks(PAYLOAD_BLOCK_SIZE) {
            payload_offs.push(payload_data.len() as u32);
            let mut raw = Vec::new();
            for (_, phon, mean) in chunk {
                raw.extend_from_slice(&(phon.len() as u16).to_le_bytes());
                raw.extend_from_slice(&(mean.len() as u16).to_le_bytes());
                raw.extend_from_slice(phon.as_bytes());
                raw.extend_from_slice(mean.as_bytes());
            }
            payload_data.extend_from_slice(&compress(&raw));
        }
        payload_offs.push(payload_data.len() as u32);

        let rev_chunks: Vec<_> = reverse.chunks(PAYLOAD_BLOCK_SIZE).collect();
        let mut rev_head_offs = Vec::with_capacity(rev_chunks.len() + 1);
        let mut rev_head_pool = Vec::new();
        let mut rev_blk_offs = Vec::with_capacity(rev_chunks.len() + 1);
        let mut rev_data = Vec::new();
        for chunk in &rev_chunks {
            rev_head_offs.push(rev_head_pool.len() as u32);
            rev_head_pool.extend_from_slice(chunk[0].0.as_bytes());
            rev_blk_offs.push(rev_data.len() as u32);
            let mut raw = Vec::new();
            for (term, posts) in *chunk {
                raw.extend_from_slice(&(term.len() as u16).to_le_bytes());
                raw.extend_from_slice(term.as_bytes());
                raw.extend_from_slice(&(posts.len() as u16).to_le_bytes());
                for &p in posts {
                    raw.extend_from_slice(&p.to_le_bytes());
                }
            }
            rev_data.extend_from_slice(&compress(&raw));
        }
        rev_head_offs.push(rev_head_pool.len() as u32);
        rev_blk_offs.push(rev_data.len() as u32);

        let key_offs_off = EMBEDDED_HEADER_LEN;
        let key_pool_off = key_offs_off + key_offs.len() * 4;
        let buckets_off = key_pool_off + key_pool.len();
        let candidates_off = buckets_off + CANDIDATE_BUCKET_COUNT * 4;
        let payload_offs_off = candidates_off;
        let payload_data_off = payload_offs_off + payload_offs.len() * 4;
        let rev_head_offs_off = payload_data_off + payload_data.len();
        let rev_blk_offs_off = rev_head_offs_off + rev_head_offs.len() * 4;
        let rev_head_pool_off = rev_blk_offs_off + rev_blk_offs.len() * 4;
        let rev_data_off = rev_head_pool_off + rev_head_pool.len();

        let mut out = Vec::new();
        out.extend_from_slice(EMBEDDED_MAGIC);
        out.extend_from_slice(&EMBEDDED_VERSION.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        out.extend_from_slice(&(key_offs_off as u32).to_le_bytes());
        out.extend_from_slice(&(key_pool_off as u32).to_le_bytes());
        out.extend_from_slice(&(key_pool.len() as u32).to_le_bytes());
        out.extend_from_slice(&(buckets_off as u32).to_le_bytes());
        out.extend_from_slice(&(candidates_off as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(payload_offs_off as u32).to_le_bytes());
        out.extend_from_slice(&(payload_data_off as u32).to_le_bytes());
        out.extend_from_slice(&(rev_chunks.len() as u32).to_le_bytes());
        out.extend_from_slice(&(rev_head_offs_off as u32).to_le_bytes());
        out.extend_from_slice(&(rev_blk_offs_off as u32).to_le_bytes());
        out.extend_from_slice(&(rev_data_off as u32).to_le_bytes());
        for v in key_offs {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&key_pool);
        for _ in 0..CANDIDATE_BUCKET_COUNT {
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        for v in payload_offs {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&payload_data);
        for v in rev_head_offs {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in rev_blk_offs {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&rev_head_pool);
        out.extend_from_slice(&rev_data);
        out
    }

    #[test]
    fn glosdict_v2_handles_127_128_129_blocks_reverse_boundaries_and_corrupt_deflate() {
        use flate2::Compression;
        use flate2::write::DeflateEncoder;
        use std::io::Write;

        let leak = |bytes: Vec<u8>| -> &'static [u8] { Box::leak(bytes.into_boxed_slice()) };

        // 1. Test exact 127, 128, and 129 entry block boundaries.
        for count in [127usize, 128, 129] {
            let entries: Vec<_> = (0..count)
                .map(|i| {
                    (
                        format!("w{i:04}"),
                        format!("p{i}"),
                        format!("n. meaning-{i}"),
                    )
                })
                .collect();
            let blob = leak(build_synthetic_v2(&entries, &[]));
            let dict = EmbeddedDict::parse(blob).unwrap();
            for check in [0, count - 2, count - 1] {
                let key = format!("w{check:04}");
                let idx = dict.find_key(&key).expect("key exists");
                assert_eq!(idx, check);
                let view = dict.entry(&key).expect("payload decodes");
                assert_eq!(view.phonetic.as_ref(), format!("p{check}"));
                assert_eq!(view.meanings.as_ref(), format!("n. meaning-{check}"));
            }
        }

        // 2. Test multi-block reverse lookup across 3 blocks (260 terms: [0..128), [128..256), [256..260)).
        let entries: Vec<_> = (0..10)
            .map(|i| (format!("word{i:02}"), String::new(), "n. x".into()))
            .collect();
        let reverse: Vec<_> = (0..260usize)
            .map(|i| (format!("t{i:04}"), vec![(1u32 << 24) | (i % 10) as u32]))
            .collect();
        let rev_blob = leak(build_synthetic_v2(&entries, &reverse));
        let rev_dict = EmbeddedDict::parse(rev_blob).unwrap();
        for idx in [0usize, 127, 128, 255, 256, 259] {
            let term = format!("t{idx:04}");
            let got = rev_dict
                .with_reverse_postings(&term, |p| p.to_vec())
                .expect("term found across reverse blocks");
            assert_eq!(got, vec![(1u32 << 24) | (idx % 10) as u32]);
        }
        assert!(rev_dict.with_reverse_postings("a0000", |_| ()).is_none());
        assert!(rev_dict.with_reverse_postings("z9999", |_| ()).is_none());

        // 3. Corrupted deflate bytes return None cleanly instead of panicking.
        assert!(PayloadBlock::decode(&[0xff, 0x00, 0xde, 0xad]).is_none());
        assert!(ReverseBlock::decode(&[0xff, 0x00, 0xde, 0xad]).is_none());

        // 4. Oversized deflate payload exceeding MAX_DECOMPRESSED_BLOCK_BYTES is rejected.
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&vec![0u8; MAX_DECOMPRESSED_BLOCK_BYTES + 1024])
            .unwrap();
        let bomb = enc.finish().unwrap();
        assert!(PayloadBlock::decode(&bomb).is_none());
        assert!(ReverseBlock::decode(&bomb).is_none());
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
        let posting = embedded
            .with_reverse_postings("记录", |postings| postings[0])
            .expect("reverse term 记录");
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
    fn ecdict_13_columns_parse_metadata_while_3_columns_stay_minimal() {
        let mut standard = DictMap::new();
        parse_csv_into(
            "abandon,əˈbændən,,v. 放弃,4,5,1,cet4 cet6 ky,1234,567,p:abandoned/d:abandoned/i:abandoning/3:abandons,detail,audio\n".as_bytes(),
            b',',
            false,
            &mut standard,
        )
        .unwrap();
        let raw = standard.get("abandon").unwrap();
        assert_eq!(raw.phonetic, "əˈbændən");
        assert_eq!(raw.meanings, "v. 放弃");
        assert_eq!(raw.metadata.collins, 5);
        assert!(raw.metadata.oxford);
        assert_eq!(raw.metadata.exam_tags, ["CET4", "CET6", "考研"]);
        assert_eq!(raw.metadata.bnc, Some(1234));
        assert_eq!(raw.metadata.frq, Some(567));
        assert_eq!(
            raw.exchange_forms,
            vec![
                ("过去式".into(), "abandoned".into()),
                ("现在分词".into(), "abandoning".into()),
                ("第三人称单数".into(), "abandons".into()),
            ]
        );

        let mut headered = DictMap::new();
        parse_csv_into(
            "Word,Translation,Phonetic,Definition,Collins,Oxford,Tags,BNC,FRQ,Exchange\nabandon,v. 放弃,əˈbændən,,4,true,ielts gre,1234,567,p:abandoned\n".as_bytes(),
            b',',
            false,
            &mut headered,
        )
        .unwrap();
        let raw = headered.get("abandon").unwrap();
        assert_eq!(raw.meanings, "v. 放弃");
        assert_eq!(raw.phonetic, "əˈbændən");
        assert_eq!(raw.metadata.collins, 4);
        assert!(raw.metadata.oxford);
        assert_eq!(raw.metadata.exam_tags, ["IELTS", "GRE"]);
        assert_eq!(
            raw.exchange_forms,
            vec![("过去式".into(), "abandoned".into())]
        );

        let mut compact = DictMap::new();
        parse_csv_into("hello,həˈləʊ,你好\n".as_bytes(), b',', false, &mut compact).unwrap();
        let raw = compact.get("hello").unwrap();
        assert!(raw.metadata.is_empty());
        assert!(raw.exchange_forms.is_empty());
        let embedded = Dictionary::embedded_default().unwrap();
        let built_in = embedded.entry("word").expect("embedded entry");
        assert!(built_in.metadata.is_none());
        assert!(built_in.exchange_forms.is_empty());
    }

    #[test]
    fn metadata_tags_merge_and_legacy_entries_omit_empty_metadata() {
        let mut meta = DictionaryMeta {
            collins: 4,
            oxford: true,
            bnc: Some(1000),
            frq: Some(200),
            ..Default::default()
        };
        meta.add_exam_tag("cet6");
        meta.add_exam_tag("CET6");
        meta.add_exam_tag("ky");
        assert_eq!(
            meta.display_tags(),
            [
                "牛津3000",
                "CET6",
                "考研",
                "柯林斯 ★★★★",
                "BNC 1000",
                "词频 200"
            ]
        );
        let mut other = DictionaryMeta {
            collins: 5,
            oxford: false,
            exam_tags: vec!["IELTS".into(), "CET6".into()],
            bnc: Some(9999),
            frq: None,
        };
        meta.merge_from(&other);
        assert_eq!(meta.collins, 4);
        assert_eq!(meta.bnc, Some(1000));
        assert_eq!(meta.frq, Some(200));
        assert_eq!(meta.exam_tags, ["CET6", "考研", "IELTS"]);
        other.collins = 0;
        meta.merge_from(&other);

        let mut forms = vec![("过去式".into(), "Abandoned".into())];
        push_unique_forms(
            &mut forms,
            vec![
                ("过去式".into(), "abandoned".into()),
                ("过去分词".into(), "abandoned".into()),
                ("现在分词".into(), "abandoning".into()),
            ],
        );
        assert_eq!(
            forms,
            vec![
                ("过去式".into(), "Abandoned".into()),
                ("现在分词".into(), "abandoning".into()),
            ]
        );

        let legacy = serde_json::json!({
            "headword": "legacy",
            "meanings": "n. 旧义项",
            "phonetic": "ˈleɡəsi"
        });
        let entry: DictionaryEntry = serde_json::from_value(legacy).unwrap();
        assert!(entry.metadata.is_empty());
        let serialized = serde_json::to_value(&entry).unwrap();
        assert!(serialized.get("metadata").is_none());

        let tagged = DictionaryEntry {
            headword: "legacy".into(),
            metadata: meta,
            ..Default::default()
        };
        let roundtrip: DictionaryEntry =
            serde_json::from_value(serde_json::to_value(&tagged).unwrap()).unwrap();
        assert_eq!(roundtrip.metadata, tagged.metadata);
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
