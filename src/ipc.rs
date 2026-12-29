use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{ERROR_IO_PENDING, ERROR_PIPE_CONNECTED};
use windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;

const PIPE_PREFIX: &str = r"\\.\pipe\glosyn-ipc-";
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const OPEN_EXISTING: u32 = 3;
const GENERIC_READ_WRITE: u32 = 0xC000_0000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BadgeSelection {
    pub source_hwnd: isize,
    pub source_pid: u32,
    pub text: Option<String>,
    #[serde(default)]
    pub cursor: Option<(i32, i32)>,
    #[serde(skip)]
    pub drag_start: Option<(i32, i32)>,
    #[serde(default)]
    pub(crate) focused_hwnd: Option<isize>,
    #[serde(default)]
    pub(crate) snapshot: Option<crate::selection::replacement::SelectionSnapshot>,
    #[serde(skip)]
    pub local_foreground_epoch: Option<u64>,
}

impl BadgeSelection {
    pub fn new(source_hwnd: isize, text: Option<String>) -> Self {
        Self {
            source_hwnd,
            source_pid: crate::platform::window_process_id(source_hwnd),
            text,
            local_foreground_epoch: crate::trigger::foreground_epoch(),
            ..Self::default()
        }
    }

    pub fn at_point(
        source_hwnd: isize,
        text: Option<String>,
        cursor: (i32, i32),
        drag_start: (i32, i32),
    ) -> Self {
        let mut selection = Self::new(source_hwnd, text);
        selection.cursor = Some(cursor);
        selection.drag_start = Some(drag_start);
        selection.focused_hwnd = crate::selection::focused_control(source_hwnd);
        selection.snapshot =
            crate::selection::replacement::badge_snapshot(source_hwnd, selection.text.as_deref());
        selection
    }

    fn matches_foreground(&self, hwnd: isize, pid: u32, epoch: Option<u64>) -> bool {
        self.source_hwnd != 0
            && self.source_hwnd == hwnd
            && self.source_pid != 0
            && self.source_pid == pid
            && pid != std::process::id()
            && (self.local_foreground_epoch.is_none() || self.local_foreground_epoch == epoch)
    }

    pub fn matches_text(&self, captured: &str) -> bool {
        self.text.as_deref().is_none_or(|expected| {
            !expected.trim().is_empty() && expected.trim() == captured.trim()
        })
    }

    pub fn is_current(&self) -> bool {
        let foreground = crate::platform::foreground_window();
        self.matches_foreground(
            foreground,
            crate::platform::window_process_id(foreground),
            crate::trigger::foreground_epoch(),
        ) && match self.focused_hwnd {
            Some(control) => crate::selection::focused_control(foreground) == Some(control),
            None => self.cursor.is_none() || self.text.is_some(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ResidentToUi {
    OpenPanel,
    TogglePanel,
    OpenSettings,
    OpenSettingsAbout,
    CaptureSelection(Option<BadgeSelection>),
    ReplaceSelection(BadgeSelection),
    StartSnip,
    RestoreSnip(crate::app::LastSnipRegion),
    TranslateClipboard,
    ToggleMinimal,
    TranslateBadge(BadgeSelection),
    PolishBadge(BadgeSelection),
    ReplaceBadge(BadgeSelection),
    CustomizeBadge,
    FollowSelection {
        text: String,
        source_hwnd: isize,
    },
    FollowCapture {
        source_hwnd: isize,
    },
    DismissBadge,
    TogglePinFollow,
    SettingsError(String),
    HotkeyErrors(Vec<String>),
    HotkeysPrepared(Result<(), String>),
    AutostartError(String),
    SelectionPaused(bool),
    LocalSession(Option<uuid::Uuid>),
    UpdateState {
        state: Box<crate::updater::UpdateState>,
        feedback: crate::updater::session::Feedback,
    },
    UpdateProgress(crate::updater::DownloadProgress),
    Shutdown,
}

impl ResidentToUi {
    pub(crate) fn carries_query(&self) -> bool {
        matches!(
            self,
            Self::CaptureSelection(_)
                | Self::ReplaceSelection(_)
                | Self::TranslateBadge(_)
                | Self::PolishBadge(_)
                | Self::ReplaceBadge(_)
                | Self::StartSnip
                | Self::TranslateClipboard
                | Self::FollowSelection { .. }
                | Self::FollowCapture { .. }
        )
    }

    pub fn selection_mut(&mut self) -> Option<&mut BadgeSelection> {
        match self {
            Self::CaptureSelection(Some(selection))
            | Self::TranslateBadge(selection)
            | Self::PolishBadge(selection)
            | Self::ReplaceBadge(selection)
            | Self::ReplaceSelection(selection) => Some(selection),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum UiToResident {
    Ready,
    HideToResident,
    IdleExit,
    QuitAll,
    HotkeySuspend(bool),
    PrepareHotkeys(Vec<String>),
    CancelHotkeys,
    RememberSnip(crate::app::LastSnipRegion),
    SelectionPaused(bool),
    EndLocalSession(uuid::Uuid),
    TraySync {
        local_blocked: bool,
        #[serde(default)]
        badge_blocked: bool,
        pin_follow: bool,
        minimal: bool,
        pinned: bool,
        dark: bool,
    },
    ConfigChanged,
    UpdateNoticeShown(String),
    Update(crate::updater::session::Request),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Message {
    Resident(ResidentToUi),
    Ui(UiToResident),
}

pub fn pipe_name_for_current_user(pid: u32) -> Result<String, String> {
    if pid == 0 {
        return Err("IPC 进程编号无效。".into());
    }
    let sid = current_user_sid()?;
    let hash = sid_hash(&sid);
    Ok(format!("{PIPE_PREFIX}{hash:016x}-{pid}"))
}

pub fn validate_pipe_name(name: &str) -> Result<(), String> {
    let Some(suffix) = name.strip_prefix(PIPE_PREFIX) else {
        return Err("命名管道前缀无效。".into());
    };
    let Some((hash, pid)) = suffix.split_once('-') else {
        return Err("命名管道标识无效。".into());
    };
    if hash.len() != 16
        || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        || pid.is_empty()
        || !pid.bytes().all(|byte| byte.is_ascii_digit())
        || pid.parse::<u32>().is_err()
    {
        return Err("命名管道标识无效。".into());
    }
    if u64::from_str_radix(hash, 16).map_err(|error| error.to_string())?
        != sid_hash(&current_user_sid()?)
    {
        return Err("命名管道用户标识不匹配。".into());
    }
    Ok(())
}

fn sid_hash(sid: &str) -> u64 {
    sid.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ byte as u64).wrapping_mul(0x100_0000_01b3)
    })
}

#[derive(Clone)]
pub struct PipeServer {
    handle: Arc<OwnedHandle>,
    cancelled: Arc<AtomicBool>,
}

impl PipeServer {
    pub fn new(name: &str) -> Result<Self, String> {
        validate_pipe_name(name)?;
        let name = wide(name);
        let descriptor = security_descriptor()?;
        let attributes = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            descriptor: descriptor.0.cast(),
            inherit: 0,
        };
        let raw = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED.0,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                MAX_FRAME_BYTES as u32,
                MAX_FRAME_BYTES as u32,
                0,
                &attributes,
            )
        };
        if raw as isize == -1 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(Self {
            handle: Arc::new(unsafe { OwnedHandle::from_raw_handle(raw) }),
            cancelled: Arc::new(AtomicBool::new(false)),
        })
    }

    pub(crate) fn cancel_accept(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        unsafe {
            let _ = CancelIoEx(raw(&self.handle), std::ptr::null_mut());
        }
    }

    pub fn accept(self) -> Result<PipeConnection, String> {
        let handle = raw(&self.handle);
        let result = pipe_io(handle, Some(&self.cancelled), |operation| unsafe {
            ConnectNamedPipe(handle, operation)
        });
        if let Err(error) = result
            && error.raw_os_error() != Some(ERROR_PIPE_CONNECTED.0 as i32)
        {
            return Err(error.to_string());
        }
        Ok(PipeConnection::new(self.handle))
    }
}

pub struct PipeConnection {
    handle: Arc<OwnedHandle>,
    write_lock: Mutex<()>,
}

impl PipeConnection {
    fn new(handle: Arc<OwnedHandle>) -> Self {
        Self {
            handle,
            write_lock: Mutex::new(()),
        }
    }

    pub fn send_resident(&self, message: ResidentToUi) -> Result<(), String> {
        self.send(Message::Resident(message))
    }

    pub fn send_ui(&self, message: UiToResident) -> Result<(), String> {
        self.send(Message::Ui(message))
    }

    pub(crate) fn initial_local_session(&self) -> Result<Option<uuid::Uuid>, String> {
        match self.receive()? {
            (Some(ResidentToUi::LocalSession(session)), None) => Ok(session),
            _ => Err("缺少常驻端的本机模式状态，已停止打开界面。".into()),
        }
    }

    fn send(&self, message: Message) -> Result<(), String> {
        let bytes = serde_json::to_vec(&message).map_err(|error| error.to_string())?;
        if bytes.is_empty() || bytes.len() > MAX_FRAME_BYTES {
            return Err("IPC 消息超过长度上限。".into());
        }
        let _guard = self.write_lock.lock().map_err(|_| "IPC 写入锁已损坏。")?;
        let mut frame = Vec::with_capacity(4 + bytes.len());
        frame.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        frame.extend_from_slice(&bytes);
        write_all(raw(&self.handle), &frame).map_err(|error| error.to_string())
    }

    pub fn receive(&self) -> Result<(Option<ResidentToUi>, Option<UiToResident>), String> {
        let mut prefix = [0u8; 4];
        read_exact(raw(&self.handle), &mut prefix).map_err(|error| error.to_string())?;
        let length = validate_frame_length(u32::from_le_bytes(prefix))?;
        let mut bytes = vec![0; length];
        read_exact(raw(&self.handle), &mut bytes).map_err(|error| error.to_string())?;
        match serde_json::from_slice(&bytes).map_err(|error| error.to_string())? {
            Message::Resident(message) => Ok((Some(message), None)),
            Message::Ui(message) => Ok((None, Some(message))),
        }
    }
}

fn validate_frame_length(length: u32) -> Result<usize, String> {
    let length = length as usize;
    if (1..=MAX_FRAME_BYTES).contains(&length) {
        Ok(length)
    } else {
        Err("IPC 帧长度无效。".into())
    }
}

pub fn connect(name: &str) -> Result<PipeConnection, String> {
    validate_pipe_name(name)?;
    let name = wide(name);
    let raw_handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED.0,
            std::ptr::null_mut(),
        )
    };
    if raw_handle as isize == -1 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(PipeConnection::new(Arc::new(unsafe {
        OwnedHandle::from_raw_handle(raw_handle)
    })))
}

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: [u32; 2],
    event: *mut c_void,
}

fn pipe_io(
    handle: *mut c_void,
    cancelled: Option<&AtomicBool>,
    start: impl FnOnce(*mut Overlapped) -> i32,
) -> io::Result<usize> {
    use windows::Win32::System::Threading::CreateEventW;

    let event = unsafe { CreateEventW(None, true, false, None) }.map_err(io::Error::other)?;
    let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
    let mut operation = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: [0; 2],
        event: raw(&event),
    };
    let operation = &raw mut operation;
    if start(operation) == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_IO_PENDING.0 as i32) {
            return Err(error);
        }
        if cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            unsafe {
                let _ = CancelIoEx(handle, operation);
            }
        }
    }
    let mut transferred = 0;
    if unsafe { GetOverlappedResult(handle, operation, &mut transferred, 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(transferred as usize)
}

fn read_exact(handle: *mut c_void, buffer: &mut [u8]) -> io::Result<()> {
    let mut offset = 0;
    while offset < buffer.len() {
        let read = pipe_io(handle, None, |operation| unsafe {
            ReadFile(
                handle,
                buffer[offset..].as_mut_ptr(),
                (buffer.len() - offset) as u32,
                std::ptr::null_mut(),
                operation,
            )
        })?;
        if read == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "IPC 已关闭。"));
        }
        offset += read;
    }
    Ok(())
}

fn write_all(handle: *mut c_void, buffer: &[u8]) -> io::Result<()> {
    let mut offset = 0;
    while offset < buffer.len() {
        let written = pipe_io(handle, None, |operation| unsafe {
            WriteFile(
                handle,
                buffer[offset..].as_ptr(),
                (buffer.len() - offset) as u32,
                std::ptr::null_mut(),
                operation,
            )
        })?;
        if written == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "IPC 写入失败。"));
        }
        offset += written;
    }
    Ok(())
}

fn current_user_sid() -> Result<String, String> {
    let process = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(process.0, 0x0008, &mut token) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut length = 0;
    unsafe {
        let _ = GetTokenInformation(raw(&token), 1, std::ptr::null_mut(), 0, &mut length);
    }
    if !(8..=64 * 1024).contains(&length) {
        return Err("无法读取当前用户 SID。".into());
    }
    let mut storage = vec![0usize; (length as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            raw(&token),
            1,
            storage.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().to_string());
    }
    let sid = unsafe { *(storage.as_ptr().cast::<*mut c_void>()) };
    let mut text = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let text = LocalAllocation(text);
    let mut length = 0;
    unsafe {
        while *text.0.add(length) != 0 {
            length += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(text.0, length))
            .map_err(|error| error.to_string())
    }
}

fn security_descriptor() -> Result<LocalAllocation, String> {
    let sddl = format!("D:P(A;;GA;;;{})", current_user_sid()?);
    let mut descriptor = std::ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(&sddl).as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(LocalAllocation(descriptor.cast()))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn raw(handle: &OwnedHandle) -> *mut c_void {
    handle.as_raw_handle().cast()
}

struct LocalAllocation(*mut u16);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = LocalFree(self.0.cast());
            }
        }
    }
}

#[repr(C)]
struct SecurityAttributes {
    length: u32,
    descriptor: *mut c_void,
    inherit: i32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn CreateNamedPipeW(
        name: *const u16,
        open_mode: u32,
        pipe_mode: u32,
        max_instances: u32,
        output_size: u32,
        input_size: u32,
        default_timeout: u32,
        attributes: *const SecurityAttributes,
    ) -> *mut c_void;
    fn ConnectNamedPipe(handle: *mut c_void, overlapped: *mut Overlapped) -> i32;
    fn CancelIoEx(handle: *mut c_void, overlapped: *mut Overlapped) -> i32;
    fn GetOverlappedResult(
        handle: *mut c_void,
        overlapped: *mut Overlapped,
        transferred: *mut u32,
        wait: i32,
    ) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share_mode: u32,
        attributes: *const c_void,
        creation: u32,
        flags: u32,
        template: *mut c_void,
    ) -> *mut c_void;
    fn ReadFile(
        handle: *mut c_void,
        buffer: *mut u8,
        bytes: u32,
        read: *mut u32,
        overlapped: *mut Overlapped,
    ) -> i32;
    fn WriteFile(
        handle: *mut c_void,
        buffer: *const u8,
        bytes: u32,
        written: *mut u32,
        overlapped: *mut Overlapped,
    ) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
    fn GetTokenInformation(
        token: *mut c_void,
        information_class: u32,
        information: *mut c_void,
        information_length: u32,
        return_length: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: *mut c_void, text: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        descriptor: *const u16,
        revision: u32,
        output: *mut *mut c_void,
        size: *mut u32,
    ) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static TEST_PIPE_ID: AtomicU32 = AtomicU32::new(1);

    fn test_pipe_name() -> String {
        let pid = std::process::id().wrapping_add(TEST_PIPE_ID.fetch_add(1, Ordering::Relaxed));
        pipe_name_for_current_user(pid).unwrap()
    }

    #[test]
    fn badge_source_rejects_switches_recycled_handles_invalid_windows_and_own_process() {
        let pid = std::process::id().saturating_add(1);
        let mut badge = BadgeSelection {
            source_hwnd: 42,
            source_pid: pid,
            text: None,
            local_foreground_epoch: Some(7),
            ..Default::default()
        };
        assert!(badge.matches_foreground(42, pid, Some(7)));
        assert!(!badge.matches_foreground(43, pid, Some(7)));
        assert!(!badge.matches_foreground(42, pid + 1, Some(7)));
        assert!(!badge.matches_foreground(42, pid, Some(9)));
        assert!(!badge.matches_foreground(42, 0, Some(7)));
        badge.source_pid = std::process::id();
        assert!(!badge.matches_foreground(42, std::process::id(), Some(7)));
        badge.source_pid = 0;
        assert!(!badge.matches_foreground(42, 0, Some(7)));
        badge.source_hwnd = 0;
        badge.source_pid = pid;
        assert!(!badge.matches_foreground(0, pid, Some(7)));
    }

    #[test]
    fn protocol_round_trips_both_directions() {
        for command in [
            ResidentToUi::TogglePanel,
            ResidentToUi::HotkeyErrors(vec!["快捷键被占用".into()]),
            ResidentToUi::HotkeyErrors(Vec::new()),
        ] {
            let packet = Message::Resident(command);
            let bytes = serde_json::to_vec(&packet).unwrap();
            assert_eq!(serde_json::from_slice::<Message>(&bytes).unwrap(), packet);
        }
        let request = Message::Resident(ResidentToUi::FollowSelection {
            text: "hello".into(),
            source_hwnd: 42,
        });
        let encoded = serde_json::to_vec(&request).unwrap();
        assert_eq!(
            serde_json::from_slice::<Message>(&encoded).unwrap(),
            request
        );
        let response = Message::Ui(UiToResident::HotkeySuspend(true));
        let encoded = serde_json::to_vec(&response).unwrap();
        assert_eq!(
            serde_json::from_slice::<Message>(&encoded).unwrap(),
            response
        );
    }

    #[test]
    fn rejects_invalid_pipe_names() {
        let name = test_pipe_name();
        validate_pipe_name(&name).unwrap();
        let forged = format!(
            r"\\.\pipe\glosyn-ipc-0000000000000000-{}",
            std::process::id()
        );
        for invalid in [
            r"\\?\pipe\glosyn-ipc-a-1",
            r"\\.\pipe\other",
            r"\\.\pipe\glosyn-ipc-not-a-pid",
            forged.as_str(),
        ] {
            assert!(validate_pipe_name(invalid).is_err());
        }
    }

    #[test]
    fn rejects_oversized_frames_and_invalid_messages() {
        assert!(validate_frame_length((MAX_FRAME_BYTES + 1) as u32).is_err());
        assert!(serde_json::from_slice::<Message>(b"not json").is_err());
    }

    #[test]
    fn abandoning_a_host_cancels_accept_before_or_during_the_wait() {
        use std::sync::mpsc;
        use std::time::Duration;

        for cancel_first in [true, false] {
            let server = PipeServer::new(&test_pipe_name()).unwrap();
            let listener = server.clone();
            let (done, result) = mpsc::channel();
            if cancel_first {
                server.cancel_accept();
            }
            std::thread::spawn(move || {
                let _ = done.send(listener.accept().is_err());
            });
            if !cancel_first {
                assert!(matches!(
                    result.recv_timeout(Duration::from_millis(100)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ));
                server.cancel_accept();
            }
            assert!(result.recv_timeout(Duration::from_secs(3)).unwrap());
        }
    }

    #[test]
    fn duplex_writes_complete_while_both_pipe_readers_are_waiting() {
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        let timeout = Duration::from_secs(3);
        let (setup, endpoints) = mpsc::channel();
        std::thread::spawn(move || {
            let name = test_pipe_name();
            let server = PipeServer::new(&name).unwrap();
            let client = connect(&name).unwrap();
            let server = server.accept().unwrap();
            setup.send((Arc::new(server), Arc::new(client))).unwrap();
        });
        let (resident, host) = endpoints.recv_timeout(timeout).expect("pipe setup");
        let (started, readers) = mpsc::channel();
        let (finished, results) = mpsc::channel();
        for (side, pipe, expected) in [
            (
                "resident read",
                resident.clone(),
                (None, Some(UiToResident::Ready)),
            ),
            (
                "host read",
                host.clone(),
                (Some(ResidentToUi::OpenPanel), None),
            ),
        ] {
            let started = started.clone();
            let finished = finished.clone();
            std::thread::spawn(move || {
                started.send(()).unwrap();
                let received = pipe.receive().map(|message| assert_eq!(message, expected));
                let _ = finished.send((side, received));
            });
        }
        readers.recv_timeout(timeout).expect("first reader");
        readers.recv_timeout(timeout).expect("second reader");
        assert!(matches!(
            results.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        let writer = finished.clone();
        std::thread::spawn(move || {
            let sent = resident.send_resident(ResidentToUi::OpenPanel);
            let _ = writer.send(("resident write", sent));
        });
        std::thread::spawn(move || {
            let sent = host.send_ui(UiToResident::Ready);
            let _ = finished.send(("host write", sent));
        });
        let mut completed = Vec::new();
        for _ in 0..4 {
            let (side, result) = results
                .recv_timeout(timeout)
                .unwrap_or_else(|error| panic!("duplex IPC: {error}; finished: {completed:?}"));
            result.unwrap_or_else(|error| panic!("{side}: {error}"));
            completed.push(side);
        }
    }

    #[test]
    fn local_session_precedes_ui_work_and_rejects_missing_state() {
        for session in [Some(uuid::Uuid::new_v4()), None] {
            let name = test_pipe_name();
            let server = PipeServer::new(&name).unwrap();
            let client = connect(&name).unwrap();
            let connection = server.accept().unwrap();
            connection
                .send_resident(ResidentToUi::LocalSession(session))
                .unwrap();
            connection
                .send_resident(ResidentToUi::TranslateClipboard)
                .unwrap();
            assert_eq!(client.initial_local_session().unwrap(), session);
            assert!(client.initial_local_session().is_err());
        }
    }

    #[test]
    fn loopback_pipe_rejects_invalid_message_and_transfers_valid_frame() {
        let name = test_pipe_name();
        let server = PipeServer::new(&name).unwrap();
        let client = std::thread::spawn(move || {
            let client = connect(&name).unwrap();
            client.send_ui(UiToResident::Ready).unwrap();
            client.receive().unwrap()
        });
        let server = server.accept().unwrap();
        assert_eq!(server.receive().unwrap().1, Some(UiToResident::Ready));
        server.send_resident(ResidentToUi::OpenPanel).unwrap();
        assert_eq!(client.join().unwrap().0, Some(ResidentToUi::OpenPanel));
    }

    #[test]
    fn loopback_pipe_rejects_invalid_json_and_oversized_frame() {
        for frame in [
            [5u32.to_le_bytes().as_slice(), b"nope!".as_slice()].concat(),
            ((MAX_FRAME_BYTES + 1) as u32).to_le_bytes().to_vec(),
        ] {
            let name = test_pipe_name();
            let server = PipeServer::new(&name).unwrap();
            let client = std::thread::spawn(move || {
                let client = connect(&name).unwrap();
                write_all(raw(&client.handle), &frame).unwrap();
            });
            let server = server.accept().unwrap();
            assert!(server.receive().is_err());
            client.join().unwrap();
        }
    }
}
