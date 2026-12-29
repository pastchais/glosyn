//! Build-time compiler for `assets/ecdict.csv.gz` -> `OUT_DIR/ecdict.bin` (`GLOSDICT v2`).

mod format;
mod terms;

use std::collections::BTreeMap;
use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::DeflateEncoder;

use format::{
    CANDIDATE_BUCKET_COUNT, EMBEDDED_CANDIDATE_LEN, EMBEDDED_HEADER_LEN, EMBEDDED_MAGIC,
    EMBEDDED_VERSION, MAX_DECOMPRESSED_BLOCK_BYTES, PAYLOAD_BLOCK_SIZE, letter_mask,
};
use terms::{is_reverse_headword, visit_reverse_terms};

const REVERSE_BLOCK_SIZE: usize = 128;

struct RawEntry {
    phonetic: String,
    meanings: String,
}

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

struct Candidate {
    entry_idx: u32,
    mask: u32,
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

fn compress_block(raw: &[u8]) -> Result<Vec<u8>, String> {
    if raw.len() > MAX_DECOMPRESSED_BLOCK_BYTES {
        return Err(format!(
            "词典压缩块原始体积超出运行时上限（{} > {} 字节）。",
            raw.len(),
            MAX_DECOMPRESSED_BLOCK_BYTES
        ));
    }
    let level = if std::env::var("PROFILE").as_deref() == Ok("release") {
        Compression::best()
    } else {
        Compression::fast()
    };
    let mut encoder = DeflateEncoder::new(Vec::new(), level);
    encoder
        .write_all(raw)
        .map_err(|error| format!("压缩词典数据块失败：{error}"))?;
    encoder
        .finish()
        .map_err(|error| format!("完成压缩词典数据块失败：{error}"))
}

pub fn compile(compressed: &[u8]) -> Result<Vec<u8>, String> {
    let entries = parse_entries(compressed)?;
    let count = entries.len();
    if count == 0 || count >= (1 << 24) {
        return Err(format!("词条数量超出二进制格式范围：{count}"));
    }

    let as_u32 = |value: usize| -> Result<u32, String> {
        u32::try_from(value).map_err(|_| format!("二进制词典超出 u32 偏移上限：{value}"))
    };
    let as_u16 = |value: usize, label: &str| -> Result<u16, String> {
        u16::try_from(value).map_err(|_| format!("词条字段超出 u16 长度上限：{label}"))
    };

    // Uncompressed contiguous keys + compact u32 offset table.
    let mut key_pool = Vec::new();
    let mut key_offs = Vec::with_capacity(count + 1);
    let mut keys: Vec<&str> = Vec::with_capacity(count);
    let mut ordered_entries: Vec<&RawEntry> = Vec::with_capacity(count);
    for (key, entry) in &entries {
        key_offs.push(as_u32(key_pool.len())?);
        key_pool.extend_from_slice(key.as_bytes());
        keys.push(key.as_str());
        ordered_entries.push(entry);
    }
    key_offs.push(as_u32(key_pool.len())?);

    // Block-compressed (phonetic, meanings) payload blocks.
    let payload_block_count = count.div_ceil(PAYLOAD_BLOCK_SIZE);
    let mut payload_offs = Vec::with_capacity(payload_block_count + 1);
    let mut payload_data = Vec::new();
    let mut block_raw = Vec::with_capacity(8192);
    for chunk in ordered_entries.chunks(PAYLOAD_BLOCK_SIZE) {
        block_raw.clear();
        for entry in chunk {
            push_u16(&mut block_raw, as_u16(entry.phonetic.len(), "phonetic")?);
            push_u16(&mut block_raw, as_u16(entry.meanings.len(), "meanings")?);
            block_raw.extend_from_slice(entry.phonetic.as_bytes());
            block_raw.extend_from_slice(entry.meanings.as_bytes());
        }
        payload_offs.push(as_u32(payload_data.len())?);
        let compressed_block = compress_block(&block_raw)?;
        payload_data.extend_from_slice(&compressed_block);
    }
    payload_offs.push(as_u32(payload_data.len())?);

    // Spelling candidates grouped by word length (3..=32), in sorted key order.
    let mut by_len: Vec<Vec<Candidate>> = (0..CANDIDATE_BUCKET_COUNT).map(|_| Vec::new()).collect();
    for (index, key) in keys.iter().enumerate() {
        if is_candidate_word(key) {
            by_len[key.len()].push(Candidate {
                entry_idx: index as u32,
                mask: letter_mask(key.as_bytes()),
            });
        }
    }
    let mut buckets = [0u32; CANDIDATE_BUCKET_COUNT];
    let mut candidates = Vec::new();
    for (len, bucket) in buckets.iter_mut().enumerate() {
        *bucket = candidates.len() as u32;
        if (3..=32).contains(&len) {
            candidates.extend(by_len[len].iter().map(|candidate| Candidate {
                entry_idx: candidate.entry_idx,
                mask: candidate.mask,
            }));
        }
    }
    let candidate_count = candidates.len();

    let mut reverse: BTreeMap<String, Vec<(u8, u32)>> = BTreeMap::new();
    for (index, key) in keys.iter().enumerate() {
        if !is_reverse_headword(key) {
            continue;
        }
        visit_reverse_terms(&ordered_entries[index].meanings, |term, rank| {
            reverse
                .entry(term.to_owned())
                .or_default()
                .push((rank, index as u32));
        });
    }
    let mut terms: Vec<(String, Vec<u32>)> = Vec::with_capacity(reverse.len());
    for (term, mut hits) in reverse {
        hits.sort_unstable_by(|(a_rank, a_idx), (b_rank, b_idx)| {
            let a = keys[*a_idx as usize];
            let b = keys[*b_idx as usize];
            (*a_rank, a.len(), a).cmp(&(*b_rank, b.len(), b))
        });
        hits.dedup_by(|a, b| a == b);
        let postings = hits
            .into_iter()
            .map(|(rank, entry_idx)| (u32::from(rank) << 24) | (entry_idx & 0x00FF_FFFF))
            .collect();
        terms.push((term, postings));
    }

    let rev_block_count = terms.len().div_ceil(REVERSE_BLOCK_SIZE);
    let mut rev_head_offs = Vec::with_capacity(rev_block_count + 1);
    let mut rev_head_pool = Vec::new();
    let mut rev_blk_offs = Vec::with_capacity(rev_block_count + 1);
    let mut rev_data = Vec::new();
    for chunk in terms.chunks(REVERSE_BLOCK_SIZE) {
        rev_head_offs.push(as_u32(rev_head_pool.len())?);
        rev_head_pool.extend_from_slice(chunk[0].0.as_bytes());
        block_raw.clear();
        for (term, postings) in chunk {
            push_u16(&mut block_raw, as_u16(term.len(), term)?);
            block_raw.extend_from_slice(term.as_bytes());
            push_u16(&mut block_raw, as_u16(postings.len(), term)?);
            for &posting in postings {
                push_u32(&mut block_raw, posting);
            }
        }
        rev_blk_offs.push(as_u32(rev_data.len())?);
        let compressed_block = compress_block(&block_raw)?;
        rev_data.extend_from_slice(&compressed_block);
    }
    rev_head_offs.push(as_u32(rev_head_pool.len())?);
    rev_blk_offs.push(as_u32(rev_data.len())?);

    // Sequential section layout.
    let key_offs_off = EMBEDDED_HEADER_LEN;
    let key_pool_off = key_offs_off + key_offs.len() * 4;
    let cand_buckets_off = key_pool_off + key_pool.len();
    let candidates_off = cand_buckets_off + CANDIDATE_BUCKET_COUNT * 4;
    let payload_offs_off = candidates_off + candidate_count * EMBEDDED_CANDIDATE_LEN;
    let payload_data_off = payload_offs_off + payload_offs.len() * 4;
    let rev_head_offs_off = payload_data_off + payload_data.len();
    let rev_blk_offs_off = rev_head_offs_off + rev_head_offs.len() * 4;
    let rev_head_pool_off = rev_blk_offs_off + rev_blk_offs.len() * 4;
    let rev_data_off = rev_head_pool_off + rev_head_pool.len();
    let total = rev_data_off + rev_data.len();

    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(EMBEDDED_MAGIC);
    push_u32(&mut out, EMBEDDED_VERSION);
    push_u32(&mut out, as_u32(count)?);
    push_u32(&mut out, as_u32(key_offs_off)?);
    push_u32(&mut out, as_u32(key_pool_off)?);
    push_u32(&mut out, as_u32(key_pool.len())?);
    push_u32(&mut out, as_u32(cand_buckets_off)?);
    push_u32(&mut out, as_u32(candidates_off)?);
    push_u32(&mut out, as_u32(candidate_count)?);
    push_u32(&mut out, as_u32(payload_offs_off)?);
    push_u32(&mut out, as_u32(payload_data_off)?);
    push_u32(&mut out, as_u32(rev_block_count)?);
    push_u32(&mut out, as_u32(rev_head_offs_off)?);
    push_u32(&mut out, as_u32(rev_blk_offs_off)?);
    push_u32(&mut out, as_u32(rev_data_off)?);
    debug_assert_eq!(out.len(), EMBEDDED_HEADER_LEN);

    for offset in key_offs {
        push_u32(&mut out, offset);
    }
    debug_assert_eq!(out.len(), key_pool_off);
    out.extend_from_slice(&key_pool);
    debug_assert_eq!(out.len(), cand_buckets_off);
    for bucket in buckets {
        push_u32(&mut out, bucket);
    }
    debug_assert_eq!(out.len(), candidates_off);
    for candidate in &candidates {
        push_u32(&mut out, candidate.entry_idx);
        push_u32(&mut out, candidate.mask);
    }
    debug_assert_eq!(out.len(), payload_offs_off);
    for offset in payload_offs {
        push_u32(&mut out, offset);
    }
    debug_assert_eq!(out.len(), payload_data_off);
    out.extend_from_slice(&payload_data);
    debug_assert_eq!(out.len(), rev_head_offs_off);
    for offset in rev_head_offs {
        push_u32(&mut out, offset);
    }
    debug_assert_eq!(out.len(), rev_blk_offs_off);
    for offset in rev_blk_offs {
        push_u32(&mut out, offset);
    }
    debug_assert_eq!(out.len(), rev_head_pool_off);
    out.extend_from_slice(&rev_head_pool);
    debug_assert_eq!(out.len(), rev_data_off);
    out.extend_from_slice(&rev_data);
    debug_assert_eq!(out.len(), total);
    Ok(out)
}
