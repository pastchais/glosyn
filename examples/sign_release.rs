//! Standalone release signing helper (not compiled into `glosyn.exe`).
//!
//! Uses `ring`'s Ed25519 implementation directly so signing and verification
//! match across every platform without depending on external OpenSSL versions.

use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};

fn encode_pem(der: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = String::from("-----BEGIN PRIVATE KEY-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ascii"));
        out.push('\n');
    }
    out.push_str("-----END PRIVATE KEY-----\n");
    out
}

fn decode_pem_or_der(raw: &[u8]) -> Result<Vec<u8>, String> {
    let Ok(text) = std::str::from_utf8(raw) else {
        return Ok(raw.to_vec());
    };
    let trimmed = text.trim();
    if trimmed.contains("-----BEGIN") {
        let b64: String = trimmed
            .lines()
            .filter(|line| !line.trim_start().starts_with("-----"))
            .map(str::trim)
            .collect();
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("无法解码 PEM 密钥：{e}"))
    } else if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        hex::decode(trimmed).map_err(|e| format!("无法解码十六进制私钥：{e}"))
    } else {
        base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .map_err(|e| format!("无法解码密钥内容：{e}"))
    }
}

fn load_keypair(path: &Path) -> Result<Ed25519KeyPair, String> {
    let raw = fs::read(path).map_err(|e| format!("读取私钥失败（{}）：{e}", path.display()))?;
    let bytes = decode_pem_or_der(&raw)?;
    if bytes.len() == 32 {
        return Ed25519KeyPair::from_seed_unchecked(&bytes)
            .map_err(|_| "无效的 32 字节 Ed25519 私钥种子".into());
    }
    Ed25519KeyPair::from_pkcs8_maybe_unchecked(&bytes)
        .map_err(|_| "无效的 Ed25519 PKCS#8 私钥".into())
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, out_path] if cmd == "generate" => {
            let path = Path::new(out_path);
            if path.exists() {
                return Err(format!("目标私钥文件已存在：{}", path.display()));
            }
            let rng = SystemRandom::new();
            let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
                .map_err(|_| "生成 Ed25519 私钥失败".to_owned())?;
            let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
                .map_err(|_| "解析新生成 Ed25519 私钥失败".to_owned())?;
            fs::write(path, encode_pem(pkcs8.as_ref()))
                .map_err(|e| format!("写入私钥文件失败：{e}"))?;
            let pub_hex = hex::encode(pair.public_key().as_ref());
            println!("已生成 Ed25519 发布私钥：{}（请妥善保管，切勿提交到仓库）", path.display());
            println!("对应 32 字节公钥（GLOSYN_UPDATE_PUBLIC_KEY）：{pub_hex}");
            println!("请将私钥全文写入 GitHub Actions Secret：GLOSYN_RELEASE_SIGNING_KEY");
            Ok(())
        }
        [cmd, key_path] if cmd == "pubkey" => {
            let pair = load_keypair(Path::new(key_path))?;
            println!("{}", hex::encode(pair.public_key().as_ref()));
            Ok(())
        }
        [cmd, key_path, input_path, sig_path] if cmd == "sign" => {
            let pair = load_keypair(Path::new(key_path))?;
            let data = fs::read(input_path)
                .map_err(|e| format!("读取待签名文件失败（{input_path}）：{e}"))?;
            let sig = pair.sign(&data);
            UnparsedPublicKey::new(&ED25519, pair.public_key().as_ref())
                .verify(&data, sig.as_ref())
                .map_err(|_| "签名自检失败".to_owned())?;
            let sig_hex = format!("{}\n", hex::encode(sig.as_ref()));
            fs::write(sig_path, sig_hex)
                .map_err(|e| format!("写入签名文件失败（{sig_path}）：{e}"))?;
            Ok(())
        }
        _ => Err(
            "用法：sign_release <generate <out.pem> | pubkey <key.pem> | sign <key.pem> <manifest> <out.sig>>"
                .into(),
        ),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}
