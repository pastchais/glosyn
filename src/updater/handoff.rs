//! The installed helper can replace only its own image with a newer official release.
//! The original process keeps the instance lock and launches the replacement at its own privilege level.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;

use windows::Win32::Foundation::{
    DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, GetExitCodeProcess, OpenEventW,
    OpenProcess, PROCESS_DUP_HANDLE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
    WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{GUID, PCWSTR, PWSTR, w};

use super::{
    MAX_ZIP_BYTES, ReleaseInfo, SignedManifest, current_version, find_sha256_for_name,
    find_zip_sha256, github_client, github_client_no_proxy, install_verified_reader,
    is_newer_version, parse_release_json, release_from_official_sums, release_hashes, signature,
    verified_hash,
};

const MAX_SHARED_MANIFEST_BYTES: usize =
    signature::MAX_MANIFEST_BYTES + signature::MAX_SIG_BYTES + 8;

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

fn native(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn startup_name(id: uuid::Uuid) -> Vec<u16> {
    wide(OsStr::new(&format!("Local\\GlosynUpdateReady-{id}")))
}

pub(crate) struct Startup {
    restart: Option<(u32, OwnedHandle)>,
}

impl Startup {
    pub(crate) fn from_args(arguments: &[OsString]) -> Result<Self, String> {
        let Some(token) = arguments
            .iter()
            .find_map(|arg| arg.to_str()?.strip_prefix("--update-ready="))
        else {
            return Ok(Self { restart: None });
        };
        let (pid, id) = token.split_once(':').ok_or("更新交接参数无效。")?;
        let pid = pid.parse::<u32>().map_err(|error| error.to_string())?;
        let name = startup_name(uuid::Uuid::parse_str(id).map_err(|error| error.to_string())?);
        let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) }
            .map_err(|error| format!("更新交接已取消：{error}"))?;
        Ok(Self {
            restart: Some((pid, unsafe { OwnedHandle::from_raw_handle(event.0) })),
        })
    }

    pub(crate) fn is_restart(&self) -> bool {
        self.restart.is_some()
    }

    pub(crate) fn ready(self, integrations: Result<(), String>) -> Result<(), String> {
        if let Err(error) = integrations {
            crate::diagnostics::warn(
                crate::diagnostics::Category::Updater,
                "startup_integrations_failed",
                serde_json::json!({ "error": error, "restart": self.is_restart() }),
            );
            return if self.is_restart() {
                Err(error)
            } else {
                Ok(())
            };
        }
        let cleanup = || {
            if let Err(error) = super::cleanup_after_startup() {
                crate::diagnostics::warn(
                    crate::diagnostics::Category::Updater,
                    "backup_retained",
                    serde_json::json!({ "error": error }),
                );
            }
        };
        if let Some((pid, event)) = self.restart {
            unsafe { SetEvent(native(&event)) }.map_err(|error| error.to_string())?;
            std::thread::spawn(move || {
                if crate::platform::wait_for_process_exit(pid, 30_000).is_ok() {
                    cleanup();
                }
            });
        } else {
            super::cleanup_stale_updates_in(&crate::config::data_dir().join("updates"));
            cleanup();
        }
        Ok(())
    }
}

pub(super) fn launch_and_confirm(
    command: &mut std::process::Command,
    timeout_ms: u32,
) -> Result<(), String> {
    let id = uuid::Uuid::new_v4();
    let name = startup_name(id);
    let event = unsafe { CreateEventW(None, true, false, PCWSTR(name.as_ptr())) }
        .map_err(|error| format!("无法创建启动确认事件：{error}"))?;
    let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
    let mut child = command
        .arg(format!("--update-ready={}:{id}", std::process::id()))
        .spawn()
        .map_err(|error| format!("启动新版本失败：{error}"))?;
    let wait = unsafe {
        WaitForMultipleObjects(
            &[HANDLE(child.as_raw_handle()), native(&event)],
            false,
            timeout_ms,
        )
    };
    if wait.0 == WAIT_OBJECT_0.0 + 1 {
        return Ok(());
    }
    if wait == WAIT_OBJECT_0 {
        return Err("新版在确认启动前退出。".into());
    }
    child
        .kill()
        .map_err(|error| format!("无法停止未就绪的新版：{error}"))?;
    child
        .wait()
        .map_err(|error| format!("等待新版退出失败：{error}"))?;
    Err(format!("等待新版启动超时或失败：{wait:?}"))
}

struct Signals {
    ready: OwnedHandle,
    commit: OwnedHandle,
    cancel: OwnedHandle,
}

impl Signals {
    fn new() -> Result<Self, String> {
        let event = || {
            let handle = unsafe { CreateEventW(None, true, false, None) }
                .map_err(|error| error.to_string())?;
            Ok::<_, String>(unsafe { OwnedHandle::from_raw_handle(handle.0) })
        };
        Ok(Self {
            ready: event()?,
            commit: event()?,
            cancel: event()?,
        })
    }

    fn handles(&self) -> [usize; 3] {
        [&self.ready, &self.commit, &self.cancel].map(|handle| handle.as_raw_handle() as usize)
    }

    fn from_parent(parent: &OwnedHandle, handles: [usize; 3]) -> Result<Self, String> {
        Ok(Self {
            ready: duplicate_from_parent(parent, handles[0], EVENT_MODIFY_STATE.0)?,
            commit: duplicate_from_parent(parent, handles[1], SYNCHRONIZATION_SYNCHRONIZE.0)?,
            cancel: duplicate_from_parent(parent, handles[2], SYNCHRONIZATION_SYNCHRONIZE.0)?,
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

// The unelevated process opens the file. The helper receives only this bounded, read-only section.
fn share_file_section(path: &Path, max_bytes: usize) -> Result<(OwnedHandle, usize), String> {
    let archive = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = archive.metadata().map_err(|e| e.to_string())?.len();
    if !(1..=max_bytes as u64).contains(&len) {
        return Err("暂存更新包大小无效".into());
    }
    let mapping = unsafe {
        CreateFileMappingW(
            HANDLE(archive.as_raw_handle()),
            None,
            PAGE_READONLY,
            0,
            0,
            PCWSTR::null(),
        )
    }
    .map_err(|e| e.to_string())?;
    Ok((
        unsafe { OwnedHandle::from_raw_handle(mapping.0) },
        len as usize,
    ))
}

fn read_mapped_handle(
    mapping: &OwnedHandle,
    len: usize,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if !(1..=max_bytes).contains(&len) {
        return Err("暂存更新包大小无效".into());
    }
    let view = unsafe { MapViewOfFile(native(mapping), FILE_MAP_READ, 0, 0, len) };
    if view.Value.is_null() {
        return Err("无法映射暂存更新包".into());
    }
    let bytes = unsafe { std::slice::from_raw_parts(view.Value.cast::<u8>(), len) }.to_vec();
    unsafe { UnmapViewOfFile(view) }.map_err(|e| e.to_string())?;
    Ok(bytes)
}

fn verified_parent(pid: u32, executable: &Path) -> Result<OwnedHandle, String> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE,
            false,
            pid,
        )
    }
    .map_err(|error| error.to_string())?;
    let parent = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    let mut path = vec![0u16; 32768];
    let mut length = path.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            native(&parent),
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )
    }
    .map_err(|error| error.to_string())?;
    if std::fs::canonicalize(OsString::from_wide(&path[..length as usize]))
        .map_err(|error| error.to_string())?
        != executable
            .canonicalize()
            .map_err(|error| error.to_string())?
    {
        return Err("更新发起进程不匹配。".into());
    }
    Ok(parent)
}

fn duplicate_from_parent(
    parent: &OwnedHandle,
    raw: usize,
    access: u32,
) -> Result<OwnedHandle, String> {
    let mut duplicate = HANDLE::default();
    unsafe {
        DuplicateHandle(
            native(parent),
            HANDLE(raw as *mut _),
            GetCurrentProcess(),
            &mut duplicate,
            access,
            false,
            DUPLICATE_HANDLE_OPTIONS(0),
        )
    }
    .map_err(|error| error.to_string())?;
    Ok(unsafe { OwnedHandle::from_raw_handle(duplicate.0) })
}

fn share_archive(path: &Path) -> Result<(OwnedHandle, usize), String> {
    share_file_section(path, MAX_ZIP_BYTES)
}

fn encode_manifest(manifest: &SignedManifest) -> Result<Vec<u8>, String> {
    if !(1..=signature::MAX_MANIFEST_BYTES).contains(&manifest.sums.len())
        || !(1..=signature::MAX_SIG_BYTES).contains(&manifest.sig.len())
    {
        return Err("签名清单大小无效".into());
    }
    let mut out = Vec::with_capacity(8 + manifest.sums.len() + manifest.sig.len());
    out.extend_from_slice(&(manifest.sums.len() as u32).to_le_bytes());
    out.extend_from_slice(&(manifest.sig.len() as u32).to_le_bytes());
    out.extend_from_slice(&manifest.sums);
    out.extend_from_slice(&manifest.sig);
    Ok(out)
}

fn decode_manifest(bytes: &[u8]) -> Result<SignedManifest, String> {
    if bytes.len() < 8 || bytes.len() > MAX_SHARED_MANIFEST_BYTES {
        return Err("签名清单格式无效".into());
    }
    let sums_len = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
    let sig_len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    if !(1..=signature::MAX_MANIFEST_BYTES).contains(&sums_len)
        || !(1..=signature::MAX_SIG_BYTES).contains(&sig_len)
        || bytes.len() != 8 + sums_len + sig_len
    {
        return Err("签名清单长度不匹配".into());
    }
    Ok(SignedManifest {
        sums: bytes[8..8 + sums_len].to_vec(),
        sig: bytes[8 + sums_len..].to_vec(),
    })
}

fn verify_payload_with_signed_manifest(
    payload: &[u8],
    tag: &str,
    manifest: &SignedManifest,
    public_key: &[u8; 32],
) -> Result<String, String> {
    let sums_text = signature::verify_signed_sums(&manifest.sums, &manifest.sig, tag, public_key)?;
    let exe_hash = find_sha256_for_name(&sums_text, "glosyn.exe");
    let asset_hash = if payload.starts_with(b"PK") {
        find_zip_sha256(&sums_text).map(|(_, hash)| hash)
    } else {
        exe_hash.clone()
    };
    verified_hash(payload, asset_hash.as_deref(), exe_hash.as_deref())
}

pub(super) fn install_elevated(
    exe: &Path,
    tag: &str,
    archive: &Path,
    signed_manifest: Option<&SignedManifest>,
    launch: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if !valid_tag(tag) {
        return Err("发布版本标签无效".into());
    }
    let id = format!("{:032x}", GUID::new().map_err(|e| e.to_string())?.to_u128());
    let signals = Signals::new()?;
    let (mapping, len) = share_archive(archive)?;

    let mut _manifest_file = None;
    let mut _manifest_mapping = None;
    let mut manifest_len = 0usize;
    if let Some(manifest) = signed_manifest
        && let Ok(encoded) = encode_manifest(manifest)
        && let Ok(mut temp) = tempfile::NamedTempFile::new()
        && std::io::Write::write_all(&mut temp, &encoded).is_ok()
        && let Ok((mapping, mlen)) = share_file_section(temp.path(), MAX_SHARED_MANIFEST_BYTES)
    {
        manifest_len = mlen;
        _manifest_file = Some(temp);
        _manifest_mapping = Some(mapping);
    }

    let [ready, commit, cancel] = signals.handles();
    let pid = std::process::id();
    let manifest_handle = _manifest_mapping
        .as_ref()
        .map_or(0, |handle| native(handle).0 as usize);
    let args = OsString::from(format!(
        "--install-update {id} {tag} {len} {pid} {ready} {commit} {cancel} {} {manifest_handle} {manifest_len}",
        native(&mapping).0 as usize,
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
        WaitForMultipleObjects(&[native(&helper), native(&signals.ready)], false, 120_000)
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
        let _ = unsafe { SetEvent(native(&signals.cancel)) };
        return Err("等待管理员安装程序超时或失败".into());
    }
    if unsafe { WaitForSingleObject(native(&helper), 120_000) } != WAIT_OBJECT_0 {
        return Err("读取安装程序状态超时或失败".into());
    }
    let mut code = 0;
    unsafe { GetExitCodeProcess(native(&helper), &mut code) }.map_err(|e| e.to_string())?;
    crate::diagnostics::info(
        crate::diagnostics::Category::Updater,
        "elevated_helper_exit",
        serde_json::json!({ "exit_code": code }),
    );
    match code {
        0 if ready.0 == WAIT_OBJECT_0.0 + 1 => launched,
        2 => Err("管理员更新程序无法确认更新会话。".into()),
        3 => Err(
            "管理员更新程序未能验证 GitHub 发布清单或暂存包（可能因管理员会话下无法直连 GitHub）。"
                .into(),
        ),
        _ => Err(format!(
            "安装未完成，请检查安装目录中的当前程序及 .old 备份。{}",
            launched.err().unwrap_or_default()
        )),
    }
}

async fn official_release(tag: &str, client: &reqwest::Client) -> Result<ReleaseInfo, String> {
    let url = format!("https://api.github.com/repos/pastchais/glosyn/releases/tags/{tag}");
    let mut last_err = String::new();
    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        }
        if let Ok(resp) = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            && let Ok(ok_resp) = resp.error_for_status()
            && let Ok(json) = crate::http_body::read_json(ok_resp).await
            && let Some(info) = parse_release_json(&json).filter(|info| info.tag == tag)
        {
            return Ok(info);
        }
        match release_from_official_sums(client, tag).await {
            Ok(info) => return Ok(info),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

pub fn run_install_helper(args: impl Iterator<Item = OsString>) -> i32 {
    let args: Vec<_> = args.collect();
    let (
        id,
        tag,
        len,
        pid,
        ready,
        commit,
        cancel,
        archive_handle,
        manifest_handle,
        manifest_len_arg,
    ) = match args.as_slice() {
        [
            id,
            tag,
            len,
            pid,
            ready,
            commit,
            cancel,
            archive_handle,
            manifest_handle,
            manifest_len,
        ] => (
            id,
            tag,
            len,
            pid,
            ready,
            commit,
            cancel,
            archive_handle,
            manifest_handle,
            manifest_len,
        ),
        _ => return 2,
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
    let manifest_len = match manifest_len_arg
        .to_str()
        .and_then(|s| s.parse::<usize>().ok())
    {
        Some(v) if v <= MAX_SHARED_MANIFEST_BYTES => v,
        _ => return 2,
    };
    let Some(archive_handle) = archive_handle
        .to_str()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|handle| *handle != 0)
    else {
        return 2;
    };
    let manifest_handle = manifest_handle
        .to_str()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let Ok(current) = std::env::current_exe() else {
        return 2;
    };
    let Ok(parent) = verified_parent(pid, &current) else {
        return 2;
    };
    let Ok(signals) = Signals::from_parent(&parent, [ready, commit, cancel]) else {
        return 2;
    };
    let Ok(archive_mapping) = duplicate_from_parent(&parent, archive_handle, FILE_MAP_READ.0)
    else {
        return 2;
    };
    let Some(len) = len.to_str().and_then(|s| s.parse().ok()) else {
        return 2;
    };
    let Ok(payload) = read_mapped_handle(&archive_mapping, len, MAX_ZIP_BYTES) else {
        return 3;
    };

    let manifest_mapping = if manifest_len > 0 {
        if manifest_handle == 0 {
            return 2;
        }
        let Ok(mapping) = duplicate_from_parent(&parent, manifest_handle, FILE_MAP_READ.0) else {
            return 2;
        };
        Some(mapping)
    } else {
        None
    };

    let offline_digest = if manifest_len > 0
        && let Some(pk) = signature::builtin_public_key()
        && let Some(mapping) = &manifest_mapping
        && let Ok(raw) = read_mapped_handle(mapping, manifest_len, MAX_SHARED_MANIFEST_BYTES)
        && let Ok(manifest) = decode_manifest(&raw)
    {
        verify_payload_with_signed_manifest(&payload, tag, &manifest, &pk).ok()
    } else {
        None
    };

    let digest = match offline_digest {
        Some(digest) => Ok(digest),
        None => {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return 3;
            };
            runtime.block_on(async {
                async fn verify_with(
                    client: &reqwest::Client,
                    tag: &str,
                    payload: &[u8],
                ) -> Result<String, String> {
                    let release = official_release(tag, client).await?;
                    let (asset, exe) = release_hashes(client, &release).await?;
                    verified_hash(payload, asset.as_deref(), exe.as_deref())
                }
                match github_client() {
                    Ok(client) => match verify_with(&client, tag, &payload).await {
                        Ok(digest) => Ok(digest),
                        Err(error) => {
                            if let Ok(direct) = github_client_no_proxy()
                                && let Ok(digest) = verify_with(&direct, tag, &payload).await
                            {
                                return Ok(digest);
                            }
                            Err(error)
                        }
                    },
                    Err(error) => Err(error),
                }
            })
        }
    };
    let Ok(digest) = digest else { return 3 };
    if install_verified_reader(
        &current,
        std::io::Cursor::new(&payload),
        payload.starts_with(b"PK"),
        &digest,
        || signals.await_launch(),
    )
    .is_err()
    {
        return 4;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_requires_explicit_readiness_before_commit() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        const MODE: &str = "GLOSYN_TEST_REPLACEMENT_START";
        if let Ok(mode) = std::env::var(MODE) {
            let arguments = std::env::args_os().skip(1).collect::<Vec<_>>();
            let startup = Startup::from_args(&arguments).unwrap();
            assert!(startup.is_restart());
            match mode.as_str() {
                "ready" => {
                    startup.ready(Ok(())).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                "tray" | "hotkey" => {
                    let settings = crate::config::Settings::default();
                    let checks =
                        crate::app::check_startup_integrations(&settings, None, mode != "tray");
                    assert!(startup.ready(checks).is_err());
                }
                "exit" => (),
                "stuck" => std::thread::sleep(std::time::Duration::from_secs(10)),
                _ => unreachable!(),
            }
            return;
        }
        for mode in ["exit", "stuck", "tray", "hotkey", "ready"] {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "updater::handoff::tests::replacement_requires_explicit_readiness_before_commit",
                    "--",
                ])
                .env(MODE, mode)
                .creation_flags(0x08000000)
                .stdout(Stdio::null());
            let result = launch_and_confirm(&mut child, if mode == "stuck" { 500 } else { 5000 });
            match mode {
                "exit" | "tray" | "hotkey" => assert!(result.unwrap_err().contains("退出")),
                "stuck" => assert!(result.unwrap_err().contains("超时")),
                "ready" => result.unwrap(),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn windows_handoff_shares_read_only_bytes_and_requires_launch_confirmation() {
        use std::io::Write;
        for commit in [false, true] {
            let signals = Signals::new().unwrap();
            let handles = signals.handles();
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(b"portable archive").unwrap();
            let (mapping, size) = share_archive(file.path()).unwrap();
            let raw_mapping = native(&mapping).0 as usize;
            let executable = std::env::current_exe().unwrap();
            let helper = std::thread::spawn(move || {
                let parent = verified_parent(std::process::id(), &executable).unwrap();
                assert!(verified_parent(std::process::id(), executable.parent().unwrap()).is_err());
                let mapping = duplicate_from_parent(&parent, raw_mapping, FILE_MAP_READ.0).unwrap();
                assert_eq!(
                    read_mapped_handle(&mapping, size, MAX_ZIP_BYTES).unwrap(),
                    b"portable archive"
                );
                Signals::from_parent(&parent, handles)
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

    #[test]
    fn encodes_shares_and_verifies_signed_manifest_offline() {
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair};
        use std::io::Write;

        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pk: [u8; 32] = pair.public_key().as_ref().try_into().unwrap();

        let mut exe = vec![0x42u8; 128 * 1024];
        exe[..2].copy_from_slice(b"MZ");
        let exe_sha = crate::updater::sha256_hex(&exe);
        let sums = format!("# glosyn-release: v99.0.0\n{exe_sha}  glosyn.exe\n");
        let sig = format!("{}\n", hex::encode(pair.sign(sums.as_bytes()).as_ref()));
        let manifest = SignedManifest {
            sums: sums.into_bytes(),
            sig: sig.into_bytes(),
        };

        let encoded = encode_manifest(&manifest).unwrap();
        let mut temp = tempfile::NamedTempFile::new().unwrap();
        temp.write_all(&encoded).unwrap();
        let (mapping, mlen) = share_file_section(temp.path(), MAX_SHARED_MANIFEST_BYTES).unwrap();
        let raw = read_mapped_handle(&mapping, mlen, MAX_SHARED_MANIFEST_BYTES).unwrap();
        let decoded = decode_manifest(&raw).unwrap();
        assert_eq!(decoded, manifest);

        let verified = verify_payload_with_signed_manifest(&exe, "v99.0.0", &decoded, &pk).unwrap();
        assert_eq!(verified, exe_sha);

        // Wrong tag or tampered payload must fail offline verification
        assert!(verify_payload_with_signed_manifest(&exe, "v99.0.1", &decoded, &pk).is_err());
        let mut bad_exe = exe.clone();
        bad_exe[100] ^= 0xFF;
        assert!(verify_payload_with_signed_manifest(&bad_exe, "v99.0.0", &decoded, &pk).is_err());
    }
}
