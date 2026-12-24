//! Build-time compiler for `assets/ecdict.csv.gz` -> `OUT_DIR/ecdict.bin`.
//!
//! Format (little-endian), matching the reader constants in
//! `src/translate/dictionary.rs`:
//!
//! Header (64 bytes):
//!   magic `GLOSDICT` | version u32 | entry_count u32 | entries_off u32
//!   pool_off u32 | pool_len u32 | cand_buckets_off u32 | candidates_off u32
//!   candidate_count u32 | reverse_terms_off u32 | reverse_term_count u32
//!   postings_off u32 | posting_count u32 | reserved u64
//!
//! Sections:
//!   entries:      entry_count * 20 bytes (`EntryMeta`)
//!   buckets:      34 * u32 (start offset per word length 0..=33)
//!   candidates:   candidate_count * 8 bytes (`{ entry_idx: u32, mask: u32 }`)
//!   reverse_terms:reverse_term_count * 16 bytes (`TermMeta`)
//!   postings:     posting_count * 4 bytes (`rank << 24 | entry_idx`)
//!   pool:         UTF-8 keys (sorted), phonetics, meanings, reverse terms

use std::collections::BTreeMap;
use std::io::Read;

use flate2::read::MultiGzDecoder;

pub const MAGIC: &[u8; 8] = b"GLOSDICT";
pub const VERSION: u32 = 1;
const HEADER_LEN: usize = 64;
const ENTRY_LEN: usize = 20;
const TERM_LEN: usize = 16;
const CANDIDATE_LEN: usize = 8;
const BUCKET_COUNT: usize = 34;
const REVERSE_POS: [&str; 7] = ["v.", "n.", "adj.", "adv.", "prep.", "conj.", "pron."];

struct RawEntry {
    phonetic: String,
    meanings: String,
}

fn normalize_pos_tag(raw: &str) -> String {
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

fn split_pos_line(line: &str) -> Option<(String, String)> {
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

fn clean_lookup_word(raw: &str) -> &str {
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

fn is_short_cjk_word_query(raw: &str) -> bool {
    let text = clean_lookup_word(raw);
    let count = text.chars().count();
    (1..=4).contains(&count)
        && !text.contains(char::is_whitespace)
        && text
            .chars()
            .all(|c| matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF))
}

/// Parse the embedded CSV with the exact same rules as `dictionary.rs`'s
/// runtime `parse_csv_into` (first occurrence wins, header detection,
/// `\n`/`\r` unescaping, ASCII-lowercase keys).
fn parse_entries(bytes: &[u8]) -> Result<BTreeMap<String, RawEntry>, String> {
    let mut decoder = MultiGzDecoder::new(bytes);
    let mut csv_data = Vec::new();
    decoder
        .read_to_end(&mut csv_data)
        .map_err(|error| format!("gzip 解压失败：{error}"))?;

    let mut reader = csv::ReaderBuilder::new()
        .delimiter(b',')
        .has_headers(false)
        .comment(Some(b'#'))
        .flexible(true)
        .from_reader(csv_data.as_slice());
    let mut entries: BTreeMap<String, RawEntry> = BTreeMap::new();
    let mut translation_column = None;
    let mut first_record = true;
    for record in reader.records() {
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
        let key = word.to_ascii_lowercase();
        entries.entry(key).or_insert_with(|| RawEntry {
            phonetic: raw_phonetic.to_string(),
            meanings: raw_meanings.replace("\\n", "\n").replace("\\r", ""),
        });
    }
    Ok(entries)
}

struct EntryMeta {
    key_off: u32,
    key_len: u16,
    phon_off: u32,
    phon_len: u16,
    mean_off: u32,
    mean_len: u16,
}

struct Candidate {
    entry_idx: u32,
    mask: u32,
}

fn letter_mask(word: &str) -> u32 {
    word.bytes()
        .filter(|byte| byte.is_ascii_alphabetic())
        .fold(0u32, |mask, byte| {
            mask | (1u32 << (byte.to_ascii_lowercase() - b'a'))
        })
}

fn is_candidate_word(word: &str) -> bool {
    (3..=32).contains(&word.len()) && word.bytes().all(|byte| byte.is_ascii_alphabetic())
}

fn push_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_u16(buf: &mut Vec<u8>, value: u16) {
    buf.extend_from_slice(&value.to_le_bytes());
}

pub fn compile(compressed: &[u8]) -> Result<Vec<u8>, String> {
    let entries = parse_entries(compressed)?;
    let count = entries.len();
    if count == 0 || count >= (1 << 24) {
        return Err(format!("词条数量超出二进制格式范围：{count}"));
    }

    // Pool: keys, phonetics, meanings, reverse terms.
    let mut key_pool = Vec::new();
    let mut phon_pool = Vec::new();
    let mut mean_pool = Vec::new();
    let mut metas = Vec::with_capacity(count);
    let mut keys: Vec<&str> = Vec::with_capacity(count);
    for (key, entry) in &entries {
        if key.len() > u16::MAX as usize
            || entry.phonetic.len() > u16::MAX as usize
            || entry.meanings.len() > u16::MAX as usize
        {
            return Err(format!("词条字段超出 u16 长度上限：{key}"));
        }
        let key_off = key_pool.len() as u32;
        key_pool.extend_from_slice(key.as_bytes());
        let phon_off = phon_pool.len() as u32;
        phon_pool.extend_from_slice(entry.phonetic.as_bytes());
        let mean_off = mean_pool.len() as u32;
        mean_pool.extend_from_slice(entry.meanings.as_bytes());
        metas.push(EntryMeta {
            key_off,
            key_len: key.len() as u16,
            phon_off,
            phon_len: entry.phonetic.len() as u16,
            mean_off,
            mean_len: entry.meanings.len() as u16,
        });
        keys.push(key.as_str());
    }

    // Spelling candidates grouped by word length (3..=32), in sorted key order.
    let mut by_len: Vec<Vec<Candidate>> = (0..BUCKET_COUNT).map(|_| Vec::new()).collect();
    for (index, key) in keys.iter().enumerate() {
        if is_candidate_word(key) {
            by_len[key.len()].push(Candidate {
                entry_idx: index as u32,
                mask: letter_mask(key),
            });
        }
    }
    let mut buckets = [0u32; BUCKET_COUNT];
    let mut candidates = Vec::new();
    for len in 0..BUCKET_COUNT {
        buckets[len] = candidates.len() as u32;
        if (3..=32).contains(&len) {
            candidates.extend(by_len[len].iter().map(|candidate| Candidate {
                entry_idx: candidate.entry_idx,
                mask: candidate.mask,
            }));
        }
    }
    let candidate_count = candidates.len();

    // CJK reverse index: exact clone of `build_gloss_index` rules.
    let mut reverse: BTreeMap<String, Vec<(u8, u32)>> = BTreeMap::new();
    for (index, key) in keys.iter().enumerate() {
        if key.len() < 2 || key.len() > 18 || key.contains([' ', '-', '\'']) {
            continue;
        }
        let entry = &entries[*key];
        for line in entry.meanings.lines() {
            let Some((pos, rest)) = split_pos_line(line) else {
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
                    reverse
                        .entry(term.to_owned())
                        .or_default()
                        .push((rank as u8, index as u32));
                }
            }
        }
    }
    let keys_ref: Vec<&str> = keys.clone();
    let mut postings: Vec<u32> = Vec::new();
    let mut terms: Vec<(String, u32, u32)> = Vec::with_capacity(reverse.len());
    for (term, mut hits) in reverse {
        hits.sort_unstable_by(|(a_rank, a_idx), (b_rank, b_idx)| {
            let a = keys_ref[*a_idx as usize];
            let b = keys_ref[*b_idx as usize];
            (*a_rank, a.len(), a).cmp(&(*b_rank, b.len(), b))
        });
        hits.dedup_by(|a, b| a == b);
        let start = postings.len() as u32;
        for (rank, entry_idx) in &hits {
            postings.push(((u32::from(*rank)) << 24) | (*entry_idx & 0x00FF_FFFF));
        }
        terms.push((term, start, hits.len() as u32));
    }
    let posting_count = postings.len();
    let term_count = terms.len();

    // Layout.
    let entries_off = HEADER_LEN;
    let cand_buckets_off = entries_off + count * ENTRY_LEN;
    let candidates_off = cand_buckets_off + BUCKET_COUNT * 4;
    let reverse_terms_off = candidates_off + candidate_count * CANDIDATE_LEN;
    let postings_off = reverse_terms_off + term_count * TERM_LEN;
    let pool_off = postings_off + posting_count * 4;
    let term_pool_len: usize = terms.iter().map(|(term, ..)| term.len()).sum();
    let pool_len = key_pool.len() + phon_pool.len() + mean_pool.len() + term_pool_len;
    let total = pool_off + pool_len;
    let as_u32 = |value: usize| -> Result<u32, String> {
        u32::try_from(value).map_err(|_| format!("二进制词典超出 u32 偏移上限：{value}"))
    };

    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(MAGIC);
    push_u32(&mut out, VERSION);
    push_u32(&mut out, as_u32(count)?);
    push_u32(&mut out, as_u32(entries_off)?);
    push_u32(&mut out, as_u32(pool_off)?);
    push_u32(&mut out, as_u32(pool_len)?);
    push_u32(&mut out, as_u32(cand_buckets_off)?);
    push_u32(&mut out, as_u32(candidates_off)?);
    push_u32(&mut out, as_u32(candidate_count)?);
    push_u32(&mut out, as_u32(reverse_terms_off)?);
    push_u32(&mut out, as_u32(term_count)?);
    push_u32(&mut out, as_u32(postings_off)?);
    push_u32(&mut out, as_u32(posting_count)?);
    out.extend_from_slice(&[0u8; 8]);
    debug_assert_eq!(out.len(), HEADER_LEN);

    let phon_base = pool_off + key_pool.len();
    let mean_base = phon_base + phon_pool.len();
    let term_base = mean_base + mean_pool.len();
    for meta in &metas {
        push_u32(&mut out, as_u32(pool_off + meta.key_off as usize)?);
        push_u32(&mut out, as_u32(phon_base + meta.phon_off as usize)?);
        push_u32(&mut out, as_u32(mean_base + meta.mean_off as usize)?);
        push_u16(&mut out, meta.key_len);
        push_u16(&mut out, meta.phon_len);
        push_u16(&mut out, meta.mean_len);
        push_u16(&mut out, 0);
    }
    debug_assert_eq!(out.len(), cand_buckets_off);
    for bucket in buckets {
        push_u32(&mut out, bucket);
    }
    debug_assert_eq!(out.len(), candidates_off);
    for candidate in &candidates {
        push_u32(&mut out, candidate.entry_idx);
        push_u32(&mut out, candidate.mask);
    }
    debug_assert_eq!(out.len(), reverse_terms_off);
    let mut term_cursor = term_base;
    for (term, start, count) in &terms {
        push_u32(&mut out, as_u32(term_cursor)?);
        push_u32(&mut out, as_u32(term.len())?);
        push_u32(&mut out, *start);
        push_u32(&mut out, *count);
        term_cursor += term.len();
    }
    debug_assert_eq!(out.len(), postings_off);
    for posting in &postings {
        push_u32(&mut out, *posting);
    }
    debug_assert_eq!(out.len(), pool_off);
    out.extend_from_slice(&key_pool);
    out.extend_from_slice(&phon_pool);
    out.extend_from_slice(&mean_pool);
    for (term, ..) in &terms {
        out.extend_from_slice(term.as_bytes());
    }
    debug_assert_eq!(out.len(), total);
    Ok(out)
}
