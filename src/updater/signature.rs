//! Offline Ed25519 verification for signed `SHA256SUMS.txt` manifests.
//!
//! Format of a signed `SHA256SUMS.txt`:
//! ```text
//! # glosyn-release: v0.2.10
//! <sha256>  Glosyn-v0.2.10-windows-x64.zip
//! <sha256>  glosyn.exe
//! ```
//!
//! The `# glosyn-release: <tag>` comment binds the manifest to a specific release tag
//! (preventing replay/downgrade attacks) while being ignored by older clients' two-token
//! checksum parser.

use base64::Engine;
use ring::signature::{ED25519, UnparsedPublicKey};

pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_SIG_BYTES: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedManifest {
    pub sums: Vec<u8>,
    pub sig: Vec<u8>,
}

/// Optional 32-byte Ed25519 public key configured at build time via `GLOSYN_UPDATE_PUBLIC_KEY`.
pub fn builtin_public_key() -> Option<[u8; 32]> {
    option_env!("GLOSYN_UPDATE_PUBLIC_KEY").and_then(decode_public_key_hex)
}

pub fn decode_public_key_hex(raw: &str) -> Option<[u8; 32]> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = hex::decode(trimmed).ok()?;
    bytes.try_into().ok()
}

pub fn decode_signature(raw: &[u8]) -> Option<[u8; 64]> {
    if raw.len() == 64 {
        return raw.try_into().ok();
    }
    let text = std::str::from_utf8(raw).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    if text.len() == 128 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes = hex::decode(text).ok()?;
        return bytes.try_into().ok();
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(text)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(text))
        .ok()?;
    decoded.try_into().ok()
}

pub fn extract_manifest_tag(sums_text: &str) -> Option<&str> {
    let mut found = None;
    for line in sums_text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('#') else {
            continue;
        };
        let Some(tag) = rest.trim_start().strip_prefix("glosyn-release:") else {
            continue;
        };
        let tag = tag.trim();
        if tag.is_empty() || found.is_some() {
            return None;
        }
        found = Some(tag);
    }
    found
}

pub fn verify_signed_sums(
    sums_bytes: &[u8],
    sig_bytes: &[u8],
    expected_tag: &str,
    public_key: &[u8; 32],
) -> Result<String, String> {
    if !(1..=MAX_MANIFEST_BYTES).contains(&sums_bytes.len()) {
        return Err("签名校验清单体积无效。".into());
    }
    if !(1..=MAX_SIG_BYTES).contains(&sig_bytes.len()) {
        return Err("签名文件体积无效。".into());
    }
    let sig = decode_signature(sig_bytes).ok_or("签名文件格式无效。")?;
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(sums_bytes, &sig)
        .map_err(|_| "发布清单 Ed25519 签名校验失败。".to_owned())?;
    let text =
        std::str::from_utf8(sums_bytes).map_err(|_| "签名清单不是有效 UTF-8 文本。".to_owned())?;
    let tag = extract_manifest_tag(text).ok_or("签名清单缺少有效的版本绑定标记。")?;
    if tag != expected_tag.trim() {
        return Err(format!(
            "签名清单版本不匹配（清单 {tag}，目标 {expected_tag}）。"
        ));
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn test_keypair() -> (Ed25519KeyPair, [u8; 32]) {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pk: [u8; 32] = pair.public_key().as_ref().try_into().unwrap();
        (pair, pk)
    }

    #[test]
    fn verifies_signed_manifest_in_hex_base64_and_raw_formats() {
        let (pair, pk) = test_keypair();
        let manifest = b"# glosyn-release: v0.2.10\n\
            0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  Glosyn-v0.2.10-windows-x64.zip\n\
            fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210  glosyn.exe\n";
        let sig = pair.sign(manifest);
        let raw_sig = sig.as_ref();
        let hex_sig = format!("{}\n", hex::encode(raw_sig));
        let b64_sig = format!(
            "{}\n",
            base64::engine::general_purpose::STANDARD.encode(raw_sig)
        );

        for encoded in [raw_sig, hex_sig.as_bytes(), b64_sig.as_bytes()] {
            let verified = verify_signed_sums(manifest, encoded, "v0.2.10", &pk).unwrap();
            assert!(verified.contains("Glosyn-v0.2.10-windows-x64.zip"));
        }

        // Rejects tag replay / downgrade attack
        assert!(verify_signed_sums(manifest, hex_sig.as_bytes(), "v0.2.11", &pk).is_err());

        // Rejects tampered content
        let mut tampered = manifest.to_vec();
        tampered[30] = b'f';
        assert!(verify_signed_sums(&tampered, hex_sig.as_bytes(), "v0.2.10", &pk).is_err());

        // Rejects wrong public key
        let (_, other_pk) = test_keypair();
        assert!(verify_signed_sums(manifest, hex_sig.as_bytes(), "v0.2.10", &other_pk).is_err());

        // Public key hex helper round-trip
        let pk_hex = hex::encode(pk);
        assert_eq!(decode_public_key_hex(&pk_hex), Some(pk));
        assert!(decode_public_key_hex("not-hex").is_none());
    }

    #[test]
    fn rejects_manifest_without_unique_release_tag_binding() {
        let (pair, pk) = test_keypair();
        let missing_tag =
            b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  glosyn.exe\n";
        let sig = pair.sign(missing_tag);
        assert!(verify_signed_sums(missing_tag, sig.as_ref(), "v0.2.10", &pk).is_err());

        let duplicate_tag = b"# glosyn-release: v0.2.10\n# glosyn-release: v0.2.10\n\
            0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  glosyn.exe\n";
        let sig2 = pair.sign(duplicate_tag);
        assert!(verify_signed_sums(duplicate_tag, sig2.as_ref(), "v0.2.10", &pk).is_err());
    }
}
