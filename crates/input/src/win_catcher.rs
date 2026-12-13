//! Edge catcher: when something is dragged (left button held) to an armed
//! screen edge, a small window appears under the pointer at that edge. If a
//! drag and drop is in progress, Windows offers it to that window; what is
//! dropped (files, a link or browser tab icon, text) goes to the device
//! beyond the edge. The pointer does not cross while the button is held.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DT_CENTER, DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW,
    EndPaint, FillRect, PAINTSTRUCT, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_TOPMOST, KillTimer,
    LWA_ALPHA, MSG, PostMessageW, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, WM_APP, WM_PAINT, WM_TIMER,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::backend::{CaptureEvent, DropData};
use crate::layout::{Edge, Rect};

const WM_SHOW: u32 = WM_APP + 20;
const TIMER_ID: usize = 7;
const W: i32 = 260;
const H: i32 = 90;

static HWND_VALUE: AtomicIsize = AtomicIsize::new(0);
static SHOWN: AtomicBool = AtomicBool::new(false);
static HOVERED: AtomicBool = AtomicBool::new(false);

struct Pending {
    edge: Edge,
    tx: mpsc::Sender<CaptureEvent>,
}

static CURRENT: Mutex<Option<Pending>> = Mutex::new(None);
static LABEL: Mutex<String> = Mutex::new(String::new());

/// Whether the left mouse button is down.
pub fn left_button_down() -> bool {
    // SAFETY: plain key state query.
    (unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) } as u16 & 0x8000) != 0
}

/// Show the catcher at `(x, y)` on `edge` of `monitor` (called from the
/// mouse hook: only posts a message).
pub fn show(edge: Edge, x: i32, y: i32, monitor: Rect, tx: mpsc::Sender<CaptureEvent>) {
    let h = HWND_VALUE.load(Ordering::Relaxed);
    if h == 0 || SHOWN.swap(true, Ordering::Relaxed) {
        return;
    }
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending { edge, tx });
    // The window touches the edge and is centred on the pointer, so the
    // pointer is inside it.
    let (wx, wy) = match edge {
        Edge::Left => (monitor.x, y - H / 2),
        Edge::Right => (monitor.x + monitor.w - W, y - H / 2),
        Edge::Top => (x - W / 2, monitor.y),
        Edge::Bottom => (x - W / 2, monitor.y + monitor.h - H),
    };
    let wx = wx.clamp(monitor.x, monitor.x + monitor.w - W);
    let wy = wy.clamp(monitor.y, monitor.y + monitor.h - H);
    let packed = ((wx as i64 & 0xFFFF_FFFF) << 32) | (wy as i64 & 0xFFFF_FFFF);
    // SAFETY: posting to our own window.
    unsafe {
        let _ = PostMessageW(
            Some(HWND(h as *mut _)),
            WM_SHOW,
            WPARAM(packed as usize),
            LPARAM(0),
        );
    }
}

/// Text shown in the catcher ("Drop here: send to …").
pub fn set_label(text: &str) {
    *LABEL.lock().unwrap_or_else(|e| e.into_inner()) = text.to_string();
}

fn hide(hwnd: HWND) {
    // SAFETY: our window, on its thread.
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_ID);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    HOVERED.store(false, Ordering::Relaxed);
    SHOWN.store(false, Ordering::Relaxed);
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SHOW => {
            let packed = wp.0 as i64;
            let (x, y) = ((packed >> 32) as i32, packed as i32);
            // SAFETY: our window, on its thread.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    W,
                    H,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                SetTimer(Some(hwnd), TIMER_ID, 150, None);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            // Button released without a drop on us (or no drag at all).
            if !left_button_down() && !HOVERED.load(Ordering::Relaxed) {
                hide(hwnd);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            // SAFETY: standard paint sequence on our window.
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut r = RECT {
                    left: 0,
                    top: 0,
                    right: W,
                    bottom: H,
                };
                let hot = HOVERED.load(Ordering::Relaxed);
                let brush = CreateSolidBrush(COLORREF(if hot { 0x00C07A2E } else { 0x00402818 }));
                FillRect(dc, &r, brush);
                let _ = DeleteObject(brush.into());
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00FFFFFF));
                let label = LABEL.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let mut text: Vec<u16> = if label.is_empty() {
                    "Drop here to send to the other device"
                        .encode_utf16()
                        .collect()
                } else {
                    label.encode_utf16().collect()
                };
                r.left += 10;
                r.right -= 10;
                DrawTextW(dc, &mut text, &mut r, DT_CENTER | DT_VCENTER | DT_WORDBREAK);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Start the catcher's thread (once per process).
pub fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("noosync-edge-catcher".into())
        .spawn(run);
}

fn run() {
    // SAFETY: OLE on this thread (drop targets need an STA with a message
    // loop); the window and its class belong to this thread.
    unsafe {
        if OleInitialize(None).is_err() {
            tracing::warn!("edge catcher: OLE unavailable; dragging across edges is off");
            return;
        }
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let class = w!("NoosyncEdgeCatcher");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class,
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            W,
            H,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            tracing::warn!("edge catcher: cannot create its window");
            return;
        };
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 215, LWA_ALPHA);
        let hover_hwnd = hwnd.0 as isize;
        let on_drop: crate::win_drop::DropFn = Arc::new(move |data: DropData, x, y| {
            if let Some(p) = CURRENT.lock().unwrap_or_else(|e| e.into_inner()).take() {
                tracing::info!(
                    files = data.files.len(),
                    url = data.url.is_some(),
                    text = data.text.is_some(),
                    "dropped on the edge catcher"
                );
                let _ = p.tx.try_send(CaptureEvent::Dropped {
                    edge: p.edge,
                    x: x as f32,
                    y: y as f32,
                    data,
                });
            }
            hide(HWND(hover_hwnd as *mut _));
        });
        let on_hover: crate::win_drop::HoverFn = Arc::new(move |over, _, _| {
            if HOVERED.swap(over, Ordering::Relaxed) != over {
                // Repaint with the "hot" colour.
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                    Some(HWND(hover_hwnd as *mut _)),
                    None,
                    true,
                );
            }
        });
        if let Err(e) = crate::win_drop::register(hwnd.0 as isize, on_drop, Some(on_hover)) {
            tracing::warn!("edge catcher: cannot accept drops ({e})");
            return;
        }
        HWND_VALUE.store(hwnd.0 as isize, Ordering::Relaxed);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}
