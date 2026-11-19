//! Lightweight system-tray thread. All UI work happens in egui on the main
//! thread; this module only owns the tray icon and its popup menu.

use std::cell::RefCell;
use std::os::raw::c_int;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};

use crate::ffi::*;
use crate::util::{fill_wide, to_wide};

const CLASS_NAME: &str = "MemReductRustTray";
const TRAY_UID: u32 = 1337;
const TRAY_CALLBACK: u32 = WM_APP + 1;
const UPDATE_TIMER: usize = 2;

const IDM_CLEAN: usize = 1001;
const IDM_CLEAN_ALL: usize = 1002;
const IDM_EXIT: usize = 1024;

#[derive(Debug, Clone, Copy)]
pub enum TrayCmd {
    Clean,
    CleanAll,
    Exit,
}

#[derive(Debug, Clone, Default)]
pub struct TrayUpdate {
    pub percent: f64,
    pub level: usize,
    pub tip: String,
    pub message: Option<String>,
}

struct TrayState {
    nid: NOTIFYICONDATAW,
    icons: [HICON; 3],
    cmd_tx: Sender<TrayCmd>,
    update_rx: Receiver<TrayUpdate>,
    level: usize,
}

thread_local! {
    static STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

fn with_state<T>(f: impl FnOnce(&mut TrayState) -> T) -> T {
    STATE.with(|s| f(s.borrow_mut().as_mut().unwrap()))
}

unsafe fn make_icon(hmod: HINSTANCE, level: usize) -> HICON {
    const W: usize = 32;
    const H: usize = 32;
    let mut xor = [0u8; W * H * 4];
    let mut and_mask = [0u8; (W / 8) * H];
    let color: [u8; 3] = match level {
        0 => [0x00, 0x80, 0x40],
        1 => [0xFF, 0x80, 0x40],
        _ => [0xEC, 0x1C, 0x24],
    };

    for y in 0..H {
        for x in 0..W {
            let dx = x as i32 - 15;
            let dy = y as i32 - 15;
            let dist2 = dx * dx + dy * dy;
            let row = H - 1 - y;
            let idx = (row * W + x) * 4;
            if dist2 <= 15 * 15 {
                if dist2 > 11 * 11 {
                    xor[idx] = 0xFF;
                    xor[idx + 1] = 0xFF;
                    xor[idx + 2] = 0xFF;
                } else {
                    xor[idx] = color[2];
                    xor[idx + 1] = color[1];
                    xor[idx + 2] = color[0];
                }
                xor[idx + 3] = 0xFF;
            } else {
                xor[idx + 3] = 0;
                and_mask[row * (W / 8) + x / 8] |= 1 << (7 - (x % 8));
            }
        }
    }
    CreateIcon(hmod, W as c_int, H as c_int, 1, 32, xor.as_ptr(), and_mask.as_ptr())
}

unsafe fn append_item(menu: HMENU, flags: u32, id: usize, text: &str) {
    let wide = to_wide(text);
    AppendMenuW(
        menu,
        flags,
        id,
        if flags == MF_SEPARATOR { std::ptr::null() } else { wide.as_ptr() },
    );
}

unsafe fn show_menu(hwnd: HWND, sender: &Sender<TrayCmd>) {
    let menu = CreatePopupMenu();
    if menu == 0 {
        return;
    }
    append_item(menu, MF_STRING, IDM_CLEAN, "Clean memory");
    append_item(menu, MF_STRING, IDM_CLEAN_ALL, "Clean all regions");
    append_item(menu, MF_SEPARATOR, 0, "");
    append_item(menu, MF_STRING, IDM_EXIT, "Exit");

    let mut point = POINT::default();
    GetCursorPos(&mut point);
    SetForegroundWindow(hwnd);
    TrackPopupMenuEx(
        menu,
        TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RIGHTALIGN,
        point.x,
        point.y,
        hwnd,
        std::ptr::null_mut(),
    );
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
    let _ = sender;
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        TRAY_CALLBACK => {
            let mouse = (lparam as u32) & 0xFFFF;
            match mouse {
                WM_RBUTTONUP => {
                    let sender = with_state(|s| s.cmd_tx.clone());
                    show_menu(hwnd, &sender);
                }
                WM_LBUTTONUP => {
                    let sender = with_state(|s| s.cmd_tx.clone());
                    let _ = sender.send(TrayCmd::Clean);
                }
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            let id = (wparam as usize) & 0xFFFF;
            let sender = with_state(|s| s.cmd_tx.clone());
            match id {
                IDM_CLEAN => { let _ = sender.send(TrayCmd::Clean); }
                IDM_CLEAN_ALL => { let _ = sender.send(TrayCmd::CleanAll); }
                IDM_EXIT => { let _ = sender.send(TrayCmd::Exit); }
                _ => {}
            }
            0
        }
        WM_TIMER => {
            if wparam == UPDATE_TIMER {
                with_state(|s| loop {
                    match s.update_rx.try_recv() {
                        Ok(update) => {
                            s.level = update.level;
                            s.nid.hIcon = s.icons[update.level.min(2)];
                            fill_wide(&mut s.nid.szTip, &update.tip);
                            let mut flags = NIF_ICON | NIF_TIP;
                            if let Some(message) = update.message {
                                fill_wide(&mut s.nid.szInfoTitle, "Mem Reduct");
                                fill_wide(&mut s.nid.szInfo, &message);
                                s.nid.dwInfoFlags = NIIF_INFO;
                                s.nid.uTimeout = 4000;
                                flags |= NIF_INFO;
                            }
                            s.nid.uFlags = flags;
                            Shell_NotifyIconW(NIM_MODIFY, &mut s.nid);
                            s.nid.uFlags = 0;
                            s.nid.szInfo[0] = 0;
                        }
                        Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                    }
                });
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

/// Start the tray thread. It owns its message loop and exits with the process.
pub fn spawn(update_rx: Receiver<TrayUpdate>, cmd_tx: Sender<TrayCmd>) {
    std::thread::spawn(move || unsafe {
        let hmod = GetModuleHandleW(std::ptr::null());
        let class_name = to_wide(CLASS_NAME);

        let mut wc = WNDCLASSW::default();
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = hmod;
        wc.lpszClassName = class_name.as_ptr();
        if RegisterClassW(&wc) == 0 && std::io::Error::last_os_error().raw_os_error() != Some(1410) {
            return;
        }

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            to_wide("Mem Reduct").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            0,
            hmod,
            std::ptr::null_mut(),
        );
        if hwnd == 0 {
            return;
        }

        let icons = [make_icon(hmod, 0), make_icon(hmod, 1), make_icon(hmod, 2)];
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = TRAY_CALLBACK;
        nid.hIcon = icons[0];
        fill_wide(&mut nid.szTip, "Mem Reduct");

        STATE.with(|s| {
            *s.borrow_mut() = Some(TrayState {
                nid,
                icons,
                cmd_tx: cmd_tx.clone(),
                update_rx,
                level: 0,
            });
        });

        if Shell_NotifyIconW(NIM_ADD, &mut with_state(|s| s.nid)) == 0 {
            DestroyWindow(hwnd);
            return;
        }

        SetTimer(hwnd, UPDATE_TIMER, 500, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        with_state(|s| {
            s.nid.uFlags = 0;
            Shell_NotifyIconW(NIM_DELETE, &mut s.nid);
            for icon in &s.icons {
                DestroyIcon(*icon);
            }
        });
        KillTimer(hwnd, UPDATE_TIMER);
        DestroyWindow(hwnd);
    });
}
