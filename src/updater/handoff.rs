//! The installed helper can replace only its own image with a newer official release.
//! The original process keeps the instance lock and launches the replacement at its own privilege level.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, OpenFileMappingW, PAGE_READONLY,
    UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, GetExitCodeProcess, INFINITE, OpenEventW,
    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{GUID, PCWSTR, w};

use super::{
    MAX_ZIP_BYTES, ReleaseInfo, build_tag_release_from_mirrors, current_version,
    extract_executable_bytes, http_client, install_verified, is_newer_version, parse_release_json,
    release_executable_hash,
};

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

fn native(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

struct Signals {
    ready: OwnedHandle,
    commit: OwnedHandle,
    cancel: OwnedHandle,
}

impl Signals {
    fn connect(id: &str, create: bool) -> Result<Self, String> {
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("更新会话无效".into());
        }
        let event = |suffix| {
            let name = wide(OsStr::new(&format!("Local\\GlosynUpdate-{id}-{suffix}")));
            let handle = unsafe {
                if create {
                    CreateEventW(None, true, false, PCWSTR(name.as_ptr()))
                } else {
                    OpenEventW(
                        EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
                        false,
                        PCWSTR(name.as_ptr()),
                    )
                }
            }
            .map_err(|e| format!("打开更新会话失败：{e}"))?;
            Ok::<_, String>(unsafe { OwnedHandle::from_raw_handle(handle.0) })
        };
        Ok(Self {
            ready: event("ready")?,
            commit: event("commit")?,
            cancel: event("cancel")?,
        })
    }

    fn await_launch(&self) -> Result<(), String> {
        unsafe { SetEvent(native(&self.ready)) }.map_err(|e| e.to_string())?;
        let wait = unsafe {
            WaitForMultipleObjects(&[native(&self.cancel), native(&self.commit)], false, 60_000)
        };
        if wait.0 == WAIT_OBJECT_0.0 + 1 {
            Ok(())
        } else {
            Err("新版启动未确认，正在恢复旧版。".into())
        }
    }
}

fn valid_tag(tag: &str) -> bool {
    tag.len() <= 128
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        && is_newer_version(current_version(), tag)
}

// The unelevated process opens the archive. The helper receives only this bounded, read-only section.
fn share_archive(id: &str, path: &Path) -> Result<(OwnedHandle, usize), String> {
    let archive = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = archive.metadata().map_err(|e| e.to_string())?.len();
    if !(1..=MAX_ZIP_BYTES as u64).contains(&len) {
        return Err("暂存更新包大小无效".into());
    }
    let name = wide(OsStr::new(&format!("Local\\GlosynArchive-{id}")));
    let mapping = unsafe {
        CreateFileMappingW(
            HANDLE(archive.as_raw_handle()),
            None,
            PAGE_READONLY,
            0,
            0,
            PCWSTR(name.as_ptr()),
        )
    }
    .map_err(|e| e.to_string())?;
    Ok((
        unsafe { OwnedHandle::from_raw_handle(mapping.0) },
        len as usize,
    ))
}

fn read_shared_archive(id: &str, len: usize) -> Result<Vec<u8>, String> {
    if !(1..=MAX_ZIP_BYTES).contains(&len) {
        return Err("暂存更新包大小无效".into());
    }
    let name = wide(OsStr::new(&format!("Local\\GlosynArchive-{id}")));
    let handle = unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())) }
        .map_err(|e| e.to_string())?;
    let mapping = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    let view = unsafe { MapViewOfFile(native(&mapping), FILE_MAP_READ, 0, 0, len) };
    if view.Value.is_null() {
        return Err("无法映射暂存更新包".into());
    }
    let bytes = unsafe { std::slice::from_raw_parts(view.Value.cast::<u8>(), len) }.to_vec();
    unsafe { UnmapViewOfFile(view) }.map_err(|e| e.to_string())?;
    Ok(bytes)
}

pub(super) fn install_elevated(
    exe: &Path,
    tag: &str,
    archive: &Path,
    launch: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if !valid_tag(tag) {
        return Err("发布版本标签无效".into());
    }
    let id = format!("{:032x}", GUID::new().map_err(|e| e.to_string())?.to_u128());
    let signals = Signals::connect(&id, true)?;
    let (_mapping, len) = share_archive(&id, archive)?;
    let args = OsString::from(format!("--install-update {id} {tag} {len}"));
    let (file, args) = (wide(exe.as_os_str()), wide(&args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| format!("未能启动管理员更新程序：{e}"))?;
    if info.hProcess.is_invalid() {
        return Err("无法取得更新程序句柄".into());
    }
    let helper = unsafe { OwnedHandle::from_raw_handle(info.hProcess.0) };
    let ready = unsafe {
        WaitForMultipleObjects(&[native(&helper), native(&signals.ready)], false, INFINITE)
    };
    let mut launched = Ok(());
    if ready.0 == WAIT_OBJECT_0.0 + 1 {
        launched = launch();
        let reply = if launched.is_ok() {
            &signals.commit
        } else {
            &signals.cancel
        };
        unsafe { SetEvent(native(reply)) }.map_err(|e| e.to_string())?;
    } else if ready != WAIT_OBJECT_0 {
        return Err("等待安装程序失败".into());
    }
    if unsafe { WaitForSingleObject(native(&helper), INFINITE) } != WAIT_OBJECT_0 {
        return Err("读取安装程序状态失败".into());
    }
    let mut code = 0;
    unsafe { GetExitCodeProcess(native(&helper), &mut code) }.map_err(|e| e.to_string())?;
    match code {
        0 if ready.0 == WAIT_OBJECT_0.0 + 1 => launched,
        2 => Err("管理员更新程序无法确认更新会话。".into()),
        3 => Err("管理员更新程序未能验证 GitHub 发布清单或暂存包。".into()),
        _ => Err(format!(
            "安装未完成，请检查安装目录中的当前程序及 .old 备份。{}",
            launched.err().unwrap_or_default()
        )),
    }
}

async fn official_release(
    tag: &str,
    client: &reqwest::Client,
    mirror: &str,
) -> Result<ReleaseInfo, String> {
    let url = format!("https://api.github.com/repos/pastchais/glosyn/releases/tags/{tag}");
    if let Ok(resp) = client.get(url).send().await
        && let Ok(ok_resp) = resp.error_for_status()
        && let Ok(json) = ok_resp.json().await
        && let Some(info) = parse_release_json(&json).filter(|info| info.tag == tag)
    {
        return Ok(info);
    }
    if mirror
        .trim()
        .eq_ignore_ascii_case(crate::config::UPDATE_MIRROR_DIRECT)
    {
        return Err("找不到对应的正式发布记录".into());
    }
    build_tag_release_from_mirrors(tag, mirror).await
}

pub fn run_install_helper(mut args: impl Iterator<Item = OsString>) -> i32 {
    let (Some(id), Some(tag), Some(len), None) =
        (args.next(), args.next(), args.next(), args.next())
    else {
        return 2;
    };
    let (Some(id), Some(tag)) = (id.to_str(), tag.to_str()) else {
        return 2;
    };
    if !valid_tag(tag) {
        return 2;
    }
    let Ok(signals) = Signals::connect(id, false) else {
        return 2;
    };
    let Ok(current) = std::env::current_exe() else {
        return 2;
    };
    let Some(len) = len.to_str().and_then(|s| s.parse().ok()) else {
        return 2;
    };
    let Ok(payload) = read_shared_archive(id, len) else {
        return 3;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 3;
    };
    let mirror = crate::config::load().update.mirror;
    let digest = runtime.block_on(async {
        let client = http_client(12)?;
        let release = official_release(tag, &client, &mirror).await?;
        release_executable_hash(&client, &release, &mirror, &payload).await
    });
    let Ok(digest) = digest else { return 3 };
    let Ok(bytes) = extract_executable_bytes(&payload) else {
        return 3;
    };
    if install_verified(&current, &bytes, &digest, || signals.await_launch()).is_err() {
        return 4;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_handoff_shares_read_only_bytes_and_requires_launch_confirmation() {
        use std::io::Write;
        for commit in [false, true] {
            let id = format!("{:032x}", GUID::new().unwrap().to_u128());
            let signals = Signals::connect(&id, true).unwrap();
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(b"portable archive").unwrap();
            let (_mapping, size) = share_archive(&id, file.path()).unwrap();
            let helper = std::thread::spawn(move || {
                assert_eq!(read_shared_archive(&id, size).unwrap(), b"portable archive");
                Signals::connect(&id, false).unwrap().await_launch()
            });
            assert_eq!(
                unsafe { WaitForSingleObject(native(&signals.ready), 5000) },
                WAIT_OBJECT_0
            );
            let answer = if commit {
                &signals.commit
            } else {
                &signals.cancel
            };
            unsafe { SetEvent(native(answer)).unwrap() };
            assert_eq!(helper.join().unwrap().is_ok(), commit);
        }
    }
}
