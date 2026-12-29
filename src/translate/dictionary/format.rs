//! `GLOSDICT v2` (little-endian).
//!
//! Header (64 bytes):
//!   [0..8]   magic `GLOSDICT`
//!   [8..12]  version u32 (= 2)
//!   [12..16] entry_count u32
//!   [16..20] key_offs_off u32        // (entry_count + 1) * u32, relative to key_pool_off
//!   [20..24] key_pool_off u32        // contiguous sorted UTF-8 keys (uncompressed)
//!   [24..28] key_pool_len u32
//!   [28..32] cand_buckets_off u32    // 34 * u32
//!   [32..36] candidates_off u32      // candidate_count * 8B ({ entry_idx: u32, mask: u32 })
//!   [36..40] candidate_count u32
//!   [40..44] payload_offs_off u32    // (payload_block_count + 1) * u32, relative to payload_data_off
//!   [44..48] payload_data_off u32    // raw deflate blocks of 128 (phonetic, meanings) payloads
//!   [48..52] rev_block_count u32     // number of 128-term CJK reverse blocks
//!   [52..56] rev_head_offs_off u32   // (rev_block_count + 1) * u32, relative to rev_head_pool_off
//!   [56..60] rev_blk_offs_off u32    // (rev_block_count + 1) * u32, relative to rev_data_off
//!   [60..64] rev_data_off u32        // raw deflate blocks of 128 CJK reverse terms + postings
//!
//! Section order:
//!   Header -> key_offs -> key_pool -> cand_buckets -> candidates ->
//!   payload_offs -> payload_data -> rev_head_offs -> rev_blk_offs ->
//!   rev_head_pool -> rev_data

pub(super) const EMBEDDED_MAGIC: &[u8; 8] = b"GLOSDICT";
pub(super) const EMBEDDED_VERSION: u32 = 2;
pub(super) const EMBEDDED_HEADER_LEN: usize = 64;
pub(super) const EMBEDDED_CANDIDATE_LEN: usize = 8;
pub(super) const CANDIDATE_BUCKET_COUNT: usize = 34;
pub(super) const PAYLOAD_BLOCK_SIZE: usize = 128;
pub(super) const MAX_DECOMPRESSED_BLOCK_BYTES: usize = 512 * 1024;

pub(super) fn letter_mask(word: &[u8]) -> u32 {
    word.iter()
        .filter(|byte| byte.is_ascii_alphabetic())
        .fold(0u32, |mask, byte| {
            mask | (1u32 << (byte.to_ascii_lowercase() - b'a'))
        })
}
