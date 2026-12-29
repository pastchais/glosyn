use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "src/translate/dictionary/columns.rs"]
mod columns;
#[path = "src/translate/dictionary/compiler.rs"]
mod compiler;
#[path = "src/translate/dictionary/format.rs"]
mod format;
#[path = "src/translate/dictionary/terms.rs"]
mod terms;

fn compile_ecdict() {
    println!("cargo:rerun-if-changed=src/translate/dictionary");
    println!("cargo:rerun-if-changed=assets/ecdict.csv.gz");
    let out_dir = std::env::var("OUT_DIR").expect("Cargo 未设置 OUT_DIR");
    let compressed = std::fs::read("assets/ecdict.csv.gz")
        .expect("读取 assets/ecdict.csv.gz 失败，无法生成离线词典二进制包");
    let binary = compiler::compile(&compressed).expect("预编译离线词典失败");
    std::fs::write(Path::new(&out_dir).join("ecdict.bin"), binary)
        .expect("写入 OUT_DIR/ecdict.bin 失败");
}

fn cmd_line(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn find_windows_rc() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits_root = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = std::fs::read_dir(kits_root).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    for dir in versions.into_iter().rev() {
        let candidate = dir.join("x64").join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Embed `assets/icon.ico` as a native multi-resolution `.ico` PE resource so
/// Windows Explorer, Task Manager, and Startup Apps display the Glosyn icon.
fn try_embed_windows_icon() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    let Ok(ico) = std::fs::read("assets/icon.ico") else {
        return;
    };
    if !ico.starts_with(&[0, 0, 1, 0]) {
        return;
    }
    let Some(rc_bin) = find_windows_rc() else {
        return;
    };

    let out_path = Path::new(&out_dir);
    let ico_path = out_path.join("glosyn.ico");
    let rc_path = out_path.join("glosyn.rc");
    let res_path = out_path.join("glosyn.res");

    if std::fs::write(&ico_path, &ico).is_err() {
        return;
    }
    let escaped_ico = ico_path.display().to_string().replace('\\', "\\\\");
    let rc_content = format!("1 ICON \"{escaped_ico}\"\r\n");
    if std::fs::write(&rc_path, rc_content).is_err() {
        return;
    }

    let status = Command::new(rc_bin)
        .args([
            "/nologo",
            "/fo",
            &res_path.display().to_string(),
            &rc_path.display().to_string(),
        ])
        .status();
    if status.is_ok_and(|s| s.success()) && res_path.is_file() {
        println!("cargo:rustc-link-arg-bins={}", res_path.display());
    }
}

fn main() {
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs/heads");
    println!("cargo:rerun-if-changed=.git/packed-refs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-env-changed=GLOSYN_UPDATE_PUBLIC_KEY");

    compile_ecdict();

    let git_hash =
        cmd_line("git", &["rev-parse", "--short=7", "HEAD"]).unwrap_or_else(|| "local".into());
    let rustc_ver = cmd_line("rustc", &["--version"])
        .and_then(|s| s.split_whitespace().nth(1).map(|v| format!("rustc {v}")))
        .unwrap_or_else(|| "rustc".into());

    println!("cargo:rustc-env=GLOSYN_GIT_HASH={git_hash}");
    println!("cargo:rustc-env=GLOSYN_RUSTC_VER={rustc_ver}");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        for library in ["d3d11", "dcomp", "dwrite", "dxgi"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{library}.dll");
        }
        if std::env::var("OPT_LEVEL").as_deref() == Ok("0") {
            println!("cargo:rustc-link-arg-bins=/STACK:4194304");
        }
    }

    try_embed_windows_icon();
}
