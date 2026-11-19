//! Raw Windows / NT API bindings used by Mem Reduct.
//!
//! The original application is written in C and relies on undocumented
//! Native API calls (`NtSetSystemInformation`) to purge the working sets,
//! standby lists and other memory lists.  To stay close to the original we
//! declare those functions directly instead of pulling in a large crate.

#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals, dead_code)]

use std::ffi::c_void;
use std::os::raw::{c_int, c_uchar};

// ---------------------------------------------------------------------------
// Common Win32 types
// ---------------------------------------------------------------------------

pub type BOOL = c_int;
pub type HANDLE = isize;
pub type HWND = isize;
pub type HICON = isize;
pub type HCURSOR = isize;
pub type HMENU = isize;
pub type HINSTANCE = isize;
pub type HMODULE = isize;
pub type ATOM = u16;
pub type WPARAM = usize;
pub type LPARAM = isize;
pub type LRESULT = isize;
pub type UINT_PTR = usize;

pub type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

pub const TRUE: BOOL = 1;
pub const FALSE: BOOL = 0;

pub const HWND_MESSAGE: HWND = -3;
pub const INVALID_HANDLE_VALUE: HANDLE = -1;

// NTSTATUS success test
#[inline]
pub fn nt_success(status: i32) -> bool {
    status >= 0
}

// ---------------------------------------------------------------------------
// Structures
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MSG {
    pub hwnd: HWND,
    pub message: u32,
    pub wParam: WPARAM,
    pub lParam: LPARAM,
    pub time: u32,
    pub pt: POINT,
}

impl Default for MSG {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WNDCLASSW {
    pub style: u32,
    pub lpfnWndProc: Option<WndProc>,
    pub cbClsExtra: c_int,
    pub cbWndExtra: c_int,
    pub hInstance: HINSTANCE,
    pub hIcon: HICON,
    pub hCursor: HCURSOR,
    pub hbrBackground: isize,
    pub lpszMenuName: *const u16,
    pub lpszClassName: *const u16,
}

impl Default for WNDCLASSW {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MEMORYSTATUSEX {
    pub dwLength: u32,
    pub dwMemoryLoad: u32,
    pub ullTotalPhys: u64,
    pub ullAvailPhys: u64,
    pub ullTotalPageFile: u64,
    pub ullAvailPageFile: u64,
    pub ullTotalVirtual: u64,
    pub ullAvailVirtual: u64,
    pub ullAvailExtendedVirtual: u64,
}

/// `SYSTEM_FILECACHE_INFORMATION` - used both for querying and for setting
/// the system file cache working-set limits.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SYSTEM_FILECACHE_INFORMATION {
    pub CurrentSize: usize,
    pub PeakSize: usize,
    pub PageFaultCount: u32,
    pub MinimumWorkingSet: usize,
    pub MaximumWorkingSet: usize,
    pub CurrentSizeIncludingTransitionInPages: usize,
    pub PeakSizeIncludingTransitionInPages: usize,
    pub TransitionRePurposeCount: u32,
    pub Flags: u32,
}

/// `MEMORY_COMBINE_INFORMATION_EX` - argument for
/// `SystemCombinePhysicalMemoryInformation` (Windows 10+).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MEMORY_COMBINE_INFORMATION_EX {
    pub Handle: HANDLE,
    pub PagesCombined: usize,
    pub Flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LUID {
    pub LowPart: u32,
    pub HighPart: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LUID_AND_ATTRIBUTES {
    pub Luid: LUID,
    pub Attributes: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TOKEN_PRIVILEGES {
    pub PrivilegeCount: u32,
    pub Privileges: [LUID_AND_ATTRIBUTES; 1],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GUID {
    pub Data1: u32,
    pub Data2: u16,
    pub Data3: u16,
    pub Data4: [u8; 8],
}

/// `NOTIFYICONDATAW`.  `cbSize` must be initialised with
/// `size_of::<NOTIFYICONDATAW>()`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NOTIFYICONDATAW {
    pub cbSize: u32,
    pub hWnd: HWND,
    pub uID: u32,
    pub uFlags: u32,
    pub uCallbackMessage: u32,
    pub hIcon: HICON,
    pub szTip: [u16; 128],
    pub dwState: u32,
    pub dwStateMask: u32,
    pub szInfo: [u16; 256],
    pub uTimeout: u32,
    pub szInfoTitle: [u16; 64],
    pub dwInfoFlags: u32,
    pub guidItem: GUID,
    pub hBalloonIcon: HICON,
}

impl Default for NOTIFYICONDATAW {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RTL_OSVERSIONINFOW {
    pub dwOSVersionInfoSize: u32,
    pub dwMajorVersion: u32,
    pub dwMinorVersion: u32,
    pub dwBuildNumber: u32,
    pub dwPlatformId: u32,
    pub szCSDVersion: [u16; 128],
}

impl Default for RTL_OSVERSIONINFOW {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

// SYSTEM_INFORMATION_CLASS values
pub const SystemBasicInformation: u32 = 0;
pub const SystemPerformanceInformation: u32 = 2;
pub const SystemFileCacheInformation: u32 = 21;
pub const SystemMemoryListInformation: u32 = 80;
pub const SystemFileCacheInformationEx: u32 = 81;
pub const SystemCombinePhysicalMemoryInformation: u32 = 130;
pub const SystemRegistryReconciliationInformation: u32 = 155;

// SYSTEM_MEMORY_LIST_COMMAND values
pub const MemoryEmptyWorkingSets: i32 = 2;
pub const MemoryFlushModifiedList: i32 = 3;
pub const MemoryPurgeStandbyList: i32 = 4;
pub const MemoryPurgeLowPriorityStandbyList: i32 = 5;

// Token / privilege
pub const TOKEN_QUERY: u32 = 0x0008;
pub const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
pub const TokenElevation: u32 = 20;
pub const SE_PRIVILEGE_ENABLED: u32 = 0x0002;

// File access / creation
pub const GENERIC_WRITE: u32 = 0x4000_0000;
pub const FILE_READ_ATTRIBUTES: u32 = 0x0080;
pub const FILE_WRITE_DATA: u32 = 0x0002;
pub const FILE_SHARE_READ: u32 = 0x0000_0001;
pub const FILE_SHARE_WRITE: u32 = 0x0000_0002;
pub const OPEN_EXISTING: u32 = 3;
pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
pub const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;

// Tray / window messages
pub const WM_APP: u32 = 0x8000;
pub const TRAY_CALLBACK: u32 = WM_APP + 1;
pub const WM_NULL: u32 = 0x0000;
pub const WM_DESTROY: u32 = 0x0002;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_COMMAND: u32 = 0x0111;
pub const WM_TIMER: u32 = 0x0113;

// Shell_NotifyIcon
pub const NIM_ADD: u32 = 0x0000_0000;
pub const NIM_MODIFY: u32 = 0x0000_0001;
pub const NIM_DELETE: u32 = 0x0000_0002;
pub const NIF_MESSAGE: u32 = 0x0000_0001;
pub const NIF_ICON: u32 = 0x0000_0002;
pub const NIF_TIP: u32 = 0x0000_0004;
pub const NIF_INFO: u32 = 0x0000_0010;
pub const NIIF_NONE: u32 = 0x0000_0000;
pub const NIIF_INFO: u32 = 0x0000_0001;
pub const NIIF_WARNING: u32 = 0x0000_0002;
pub const NIIF_ERROR: u32 = 0x0000_0003;
pub const NIIF_NOSOUND: u32 = 0x0000_0010;

// Popup menu flags
pub const MF_BYCOMMAND: u32 = 0x0000_0000;
pub const MF_STRING: u32 = 0x0000_0000;
pub const MF_SEPARATOR: u32 = 0x0000_0800;
pub const MF_CHECKED: u32 = 0x0000_0008;
pub const MF_UNCHECKED: u32 = 0x0000_0000;
pub const MF_POPUP: u32 = 0x0000_0010;
pub const TPM_RIGHTBUTTON: u32 = 0x0000_0002;
pub const TPM_BOTTOMALIGN: u32 = 0x0000_0020;
pub const TPM_RIGHTALIGN: u32 = 0x0000_0008;

pub const IDC_ARROW: usize = 32512;
pub const SW_HIDE: c_int = 0;
pub const SW_SHOWNORMAL: c_int = 1;
pub const SW_SHOW: c_int = 5;

// Window styles
pub const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
pub const WS_VISIBLE: u32 = 0x1000_0000;
pub const WS_CHILD: u32 = 0x4000_0000;
pub const WS_TABSTOP: u32 = 0x0001_0000;
pub const WS_BORDER: u32 = 0x0080_0000;
pub const WS_EX_CLIENTEDGE: u32 = 0x0000_0200;
pub const CW_USEDEFAULT: c_int = i32::MIN;

// Control styles
pub const BS_PUSHBUTTON: u32 = 0x0000_0000;
pub const BS_AUTOCHECKBOX: u32 = 0x0000_0003;
pub const ES_AUTOHSCROLL: u32 = 0x0000_0080;
pub const ES_NUMBER: u32 = 0x0000_2000;

// Window messages / misc
pub const WM_CREATE: u32 = 0x0001;
pub const WM_SIZE: u32 = 0x0005;
pub const WM_ERASEBKGND: u32 = 0x000E;
pub const WM_PAINT: u32 = 0x000F;
pub const WM_CLOSE: u32 = 0x0010;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_CTLCOLOREDIT: u32 = 0x0133;
pub const WM_SETFONT: u32 = 0x0030;
pub const BN_CLICKED: u16 = 0;
pub const EN_CHANGE: u16 = 0x0300;
pub const DEFAULT_GUI_FONT: c_int = 17;

// GDI / text drawing
pub const SRCCOPY: u32 = 0x00CC_0020;
pub const TRANSPARENT: c_int = 1;
pub const DT_LEFT: u32 = 0x0000_0000;
pub const DT_CENTER: u32 = 0x0000_0001;
pub const DT_RIGHT: u32 = 0x0000_0002;
pub const DT_VCENTER: u32 = 0x0000_0004;
pub const DT_SINGLELINE: u32 = 0x0000_0020;
pub const DT_NOPREFIX: u32 = 0x0000_0800;
pub const PS_SOLID: c_int = 0;
pub const DEFAULT_CHARSET: u8 = 1;
pub const CLEARTYPE_QUALITY: u8 = 5;
pub const FW_NORMAL: i32 = 400;
pub const FW_BOLD: i32 = 700;

// MessageBox
pub const MB_YESNO: u32 = 0x0000_0004;
pub const MB_ICONERROR: u32 = 0x0000_0010;
pub const MB_ICONWARNING: u32 = 0x0000_0030;
pub const MB_ICONINFORMATION: u32 = 0x0000_0040;
pub const IDYES: i32 = 6;
pub const IDNO: i32 = 7;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub struct PAINTSTRUCT {
    pub hdc: isize,
    pub fErase: BOOL,
    pub rcPaint: RECT,
    pub fRestore: BOOL,
    pub fIncUpdate: BOOL,
    pub rgbReserved: [u8; 32],
}

impl Default for PAINTSTRUCT {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

// ---------------------------------------------------------------------------
// Imported functions
// ---------------------------------------------------------------------------

#[link(name = "advapi32")]
extern "system" {
    pub fn OpenProcessToken(hProcess: HANDLE, dwDesiredAccess: u32, phToken: *mut HANDLE) -> BOOL;
    pub fn GetTokenInformation(
        TokenHandle: HANDLE,
        TokenInformationClass: u32,
        TokenInformation: *mut c_void,
        TokenInformationLength: u32,
        ReturnLength: *mut u32,
    ) -> BOOL;
    pub fn LookupPrivilegeValueW(
        lpSystemName: *const u16,
        lpName: *const u16,
        lpLuid: *mut LUID,
    ) -> BOOL;
    pub fn AdjustTokenPrivileges(
        TokenHandle: HANDLE,
        DisableAllPrivileges: BOOL,
        NewState: *const TOKEN_PRIVILEGES,
        BufferLength: u32,
        PreviousState: *mut TOKEN_PRIVILEGES,
        ReturnLength: *mut u32,
    ) -> BOOL;
}

#[link(name = "kernel32")]
extern "system" {
    pub fn GetCurrentProcess() -> HANDLE;
    pub fn GetModuleHandleW(lpModuleName: *const u16) -> HMODULE;
    pub fn CloseHandle(hObject: HANDLE) -> BOOL;
    pub fn GlobalMemoryStatusEx(lpBuffer: *mut MEMORYSTATUSEX) -> BOOL;
    pub fn GetLogicalDrives() -> u32;
    pub fn CreateFileW(
        lpFileName: *const u16,
        dwDesiredAccess: u32,
        dwShareMode: u32,
        lpSecurityAttributes: *mut c_void,
        dwCreationDisposition: u32,
        dwFlagsAndAttributes: u32,
        hTemplateFile: HANDLE,
    ) -> HANDLE;
    pub fn FlushFileBuffers(hFile: HANDLE) -> BOOL;
    pub fn GetTickCount64() -> u64;
    pub fn Sleep(dwMilliseconds: u32);
    pub fn GetLastError() -> u32;
}

#[link(name = "ntdll")]
extern "system" {
    pub fn NtSetSystemInformation(
        SystemInformationClass: u32,
        SystemInformation: *mut c_void,
        SystemInformationLength: u32,
    ) -> i32;
    pub fn NtQuerySystemInformation(
        SystemInformationClass: u32,
        SystemInformation: *mut c_void,
        SystemInformationLength: u32,
        ReturnLength: *mut u32,
    ) -> i32;
    pub fn RtlGetVersion(lpVersionInformation: *mut RTL_OSVERSIONINFOW) -> i32;
}

#[link(name = "user32")]
extern "system" {
    pub fn RegisterClassW(lpWndClass: *const WNDCLASSW) -> ATOM;
    pub fn CreateWindowExW(
        dwExStyle: u32,
        lpClassName: *const u16,
        lpWindowName: *const u16,
        dwStyle: u32,
        x: c_int,
        y: c_int,
        nWidth: c_int,
        nHeight: c_int,
        hWndParent: HWND,
        hMenu: HMENU,
        hInstance: HINSTANCE,
        lpParam: *mut c_void,
    ) -> HWND;
    pub fn DestroyWindow(hWnd: HWND) -> BOOL;
    pub fn DefWindowProcW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    pub fn GetMessageW(lpMsg: *mut MSG, hWnd: HWND, wMsgFilterMin: u32, wMsgFilterMax: u32) -> BOOL;
    pub fn TranslateMessage(lpMsg: *const MSG) -> BOOL;
    pub fn DispatchMessageW(lpMsg: *const MSG) -> LRESULT;
    pub fn PostQuitMessage(nExitCode: c_int);
    pub fn PostMessageW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> BOOL;
    pub fn SetForegroundWindow(hWnd: HWND) -> BOOL;
    pub fn CreatePopupMenu() -> HMENU;
    pub fn AppendMenuW(hMenu: HMENU, uFlags: u32, uIDNewItem: UINT_PTR, lpNewItem: *const u16) -> BOOL;
    pub fn InsertMenuW(
        hMenu: HMENU,
        uPosition: u32,
        uFlags: u32,
        uIDNewItem: UINT_PTR,
        lpNewItem: *const u16,
    ) -> BOOL;
    pub fn CheckMenuRadioItem(
        hMenu: HMENU,
        first: u32,
        last: u32,
        check: u32,
        flags: u32,
    ) -> BOOL;
    pub fn TrackPopupMenuEx(
        hMenu: HMENU,
        fuFlags: u32,
        x: c_int,
        y: c_int,
        hwnd: HWND,
        lptpm: *mut c_void,
    ) -> BOOL;
    pub fn GetCursorPos(lpPoint: *mut POINT) -> BOOL;
    pub fn DestroyMenu(hMenu: HMENU) -> BOOL;
    pub fn MessageBoxW(hWnd: HWND, lpText: *const u16, lpCaption: *const u16, uType: u32) -> c_int;
    pub fn LoadCursorW(hInstance: HINSTANCE, lpCursorName: *const u16) -> HCURSOR;
    pub fn CreateIcon(
        hInstance: HINSTANCE,
        nWidth: c_int,
        nHeight: c_int,
        cPlanes: c_uchar,
        cBitsPerPixel: c_uchar,
        lpbXORmask: *const c_uchar,
        lpbANDmask: *const c_uchar,
    ) -> HICON;
    pub fn DestroyIcon(hIcon: HICON) -> BOOL;
    pub fn SetTimer(hWnd: HWND, nIDEvent: UINT_PTR, uElapse: u32, lpTimerFunc: Option<unsafe extern "system" fn(HWND, u32, UINT_PTR, u32)>) -> UINT_PTR;
    pub fn KillTimer(hWnd: HWND, uIDEvent: UINT_PTR) -> BOOL;

    // Dialog / control helpers
    pub fn GetDlgItemTextW(hDlg: HWND, nIDDlgItem: c_int, lpString: *mut u16, nMaxCount: c_int) -> u32;
    pub fn SetDlgItemTextW(hDlg: HWND, nIDDlgItem: c_int, lpString: *const u16) -> BOOL;
    pub fn GetDlgItemInt(hDlg: HWND, nIDDlgItem: c_int, lpTranslated: *mut BOOL, bSigned: BOOL) -> u32;
    pub fn SetDlgItemInt(hDlg: HWND, nIDDlgItem: c_int, uValue: u32, bSigned: BOOL) -> u32;
    pub fn IsDlgButtonChecked(hDlg: HWND, nIDButton: c_int) -> u32;
    pub fn CheckDlgButton(hDlg: HWND, nIDButton: c_int, uCheck: u32) -> BOOL;
    pub fn SendMessageW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    pub fn ShowWindow(hWnd: HWND, nCmdShow: c_int) -> BOOL;
    pub fn InvalidateRect(hWnd: HWND, lpRect: *const RECT, bErase: BOOL) -> BOOL;

    // Painting (user32)
    pub fn BeginPaint(hWnd: HWND, lpPaint: *mut PAINTSTRUCT) -> isize;
    pub fn EndPaint(hWnd: HWND, lpPaint: *const PAINTSTRUCT) -> BOOL;
    pub fn FillRect(hDC: isize, lprc: *const RECT, hbr: isize) -> c_int;
}

#[link(name = "gdi32")]
extern "system" {
    pub fn GetStockObject(fnObject: c_int) -> isize;
    pub fn CreateSolidBrush(crColor: u32) -> isize;
    pub fn DeleteObject(hObject: isize) -> BOOL;
}

#[link(name = "shell32")]
extern "system" {
    pub fn Shell_NotifyIconW(dwMessage: u32, lpdata: *mut NOTIFYICONDATAW) -> BOOL;
    pub fn ShellExecuteW(
        hwnd: HWND,
        lpOperation: *const u16,
        lpFile: *const u16,
        lpParameters: *const u16,
        lpDirectory: *const u16,
        nShowCmd: c_int,
    ) -> isize;
}
