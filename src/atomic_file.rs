//! Same-directory atomic writes for settings, history and exports.

use std::{fs, io::Write, path::Path, time::Duration};

pub(crate) fn write_text(
    path: &Path,
    content: &str,
    prefix: &str,
    label: &str,
) -> Result<(), String> {
    let mut bytes = content.as_bytes().to_vec();
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    write_bytes(path, &bytes, prefix, label)
}

pub(crate) fn write_bytes(
    path: &Path,
    bytes: &[u8],
    prefix: &str,
    label: &str,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建{label}目录失败: {e}"))?;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!("{prefix}-{}-{nanos}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("写入{label}失败: {e}"));
    }

    // Retry briefly in case cloud sync / antivirus momentarily locks the target file.
    let mut last_err = None;
    for delay_ms in [0_u64, 18, 45] {
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!(
        "保存{label}失败: {}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn text_writes_preserve_unicode_and_add_only_a_missing_final_newline(text in "(?s:.){0,500}") {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("nested/output.txt");
            write_text(&path, &text, "text", "文本").unwrap();
            let written = fs::read_to_string(&path).unwrap();
            if text.ends_with('\n') {
                prop_assert_eq!(&written, &text);
            } else {
                prop_assert_eq!(written.strip_suffix('\n'), Some(text.as_str()));
            }
            write_text(&path, &written, "text", "文本").unwrap();
            prop_assert_eq!(fs::read_to_string(&path).unwrap(), written);
        }

        #[test]
        fn locked_target_keeps_exact_bytes_and_can_retry_without_temp_files(
            old in proptest::collection::vec(any::<u8>(), 0..500),
            next in proptest::collection::vec(any::<u8>(), 0..500),
        ) {
            use std::os::windows::fs::OpenOptionsExt;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("data.bin");
            write_bytes(&path, &old, "data", "数据").unwrap();
            let locked = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
            prop_assert!(write_bytes(&path, &next, "data", "数据").is_err());
            prop_assert_eq!(fs::read(&path).unwrap(), old);
            prop_assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
            drop(locked);
            write_bytes(&path, &next, "data", "数据").unwrap();
            prop_assert_eq!(fs::read(&path).unwrap(), next);
            prop_assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }
}
