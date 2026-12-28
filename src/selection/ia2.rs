use std::ffi::c_void;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{IDispatch, IServiceProvider};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::System::Variant::VariantClear;
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH, VT_I4};
use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, OBJID_CLIENT};
use windows::core::{GUID, Interface};

use super::CaptureCancellation;

const IID_ACCESSIBLE_TEXT: GUID = GUID::from_u128(0x24fd2ffb_3aad_4a08_8335_a3ad89c0fb4b);
const IID_ACCESSIBLE: GUID = GUID::from_u128(0x618736e0_3c3d_11cf_810c_00aa00389b71);
const IID_UNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);

const STATE_FOCUSED: i32 = 0x0004;
const STATE_PROTECTED: i32 = 0x2000_0000;

#[repr(C)]
struct BasicProcessInfo {
    exit_status: i32,
    peb_address: *mut c_void,
    affinity_mask: usize,
    base_priority: i32,
    process_id: usize,
    parent_process_id: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: isize,
        class: u32,
        info: *mut BasicProcessInfo,
        info_length: u32,
        returned_length: *mut u32,
    ) -> i32;
}

struct ComObject(*mut c_void);

impl ComObject {
    fn from_raw(pointer: *mut c_void) -> Option<Self> {
        (!pointer.is_null()).then_some(Self(pointer))
    }

    fn vtable(&self) -> *const *const c_void {
        unsafe { *(self.0.cast::<*const *const c_void>()) }
    }

    unsafe fn call<Query>(&self, index: usize) -> Query {
        unsafe { std::mem::transmute_copy(&*self.vtable().add(index)) }
    }
}

impl Clone for ComObject {
    fn clone(&self) -> Self {
        let add_ref: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { self.call(1) };
        unsafe { add_ref(self.0) };
        Self(self.0)
    }
}

impl Drop for ComObject {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { self.call(2) };
            unsafe { release(self.0) };
        }
    }
}

enum FocusedNode {
    RootChild(i32),
    Dispatch(ComObject),
}

struct FocusInfo {
    node: FocusedNode,
    state: i32,
}

fn selection_bounds(count: i32, start: i32, end: i32, maximum: usize) -> Option<(i32, i32)> {
    (count == 1 && start >= 0 && end > start && end.saturating_sub(start) as usize <= maximum)
        .then_some((start, end))
}

fn child_variant(child: i32) -> VARIANT {
    VARIANT {
        Anonymous: windows::Win32::System::Variant::VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(windows::Win32::System::Variant::VARIANT_0_0 {
                vt: VT_I4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: windows::Win32::System::Variant::VARIANT_0_0_0 { lVal: child },
            }),
        },
    }
}

struct OwnedVariant(VARIANT);

impl Drop for OwnedVariant {
    fn drop(&mut self) {
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

fn process_parent_id(pid: u32) -> Option<u32> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let mut info = BasicProcessInfo {
        exit_status: 0,
        peb_address: std::ptr::null_mut(),
        affinity_mask: 0,
        base_priority: 0,
        process_id: 0,
        parent_process_id: 0,
    };
    let status = unsafe {
        NtQueryInformationProcess(
            process.0 as isize,
            0,
            &mut info,
            std::mem::size_of::<BasicProcessInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    unsafe {
        let _ = CloseHandle(process);
    }
    (status >= 0 && info.parent_process_id != 0).then_some(info.parent_process_id as u32)
}

fn same_install_directory(first: u32, second: u32) -> bool {
    let Some(first_path) = crate::platform::process_image_path(first) else {
        return false;
    };
    let Some(second_path) = crate::platform::process_image_path(second) else {
        return false;
    };
    let first_directory = std::path::Path::new(&first_path).parent();
    let second_directory = std::path::Path::new(&second_path).parent();
    matches!((first_directory, second_directory), (Some(first), Some(second))
        if first.to_string_lossy().eq_ignore_ascii_case(&second.to_string_lossy()))
}

fn accepted_process_owner(
    root_pid: u32,
    focus_pid: u32,
    owner_pid: u32,
    parent_pid: Option<u32>,
    same_directory: bool,
) -> bool {
    if owner_pid == 0 || root_pid == 0 {
        return false;
    }
    if owner_pid == root_pid || owner_pid == focus_pid {
        return true;
    }
    same_directory && parent_pid.is_some_and(|parent| parent == root_pid || parent == focus_pid)
}

impl FocusInfo {
    fn read(root: &IAccessible) -> Option<Self> {
        let focused = OwnedVariant(unsafe { root.accFocus().ok()? });
        let node = match unsafe { focused.0.Anonymous.Anonymous.vt } {
            VT_I4 => {
                FocusedNode::RootChild(unsafe { focused.0.Anonymous.Anonymous.Anonymous.lVal })
            }
            VT_DISPATCH => {
                let dispatch = IDispatch::try_from(&focused.0).ok()?;
                let accessible = dispatch.cast::<IAccessible>().ok()?;
                FocusedNode::Dispatch(ComObject::from_raw(accessible.into_raw())?)
            }
            _ => return None,
        };
        let (accessible, child_id) = match &node {
            FocusedNode::RootChild(child) => (root, Some(*child)),
            FocusedNode::Dispatch(accessible) => (
                unsafe { IAccessible::from_raw_borrowed(&accessible.0) }?,
                None,
            ),
        };
        let child = OwnedVariant(child_id.map(child_variant).unwrap_or_default());
        let state = OwnedVariant(unsafe { accessible.get_accState(&child.0).ok()? });
        let flags = i32::try_from(&state.0).ok()?;
        if flags & STATE_PROTECTED != 0 {
            return Some(Self {
                node,
                state: STATE_PROTECTED,
            });
        }
        (flags & STATE_FOCUSED != 0).then_some(Self { node, state: flags })
    }

    fn same_source(&self, other: &Self) -> bool {
        match (&self.node, &other.node) {
            (FocusedNode::RootChild(first), FocusedNode::RootChild(second)) => first == second,
            (FocusedNode::Dispatch(first), FocusedNode::Dispatch(second)) => {
                same_identity(first, second)
            }
            _ => false,
        }
    }
}

fn same_identity(first: &ComObject, second: &ComObject) -> bool {
    let query_interface: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        *mut *mut c_void,
    ) -> i32 = unsafe { first.call(0) };
    let mut first_unknown = std::ptr::null_mut();
    let mut second_unknown = std::ptr::null_mut();
    if unsafe { query_interface(first.0, &IID_UNKNOWN, &mut first_unknown) } < 0 {
        return false;
    }
    let Some(first_unknown) = ComObject::from_raw(first_unknown) else {
        return false;
    };
    if unsafe { query_interface(second.0, &IID_UNKNOWN, &mut second_unknown) } < 0 {
        return false;
    }
    let Some(second_unknown) = ComObject::from_raw(second_unknown) else {
        return false;
    };
    first_unknown.0 == second_unknown.0
}

#[link(name = "oleaut32")]
unsafe extern "system" {
    fn SysStringLen(value: *const u16) -> u32;
    fn SysFreeString(value: *mut u16);
}

fn belongs_to_target(target: isize, focus_pid: u32) -> bool {
    if target == 0 || crate::platform::foreground_window() != target {
        return false;
    }
    let root = HWND(target as *mut _);
    let focus = super::focused_control(target)
        .map(|control| HWND(control as *mut _))
        .unwrap_or_default();
    if focus.is_invalid() || unsafe { GetAncestor(focus, GA_ROOT) } != root {
        return false;
    }
    let root_pid = crate::platform::window_process_id(target);
    let actual_focus_pid = crate::platform::window_process_id(focus.0 as isize);
    root_pid != 0 && (actual_focus_pid == root_pid || actual_focus_pid == focus_pid)
}

fn allowed_uia_owner(owner_pid: u32, root_pid: u32, focus_pid: u32) -> bool {
    if accepted_process_owner(root_pid, focus_pid, owner_pid, None, false) {
        return true;
    }
    let Some(parent_pid) = process_parent_id(owner_pid) else {
        return false;
    };
    let install_pid = if parent_pid == root_pid {
        root_pid
    } else if parent_pid == focus_pid {
        focus_pid
    } else {
        return false;
    };
    accepted_process_owner(
        root_pid,
        focus_pid,
        owner_pid,
        Some(parent_pid),
        same_install_directory(install_pid, owner_pid),
    )
}

pub(super) fn uia_element_belongs_to_target(
    element: &windows::Win32::UI::Accessibility::IUIAutomationElement,
    target: isize,
    focus_pid: u32,
    expired: &impl Fn() -> bool,
) -> bool {
    if expired() || target == 0 || crate::platform::foreground_window() != target {
        return false;
    }
    let Ok(owner_pid) = (unsafe { element.CurrentProcessId() }) else {
        return false;
    };
    let root_pid = crate::platform::window_process_id(target);
    if !allowed_uia_owner(owner_pid as u32, root_pid, focus_pid) {
        return false;
    }
    !expired() && crate::platform::foreground_window() == target
}

fn focused_accessible(target: isize) -> Result<Option<ComObject>, ()> {
    let mut pointer = std::ptr::null_mut();
    unsafe {
        AccessibleObjectFromWindow(
            HWND(target as *mut _),
            OBJID_CLIENT.0 as u32,
            &IID_ACCESSIBLE,
            &mut pointer,
        )
        .map_err(|_| ())?;
    }
    if pointer.is_null() {
        return Ok(None);
    }
    let root = unsafe { IAccessible::from_raw(pointer) };
    let Some(focused) = FocusInfo::read(&root) else {
        return Ok(None);
    };
    if focused.state & STATE_PROTECTED != 0 {
        return Err(());
    }
    let focused_node = match focused.node {
        FocusedNode::Dispatch(dispatch) => dispatch,
        FocusedNode::RootChild(0) => ComObject::from_raw(root.clone().into_raw()).ok_or(())?,
        FocusedNode::RootChild(child) => {
            let child = OwnedVariant(child_variant(child));
            let dispatch = unsafe { root.get_accChild(&child.0).map_err(|_| ())? };
            ComObject::from_raw(dispatch.into_raw()).ok_or(())?
        }
    };
    drop(root);
    Ok(Some(focused_node))
}

fn read_selected_range(accessible: &ComObject, deadline: Instant) -> Option<(String, i32, i32)> {
    let accessible_interface = unsafe { IAccessible::from_raw_borrowed(&accessible.0) }?;
    let service = accessible_interface.cast::<IServiceProvider>().ok()?;
    let service_object = ComObject::from_raw(service.as_raw())?;
    let add_ref: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { service_object.call(1) };
    unsafe { add_ref(service_object.0) };
    let query_service: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        *const GUID,
        *mut *mut c_void,
    ) -> i32 = unsafe { service_object.call(3) };
    let mut text_pointer = std::ptr::null_mut();
    if Instant::now() >= deadline
        || unsafe {
            query_service(
                service_object.0,
                &IID_ACCESSIBLE,
                &IID_ACCESSIBLE_TEXT,
                &mut text_pointer,
            )
        } < 0
    {
        return None;
    }
    let text = ComObject::from_raw(text_pointer)?;
    let selection_count: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32 =
        unsafe { text.call(7) };
    let get_selection: unsafe extern "system" fn(*mut c_void, i32, *mut i32, *mut i32) -> i32 =
        unsafe { text.call(9) };
    let get_text: unsafe extern "system" fn(*mut c_void, i32, i32, *mut *mut u16) -> i32 =
        unsafe { text.call(10) };
    let mut count = 0;
    if Instant::now() >= deadline || unsafe { selection_count(text.0, &mut count) } < 0 {
        return None;
    }
    let mut start = -1;
    let mut end = -1;
    if unsafe { get_selection(text.0, 0, &mut start, &mut end) } < 0 {
        return None;
    }
    let (start, end) = selection_bounds(count, start, end, crate::translate::MAX_INPUT_RUNES + 16)?;
    if Instant::now() >= deadline {
        return None;
    }
    let mut value = std::ptr::null_mut();
    if unsafe { get_text(text.0, start, end, &mut value) } < 0 || value.is_null() {
        return None;
    }
    let length = unsafe { SysStringLen(value) } as usize;
    let range = unsafe { std::slice::from_raw_parts(value, length) };
    let selected = (length == (end - start) as usize)
        .then(|| String::from_utf16(range).ok())
        .flatten();
    unsafe { SysFreeString(value) };
    selected
        .filter(|value| !value.trim().is_empty() && Instant::now() < deadline)
        .map(|value| (value, start, end))
}

pub(super) fn capture(
    target: isize,
    focus_pid: u32,
    cancelled: &CaptureCancellation,
    deadline: Instant,
    protected: &AtomicBool,
) -> Option<String> {
    if cancelled.is_cancelled() || !belongs_to_target(target, focus_pid) {
        return None;
    }
    let accessible = match focused_accessible(target) {
        Ok(Some(accessible)) => accessible,
        Err(()) => {
            protected.store(true, std::sync::atomic::Ordering::Release);
            return None;
        }
        Ok(None) => return None,
    };
    if cancelled.is_cancelled() || Instant::now() >= deadline {
        return None;
    }
    let focused = unsafe { IAccessible::from_raw_borrowed(&accessible.0) }?;
    let before = FocusInfo::read(focused)?;
    if before.state & STATE_PROTECTED != 0 {
        protected.store(true, std::sync::atomic::Ordering::Release);
        return None;
    }
    let first = read_selected_range(&accessible, deadline)?;
    let second = read_selected_range(&accessible, deadline)?;
    if first != second {
        return None;
    }
    if cancelled.is_cancelled()
        || Instant::now() >= deadline
        || !belongs_to_target(target, focus_pid)
    {
        return None;
    }
    let after = FocusInfo::read(focused)?;
    (after.state & STATE_PROTECTED == 0 && before.same_source(&after)).then_some(first.0)
}

#[cfg(test)]
mod tests {
    use super::{accepted_process_owner, selection_bounds};

    #[test]
    fn selection_bounds_rejects_ranges_without_one_bounded_selection() {
        assert_eq!(selection_bounds(1, 4, 9, 5), Some((4, 9)));
        assert_eq!(selection_bounds(0, 4, 9, 5), None);
        assert_eq!(selection_bounds(2, 4, 9, 5), None);
        assert_eq!(selection_bounds(1, -1, 9, 10), None);
        assert_eq!(selection_bounds(1, 4, 4, 10), None);
        assert_eq!(selection_bounds(1, 4, 15, 10), None);
    }

    #[test]
    fn auxiliary_processes_require_direct_parent_and_matching_install_directory() {
        assert!(accepted_process_owner(10, 0, 10, None, false));
        assert!(accepted_process_owner(10, 12, 12, Some(10), false));
        assert!(accepted_process_owner(10, 0, 12, Some(10), true));
        assert!(!accepted_process_owner(10, 0, 12, Some(10), false));
        assert!(!accepted_process_owner(10, 0, 12, Some(11), true));
        assert!(!accepted_process_owner(0, 12, 12, None, false));
        assert!(!accepted_process_owner(10, 0, 0, Some(10), true));
    }
}
