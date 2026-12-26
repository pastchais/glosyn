use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

const PIPE_PREFIX: &str = r"\\.\pipe\glosyn-ipc-";
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const OPEN_EXISTING: u32 = 3;
const GENERIC_READ_WRITE: u32 = 0xC000_0000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResidentToUi {
    OpenPanel,
    OpenSettings,
    OpenSettingsAbout,
    CaptureSelection,
    ReplaceSelection,
    StartSnip,
    TranslateClipboard,
    ToggleMinimal,
    BadgeClicked,
    FollowSelection { text: String, source_hwnd: isize },
    FollowCapture { source_hwnd: isize },
    DismissBadge,
    ReloadSettings,
    SelectionPaused(bool),
    PrepareUpdateRestart,
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiToResident {
    Ready,
    HideToResident,
    IdleExit,
    QuitAll,
    HotkeySuspend(bool),
    SelectionPaused(bool),
    TraySync {
        paused: bool,
        pin_follow: bool,
        minimal: bool,
        pinned: bool,
        hotkey_errors: Vec<String>,
        update_label: Option<String>,
        dark: bool,
    },
    ConfigChanged,
    RequestRestart {
        args: Vec<String>,
    },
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

pub struct PipeServer {
    handle: OwnedHandle,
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
                PIPE_ACCESS_DUPLEX,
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
            handle: unsafe { OwnedHandle::from_raw_handle(raw) },
        })
    }

    pub fn accept(self) -> Result<PipeConnection, String> {
        let connected = unsafe { ConnectNamedPipe(raw(&self.handle), std::ptr::null_mut()) };
        if connected == 0 && unsafe { GetLastError() } != 535 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(PipeConnection::new(self.handle))
    }
}

pub struct PipeConnection {
    handle: OwnedHandle,
    write_lock: Mutex<()>,
}

impl PipeConnection {
    fn new(handle: OwnedHandle) -> Self {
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
            0,
            std::ptr::null_mut(),
        )
    };
    if raw_handle as isize == -1 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(PipeConnection::new(unsafe {
        OwnedHandle::from_raw_handle(raw_handle)
    }))
}

fn read_exact(handle: *mut c_void, buffer: &mut [u8]) -> io::Result<()> {
    let mut offset = 0;
    while offset < buffer.len() {
        let mut read = 0;
        let result = unsafe {
            ReadFile(
                handle,
                buffer[offset..].as_mut_ptr(),
                (buffer.len() - offset) as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        if read == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "IPC 已关闭。"));
        }
        offset += read as usize;
    }
    Ok(())
}

fn write_all(handle: *mut c_void, buffer: &[u8]) -> io::Result<()> {
    let mut offset = 0;
    while offset < buffer.len() {
        let mut written = 0;
        let result = unsafe {
            WriteFile(
                handle,
                buffer[offset..].as_ptr(),
                (buffer.len() - offset) as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        if written == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "IPC 写入失败。"));
        }
        offset += written as usize;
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
    fn GetLastError() -> u32;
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
    fn ConnectNamedPipe(handle: *mut c_void, overlapped: *mut c_void) -> i32;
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
        overlapped: *mut c_void,
    ) -> i32;
    fn WriteFile(
        handle: *mut c_void,
        buffer: *const u8,
        bytes: u32,
        written: *mut u32,
        overlapped: *mut c_void,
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
    fn protocol_round_trips_both_directions() {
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
