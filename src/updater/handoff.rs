//! The installed helper can replace only its own image with a newer official release.
//! The original process keeps the instance lock and launches the replacement at its own privilege level.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;

use windows::Win32::Foundation::{
    DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, OpenFileMappingW, PAGE_READONLY,
    UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcess,
    PROCESS_DUP_HANDLE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
    WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{GUID, PCWSTR, PWSTR, w};

use super::{
    MAX_ZIP_BYTES, ReleaseInfo, current_version, extract_executable_bytes, github_client,
    install_verified, is_newer_version, parse_release_json, release_from_official_sums,
    release_hashes, verified_hash,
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
    fn new() -> Result<Self, String> {
        let event = || {
            let handle =
                unsafe { CreateEventW(None, true, false, None) }.map_err(|e| e.to_string())?;
            Ok::<_, String>(unsafe { OwnedHandle::from_raw_handle(handle.0) })
        };
        Ok(Self {
            ready: event()?,
            commit: event()?,
            cancel: event()?,
        })
    }

    fn handles(&self) -> [usize; 3] {
        [&self.ready, &self.commit, &self.cancel].map(|h| h.as_raw_handle() as usize)
    }

    fn from_parent(pid: u32, handles: [usize; 3], executable: &Path) -> Result<Self, String> {
        use std::os::windows::ffi::OsStringExt;
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE,
                false,
                pid,
            )
        }
        .map_err(|e| e.to_string())?;
        let parent = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        let mut path = vec![0u16; 32768];
        let mut len = path.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                native(&parent),
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut len,
            )
        }
        .map_err(|e| e.to_string())?;
        let image = OsString::from_wide(&path[..len as usize]);
        if std::fs::canonicalize(image).map_err(|e| e.to_string())?
            != executable.canonicalize().map_err(|e| e.to_string())?
        {
            return Err("更新发起进程不匹配。".into());
        }
        let duplicate = |raw: usize, access| {
            let mut copy = HANDLE::default();
            unsafe {
                DuplicateHandle(
                    native(&parent),
                    HANDLE(raw as *mut _),
                    GetCurrentProcess(),
                    &mut copy,
                    access,
                    false,
                    DUPLICATE_HANDLE_OPTIONS(0),
                )
            }
            .map_err(|e| e.to_string())?;
            Ok::<_, String>(unsafe { OwnedHandle::from_raw_handle(copy.0) })
        };
        Ok(Self {
            ready: duplicate(handles[0], EVENT_MODIFY_STATE.0)?,
            commit: duplicate(handles[1], SYNCHRONIZATION_SYNCHRONIZE.0)?,
            cancel: duplicate(handles[2], SYNCHRONIZATION_SYNCHRONIZE.0)?,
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
    let signals = Signals::new()?;
    let (_mapping, len) = share_archive(&id, archive)?;
    let [ready, commit, cancel] = signals.handles();
    let pid = std::process::id();
    let args = OsString::from(format!(
        "--install-update {id} {tag} {len} {pid} {ready} {commit} {cancel}"
    ));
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

async fn official_release(tag: &str, client: &reqwest::Client) -> Result<ReleaseInfo, String> {
    let url = format!("https://api.github.com/repos/pastchais/glosyn/releases/tags/{tag}");
    if let Ok(resp) = client.get(url).send().await
        && let Ok(ok_resp) = resp.error_for_status()
        && let Ok(json) = crate::http_body::read_json(ok_resp).await
        && let Some(info) = parse_release_json(&json).filter(|info| info.tag == tag)
    {
        return Ok(info);
    }
    release_from_official_sums(client, tag).await
}

pub fn run_install_helper(args: impl Iterator<Item = OsString>) -> i32 {
    let args: Vec<_> = args.collect();
    let [id, tag, len, pid, ready, commit, cancel] = args.as_slice() else {
        return 2;
    };
    let (Some(id), Some(tag)) = (id.to_str(), tag.to_str()) else {
        return 2;
    };
    if !valid_tag(tag) || id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return 2;
    }
    let Some(pid) = pid.to_str().and_then(|v| v.parse().ok()) else {
        return 2;
    };
    let [Some(ready), Some(commit), Some(cancel)] = [ready, commit, cancel].map(|v| {
        v.to_str()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|h| *h != 0 && *h <= isize::MAX as usize)
    }) else {
        return 2;
    };
    let Ok(current) = std::env::current_exe() else {
        return 2;
    };
    let Ok(signals) = Signals::from_parent(pid, [ready, commit, cancel], &current) else {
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
    let digest = runtime.block_on(async {
        let client = github_client()?;
        let release = official_release(tag, &client).await?;
        let (asset, exe) = release_hashes(&client, &release).await?;
        verified_hash(&payload, asset.as_deref(), exe.as_deref())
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
            let signals = Signals::new().unwrap();
            let handles = signals.handles();
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(b"portable archive").unwrap();
            let (_mapping, size) = share_archive(&id, file.path()).unwrap();
            let helper = std::thread::spawn(move || {
                assert_eq!(read_shared_archive(&id, size).unwrap(), b"portable archive");
                Signals::from_parent(
                    std::process::id(),
                    handles,
                    &std::env::current_exe().unwrap(),
                )
                .unwrap()
                .await_launch()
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
