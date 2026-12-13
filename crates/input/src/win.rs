//! Windows backend: `SendInput` injection, low-level hooks for capture,
//! clipboard listener window, monitor enumeration.
//!
//! Limits (documented in PLATFORM_COMPATIBILITY.md): no input on the secure
//! desktop (UAC prompts, lock screen, Ctrl+Alt+Del); injection into elevated
//! windows is blocked by UIPI unless the agent itself runs elevated.
#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{GlobalFree, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    SendInput,
};
use windows_sys::Win32::UI::Shell::DragQueryFileW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos, GetMessageW,
    GetSystemMetrics, HWND_MESSAGE, KBDLLHOOKSTRUCT, KillTimer, MSG, MSLLHOOKSTRUCT, PostMessageW,
    PostThreadMessageW, RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SetCursorPos, SetTimer, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_CLIPBOARDUPDATE, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW,
};

use crate::backend::*;
use crate::event::{BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE, InputEvent};
use crate::keymap;
use crate::layout::{Desktop, Rect, Zone};

/// Marks input we inject so our own capture hooks ignore it.
const MAGIC: usize = 0x4E4F_4F53; // "NOOS"
const CF_UNICODETEXT: u32 = 13;
const VK_NUMLOCK: u32 = 0x90;
const VK_PAUSE: u32 = 0x13;
const HID_NUMLOCK: u32 = 0x53;
const HID_PAUSE: u32 = 0x48;
const LLKHF_EXTENDED: u32 = 0x01;
const LLKHF_UP: u32 = 0x80;
const LLKHF_INJECTED: u32 = 0x10;
/// Modifiers whose held state is carried across the edge: (VK, HID usage,
/// scan code with 0xE000 for extended keys).
const MODIFIERS: [(i32, u32, u16); 8] = [
    (0xA2, 0xE0, 0x1D),   // Left Ctrl
    (0xA0, 0xE1, 0x2A),   // Left Shift
    (0xA4, 0xE2, 0x38),   // Left Alt
    (0x5B, 0xE3, 0xE05B), // Left Win
    (0xA3, 0xE4, 0xE01D), // Right Ctrl
    (0xA1, 0xE5, 0x36),   // Right Shift
    (0xA5, 0xE6, 0xE038), // Right Alt
    (0x5C, 0xE7, 0xE05C), // Right Win
];
/// Hook callbacks seen (any event); the watchdog compares it with cursor moves.
static HOOK_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const WATCHDOG_TIMER_MS: u32 = 2000;
const XBUTTON1: u16 = 1;
const WHEEL_DELTA: i32 = 120;

pub struct WindowsPlatform;

impl WindowsPlatform {
    pub fn new() -> Self {
        // Physical pixels everywhere (monitor rects, hook points, cursor).
        // SAFETY: plain Win32 call with a predefined constant.
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        Self
    }
}

impl Default for WindowsPlatform {
    fn default() -> Self {
        Self::new()
    }
}

fn channels<C, E>() -> (
    mpsc::Sender<C>,
    mpsc::Receiver<C>,
    mpsc::Sender<E>,
    mpsc::Receiver<E>,
) {
    let (c1, c2) = mpsc::channel(CHANNEL_CAPACITY);
    let (e1, e2) = mpsc::channel(CHANNEL_CAPACITY);
    (c1, c2, e1, e2)
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<(), InputError> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .map(|_| ())
        .map_err(|e| InputError::Backend(e.to_string()))
}

impl Platform for WindowsPlatform {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn displays(&self) -> Result<Desktop, InputError> {
        unsafe extern "system" fn cb(mon: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> i32 {
            // SAFETY: `data` is the &mut Vec passed below, valid during the call.
            let out = unsafe { &mut *(data as *mut Vec<Rect>) };
            // SAFETY: zeroed MONITORINFO with cbSize set is the documented input.
            let mut mi: MONITORINFO = unsafe { std::mem::zeroed() };
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            // SAFETY: `mon` comes from the enumeration.
            if unsafe { GetMonitorInfoW(mon, &mut mi) } != 0 {
                let r = mi.rcMonitor;
                out.push(Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top));
            }
            1
        }
        let mut v: Vec<Rect> = Vec::new();
        // SAFETY: the callback only runs during this call; `v` outlives it.
        unsafe {
            EnumDisplayMonitors(
                null_mut(),
                null(),
                Some(cb),
                &mut v as *mut Vec<Rect> as LPARAM,
            );
        }
        if v.is_empty() {
            return Err(InputError::Backend("no monitors found".into()));
        }
        Ok(Desktop::new(v))
    }

    fn start_inject(&self) -> Result<InjectHandle, InputError> {
        let (cmd, mut crx, etx, events) = channels::<InjectCmd, InjectEvent>();
        spawn("noosync-inject", move || {
            let _ = etx.blocking_send(InjectEvent::Ready { absolute: true });
            while let Some(InjectCmd::Events(evs)) = crx.blocking_recv() {
                let inputs: Vec<INPUT> = evs.iter().filter_map(to_input).collect();
                if !inputs.is_empty() {
                    // SAFETY: a valid slice of INPUT structures.
                    unsafe {
                        SendInput(
                            inputs.len() as u32,
                            inputs.as_ptr(),
                            std::mem::size_of::<INPUT>() as i32,
                        );
                    }
                }
            }
        })?;
        Ok(InjectHandle { cmd, events })
    }

    fn start_capture(&self) -> Result<CaptureHandle, InputError> {
        let (cmd, crx, etx, events) = channels::<CaptureCmd, CaptureEvent>();
        start_capture_threads(crx, etx)?;
        Ok(CaptureHandle { cmd, events })
    }

    fn start_clipboard(&self) -> Result<ClipboardHandle, InputError> {
        let (cmd, crx, etx, events) = channels::<ClipboardCmd, ClipboardEvent>();
        start_clipboard_threads(crx, etx)?;
        Ok(ClipboardHandle { cmd, events })
    }
}

// ================================================================= inject

fn mouse(dx: i32, dy: i32, data: i32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as _,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MAGIC,
            },
        },
    }
}

fn key(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MAGIC,
            },
        },
    }
}

fn to_input(ev: &InputEvent) -> Option<INPUT> {
    Some(match *ev {
        InputEvent::Motion { x, y, .. } => {
            // SAFETY: GetSystemMetrics has no preconditions.
            let (vx, vy, vw, vh) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                )
            };
            let nx = ((x - vx as f32) * 65535.0 / (vw - 1).max(1) as f32).round() as i32;
            let ny = ((y - vy as f32) * 65535.0 / (vh - 1).max(1) as f32).round() as i32;
            mouse(
                nx,
                ny,
                0,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            )
        }
        InputEvent::Button { code, pressed } => {
            let (down, up, data) = match code {
                BTN_LEFT => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                BTN_RIGHT => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                BTN_MIDDLE => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                BTN_SIDE => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
                BTN_EXTRA => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
                _ => return None,
            };
            mouse(0, 0, data, if pressed { down } else { up })
        }
        InputEvent::Scroll {
            discrete_x,
            discrete_y,
            dx,
            dy,
        } => {
            // Positive y scrolls down (towards the user) = negative wheel.
            let (vert, horiz) = if discrete_x != 0 || discrete_y != 0 {
                (-discrete_y * WHEEL_DELTA, discrete_x * WHEEL_DELTA)
            } else {
                // Smooth scrolling: about 15 px per detent.
                ((-dy * 8.0).round() as i32, (dx * 8.0).round() as i32)
            };
            if vert != 0 {
                mouse(0, 0, vert, MOUSEEVENTF_WHEEL)
            } else if horiz != 0 {
                mouse(0, 0, horiz, MOUSEEVENTF_HWHEEL)
            } else {
                return None;
            }
        }
        InputEvent::Key { usage, pressed } => {
            let up = if pressed { 0 } else { KEYEVENTF_KEYUP };
            match usage {
                HID_NUMLOCK => key(VK_NUMLOCK as u16, 0x45, KEYEVENTF_EXTENDEDKEY | up),
                HID_PAUSE => key(VK_PAUSE as u16, 0x45, up),
                _ => {
                    let scan = keymap::win_scan_from_hid(usage)?;
                    let ext = if scan & 0xE000 != 0 {
                        KEYEVENTF_EXTENDEDKEY
                    } else {
                        0
                    };
                    key(0, (scan & 0xFF) as u16, KEYEVENTF_SCANCODE | ext | up)
                }
            }
        }
    })
}

// ================================================================ capture

struct CapState {
    generation: u64,
    tx: mpsc::Sender<CaptureEvent>,
    desktop: Desktop,
    zones: Vec<Zone>,
    active: bool,
    /// Where the cursor is parked while captured; deltas are measured from it.
    anchor: (i32, i32),
    wheel_y: i32,
    wheel_x: i32,
}

static CAPTURE: Mutex<Option<CapState>> = Mutex::new(None);
static GENERATION: Mutex<u64> = Mutex::new(0);

fn start_capture_threads(
    mut crx: mpsc::Receiver<CaptureCmd>,
    etx: mpsc::Sender<CaptureEvent>,
) -> Result<(), InputError> {
    let generation = {
        let mut g = GENERATION.lock().unwrap_or_else(|e| e.into_inner());
        *g += 1;
        *g
    };
    *CAPTURE.lock().unwrap_or_else(|e| e.into_inner()) = Some(CapState {
        generation,
        tx: etx.clone(),
        desktop: Desktop::default(),
        zones: Vec::new(),
        active: false,
        anchor: (0, 0),
        wheel_y: 0,
        wheel_x: 0,
    });
    crate::win_catcher::start();
    let (tid_tx, tid_rx) = std::sync::mpsc::channel::<u32>();
    let hook_etx = etx.clone();
    spawn("noosync-hooks", move || {
        // SAFETY: hooks are installed and removed on this thread, which runs
        // the message loop they require.
        unsafe {
            let hmod = GetModuleHandleW(null());
            let mut mh = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hmod, 0);
            let mut kh = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hmod, 0);
            let _ = tid_tx.send(GetCurrentThreadId());
            if mh.is_null() || kh.is_null() {
                let _ = hook_etx
                    .blocking_send(CaptureEvent::Failed("could not install input hooks".into()));
            }
            // Watchdog: Windows silently removes a low-level hook whose
            // callback once took too long (LowLevelHooksTimeout). If the
            // cursor moved but no callback came, install the hooks again.
            let timer = SetTimer(null_mut(), 0, WATCHDOG_TIMER_MS, None);
            let mut last_calls = HOOK_CALLS.load(std::sync::atomic::Ordering::Relaxed);
            let mut last_pos = POINT { x: 0, y: 0 };
            GetCursorPos(&mut last_pos);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                if msg.message == WM_TIMER && msg.hwnd.is_null() {
                    let calls = HOOK_CALLS.load(std::sync::atomic::Ordering::Relaxed);
                    let mut pos = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut pos);
                    let moved = pos.x != last_pos.x || pos.y != last_pos.y;
                    if moved && calls == last_calls {
                        tracing::warn!(
                            "input hooks stopped receiving events; installing them again"
                        );
                        if !mh.is_null() {
                            UnhookWindowsHookEx(mh);
                        }
                        if !kh.is_null() {
                            UnhookWindowsHookEx(kh);
                        }
                        mh = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hmod, 0);
                        kh = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hmod, 0);
                    }
                    last_calls = calls;
                    last_pos = pos;
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if timer != 0 {
                KillTimer(null_mut(), timer);
            }
            if !mh.is_null() {
                UnhookWindowsHookEx(mh);
            }
            if !kh.is_null() {
                UnhookWindowsHookEx(kh);
            }
        }
    })?;
    let hook_tid = tid_rx
        .recv()
        .map_err(|_| InputError::Backend("hook thread did not start".into()))?;
    spawn("noosync-capture", move || {
        while let Some(cmd) = crx.blocking_recv() {
            let mut g = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
            let Some(st) = g.as_mut().filter(|s| s.generation == generation) else {
                break;
            };
            match cmd {
                CaptureCmd::Arm { desktop, zones } => {
                    st.desktop = desktop;
                    st.zones = zones;
                    let _ = etx.try_send(CaptureEvent::Armed);
                }
                CaptureCmd::Release { x, y } => {
                    st.active = false;
                    // SAFETY: no preconditions.
                    unsafe {
                        SetCursorPos(x.round() as i32, y.round() as i32);
                    }
                }
                CaptureCmd::Disarm => {
                    st.zones.clear();
                    st.active = false;
                }
            }
        }
        // Handle dropped: give input back and stop the hook thread.
        let mut g = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|s| s.generation == generation) {
            *g = None;
        }
        drop(g);
        // SAFETY: posting WM_QUIT to a thread we created.
        unsafe {
            PostThreadMessageW(hook_tid, WM_QUIT, 0, 0);
        }
    })
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    HOOK_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if code >= 0 {
        // SAFETY: for WH_MOUSE_LL, lparam points to an MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        if info.dwExtraInfo != MAGIC
            && let Some(r) = on_mouse(wparam as u32, info)
        {
            return r;
        }
    }
    // SAFETY: forwarding the unmodified hook arguments.
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

/// `NOOSYNC_INPUT_TRACE=1`: print what the hook sees near the edges.
fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NOOSYNC_INPUT_TRACE").is_some())
}

fn on_mouse(msg: u32, info: &MSLLHOOKSTRUCT) -> Option<LRESULT> {
    let mut g = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    let st = g.as_mut()?;
    let POINT { x, y } = info.pt;
    if !st.active {
        if msg != WM_MOUSEMOVE {
            return None;
        }
        if trace_on() && (x <= 1 || y <= 1 || x >= 1900) {
            eprintln!(
                "noosync-input trace: move at ({x}, {y}) zones={:?} monitors={:?} hit={:?}",
                st.zones,
                st.desktop.monitors,
                st.desktop.zone_at(&st.zones, x as f32, y as f32)
            );
        }
        let edge = st.desktop.zone_at(&st.zones, x as f32, y as f32)?.edge;
        // Park the cursor in the middle of its monitor so deltas never clip.
        let mon = st
            .desktop
            .monitors
            .iter()
            .find(|m| x >= m.x && x <= m.x + m.w && y >= m.y && y <= m.y + m.h)
            .copied()
            .unwrap_or(Rect::new(x, y, 0, 0));
        // Left button held: maybe a file or link is being dragged. Offer the
        // edge catcher instead of crossing (a drop there goes across).
        if crate::win_catcher::left_button_down() {
            crate::win_catcher::show(edge, x, y, mon, st.tx.clone());
            return None;
        }
        st.anchor = (mon.x + mon.w / 2, mon.y + mon.h / 2);
        st.active = true;
        st.wheel_x = 0;
        st.wheel_y = 0;
        // SAFETY: no preconditions.
        unsafe {
            SetCursorPos(st.anchor.0, st.anchor.1);
        }
        let _ = st.tx.try_send(CaptureEvent::Activated {
            edge,
            x: x as f32,
            y: y as f32,
        });
        // Modifiers held while crossing (Ctrl+drag, Alt+Tab...) stay held
        // on the other device and are released here, so none gets stuck.
        let held: Vec<(u32, u16)> = MODIFIERS
            .iter()
            .filter(|(vk, _, _)| {
                // SAFETY: plain key state query.
                (unsafe { GetAsyncKeyState(*vk) } as u16 & 0x8000) != 0
            })
            .map(|&(_, usage, scan)| (usage, scan))
            .collect();
        if !held.is_empty() {
            for &(usage, _) in &held {
                let _ = st.tx.try_send(CaptureEvent::Input(InputEvent::Key {
                    usage,
                    pressed: true,
                }));
            }
            // Not from inside the hook: SendInput would re-enter it.
            std::thread::spawn(move || {
                let ups: Vec<INPUT> = held
                    .iter()
                    .map(|&(_, scan)| {
                        let ext = if scan & 0xE000 != 0 {
                            KEYEVENTF_EXTENDEDKEY
                        } else {
                            0
                        };
                        key(0, scan & 0xFF, KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP | ext)
                    })
                    .collect();
                // SAFETY: a valid array of INPUT structures.
                unsafe {
                    SendInput(
                        ups.len() as u32,
                        ups.as_ptr(),
                        std::mem::size_of::<INPUT>() as i32,
                    );
                }
            });
        }
        return Some(1);
    }
    let hi = (info.mouseData >> 16) as u16;
    let button = |code, pressed| Some(InputEvent::Button { code, pressed });
    let ev = match msg {
        WM_MOUSEMOVE => {
            let (dx, dy) = (x - st.anchor.0, y - st.anchor.1);
            (dx != 0 || dy != 0).then_some(InputEvent::Motion {
                dx: dx as f32,
                dy: dy as f32,
                x: 0.0,
                y: 0.0,
            })
        }
        WM_LBUTTONDOWN => button(BTN_LEFT, true),
        WM_LBUTTONUP => button(BTN_LEFT, false),
        WM_RBUTTONDOWN => button(BTN_RIGHT, true),
        WM_RBUTTONUP => button(BTN_RIGHT, false),
        WM_MBUTTONDOWN => button(BTN_MIDDLE, true),
        WM_MBUTTONUP => button(BTN_MIDDLE, false),
        WM_XBUTTONDOWN | WM_XBUTTONUP => button(
            if hi == XBUTTON1 { BTN_SIDE } else { BTN_EXTRA },
            msg == WM_XBUTTONDOWN,
        ),
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = i32::from(hi as i16);
            let (acc, vertical) = if msg == WM_MOUSEWHEEL {
                (&mut st.wheel_y, true)
            } else {
                (&mut st.wheel_x, false)
            };
            *acc += delta;
            let clicks = *acc / WHEEL_DELTA;
            *acc -= clicks * WHEEL_DELTA;
            let px = delta as f32 / WHEEL_DELTA as f32 * 15.0;
            Some(if vertical {
                InputEvent::Scroll {
                    dx: 0.0,
                    dy: -px,
                    discrete_x: 0,
                    discrete_y: -clicks,
                }
            } else {
                InputEvent::Scroll {
                    dx: px,
                    dy: 0.0,
                    discrete_x: clicks,
                    discrete_y: 0,
                }
            })
        }
        _ => None,
    };
    if let Some(ev) = ev {
        let _ = st.tx.try_send(CaptureEvent::Input(ev));
    }
    Some(1) // swallow: the local desktop does not see captured input
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    HOOK_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if code >= 0 {
        // SAFETY: for WH_KEYBOARD_LL, lparam points to a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if info.dwExtraInfo != MAGIC
            && let Some(r) = on_key(info)
        {
            return r;
        }
    }
    // SAFETY: forwarding the unmodified hook arguments.
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

fn on_key(info: &KBDLLHOOKSTRUCT) -> Option<LRESULT> {
    let mut g = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    let st = g.as_mut()?;
    if !st.active {
        return None;
    }
    // Keys synthesised by other programs (Unikey and other IMEs rewrite
    // what is typed) are not forwarded: the other device's own IME handles
    // typing there. They are still swallowed so nothing leaks locally.
    if info.flags & LLKHF_INJECTED != 0 {
        return Some(1);
    }
    let pressed = info.flags & LLKHF_UP == 0;
    // AltGr sends a fake Left Ctrl with scan code 0x21D first: drop it.
    let usage = if info.scanCode & 0x200 != 0 {
        None
    } else if info.vkCode == VK_NUMLOCK {
        Some(HID_NUMLOCK)
    } else if info.vkCode == VK_PAUSE {
        Some(HID_PAUSE)
    } else {
        keymap::hid_from_win_scan(info.scanCode & 0xFF, info.flags & LLKHF_EXTENDED != 0)
    };
    if let Some(usage) = usage {
        let _ = st
            .tx
            .try_send(CaptureEvent::Input(InputEvent::Key { usage, pressed }));
    }
    Some(1)
}

// ============================================================== clipboard

static CLIP_EVENTS: Mutex<Option<mpsc::Sender<ClipboardEvent>>> = Mutex::new(None);
static CLIP_PENDING: Mutex<VecDeque<ClipboardCmd>> = Mutex::new(VecDeque::new());
const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const MAX_IMAGE: usize = 15 * 1024 * 1024;
const MAX_FILES: u32 = 10_000;
const WM_SET_TEXT: u32 = WM_APP + 1;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn start_clipboard_threads(
    mut crx: mpsc::Receiver<ClipboardCmd>,
    etx: mpsc::Sender<ClipboardEvent>,
) -> Result<(), InputError> {
    *CLIP_EVENTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(etx.clone());
    let (hwnd_tx, hwnd_rx) = std::sync::mpsc::channel::<isize>();
    spawn("noosync-clipboard", move || {
        // SAFETY: a message-only window owned by this thread, which runs
        // its message loop.
        unsafe {
            let hmod = GetModuleHandleW(null());
            let class = wide("NoosyncClipboardListener");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(clip_wndproc),
                hInstance: hmod,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                hmod,
                null(),
            );
            if hwnd.is_null() || AddClipboardFormatListener(hwnd) == 0 {
                let _ = etx.blocking_send(ClipboardEvent::Failed(
                    "could not watch the clipboard".into(),
                ));
                let _ = hwnd_tx.send(0);
                return;
            }
            let _ = hwnd_tx.send(hwnd as isize);
            let _ = etx.blocking_send(ClipboardEvent::Ready);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    })?;
    let hwnd = hwnd_rx
        .recv()
        .map_err(|_| InputError::Backend("clipboard thread did not start".into()))?;
    if hwnd == 0 {
        return Ok(());
    }
    spawn("noosync-clipboard-cmd", move || {
        while let Some(cmd) = crx.blocking_recv() {
            CLIP_PENDING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(cmd);
            // SAFETY: the window lives as long as the clipboard thread.
            unsafe {
                PostMessageW(hwnd as HWND, WM_SET_TEXT, 0, 0);
            }
        }
    })
}

unsafe extern "system" fn clip_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            // SAFETY: called on the window's thread with its own handle.
            if let Some(ev) = unsafe { read_clipboard(hwnd) }
                && let Some(tx) = CLIP_EVENTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
            {
                let _ = tx.try_send(ev);
            }
            0
        }
        WM_SET_TEXT => {
            let pending: Vec<ClipboardCmd> = CLIP_PENDING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain(..)
                .collect();
            match pending.last() {
                // SAFETY (all three): as above.
                Some(ClipboardCmd::SetText(text)) => unsafe { write_text(hwnd, text) },
                Some(ClipboardCmd::SetImage { png, text }) => unsafe {
                    write_image(hwnd, png, text.as_deref())
                },
                Some(ClipboardCmd::SetFiles(files)) => unsafe { write_files(hwnd, files) },
                None => {}
            }
            0
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn open_clipboard(hwnd: HWND) -> bool {
    for _ in 0..10 {
        // SAFETY: hwnd is our window.
        if unsafe { OpenClipboard(hwnd) } != 0 {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

fn registered_format(name: &str) -> u32 {
    let w = wide(name);
    // SAFETY: a valid NUL-terminated wide string.
    unsafe { RegisterClipboardFormatW(w.as_ptr()) }
}

/// Copy a clipboard handle's bytes (at most `limit`).
///
/// # Safety
/// The clipboard must be open and `h` a global memory handle from it.
unsafe fn global_bytes(h: *mut core::ffi::c_void, limit: usize) -> Option<Vec<u8>> {
    // SAFETY: per the caller's contract.
    unsafe {
        let n = GlobalSize(h);
        if n == 0 || n > limit {
            return None;
        }
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, n).to_vec();
        GlobalUnlock(h);
        Some(v)
    }
}

/// What is on the clipboard: copied files, then an image, then text.
unsafe fn read_clipboard(hwnd: HWND) -> Option<ClipboardEvent> {
    // SAFETY: called on the window's thread.
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP) != 0
            && let Some(files) = read_files(hwnd)
        {
            return Some(ClipboardEvent::ChangedFiles(files));
        }
        let png = registered_format("PNG");
        if (IsClipboardFormatAvailable(png) != 0 || IsClipboardFormatAvailable(CF_DIB) != 0)
            && let Some(img) = read_image(hwnd, png)
        {
            // Office and similar apps put text next to the picture.
            let text = if IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 {
                read_text(hwnd)
            } else {
                None
            };
            return Some(ClipboardEvent::ChangedImage { png: img, text });
        }
        read_text(hwnd).map(ClipboardEvent::Changed)
    }
}

unsafe fn read_files(hwnd: HWND) -> Option<Vec<std::path::PathBuf>> {
    // SAFETY: standard clipboard protocol; DragQueryFileW on the HDROP.
    unsafe {
        if !open_clipboard(hwnd) {
            return None;
        }
        let h = GetClipboardData(CF_HDROP);
        let mut out = Vec::new();
        if !h.is_null() {
            let count = DragQueryFileW(h, u32::MAX, null_mut(), 0).min(MAX_FILES);
            for i in 0..count {
                let len = DragQueryFileW(h, i, null_mut(), 0);
                if len == 0 || len > 32_767 {
                    continue;
                }
                let mut buf = vec![0u16; len as usize + 1];
                let got = DragQueryFileW(h, i, buf.as_mut_ptr(), buf.len() as u32);
                buf.truncate(got as usize);
                out.push(std::path::PathBuf::from(String::from_utf16_lossy(&buf)));
            }
        }
        CloseClipboard();
        (!out.is_empty()).then_some(out)
    }
}

unsafe fn read_image(hwnd: HWND, png_format: u32) -> Option<Vec<u8>> {
    // SAFETY: standard clipboard protocol.
    unsafe {
        if !open_clipboard(hwnd) {
            return None;
        }
        let mut out = None;
        let h = GetClipboardData(png_format);
        if !h.is_null() {
            out = global_bytes(h, MAX_IMAGE).filter(|b| b.starts_with(b"\x89PNG"));
        }
        if out.is_none() {
            let h = GetClipboardData(CF_DIB);
            if !h.is_null() {
                out = global_bytes(h, 256 * 1024 * 1024).and_then(|d| dib_to_png(&d));
            }
        }
        CloseClipboard();
        out.filter(|b| b.len() <= MAX_IMAGE)
    }
}

/// CF_DIB (BITMAPINFOHEADER + pixels, 24 or 32 bits) to PNG.
fn dib_to_png(d: &[u8]) -> Option<Vec<u8>> {
    let u32_at = |o: usize| {
        d.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let header = u32_at(0)? as usize;
    let w = i32::from_le_bytes(d.get(4..8)?.try_into().ok()?);
    let h = i32::from_le_bytes(d.get(8..12)?.try_into().ok()?);
    let bpp = u16::from_le_bytes(d.get(14..16)?.try_into().ok()?);
    let compression = u32_at(16)?;
    let colors = u32_at(32)? as usize;
    if w <= 0 || h == 0 || w > 16384 || h.unsigned_abs() > 16384 || !(bpp == 24 || bpp == 32) {
        return None;
    }
    let (w, top_down, h) = (w as usize, h < 0, h.unsigned_abs() as usize);
    // BI_BITFIELDS with a 40-byte header: three masks follow it.
    let masks = if compression == 3 && header == 40 {
        12
    } else {
        0
    };
    if compression != 0 && compression != 3 {
        return None;
    }
    let offset = header + masks + colors * 4;
    let stride = (w * usize::from(bpp)).div_ceil(32) * 4;
    let px = d.get(offset..offset + stride * h)?;
    let step = usize::from(bpp / 8);
    let mut rgba = vec![0u8; w * h * 4];
    let mut any_alpha = false;
    for y in 0..h {
        let src = if top_down { y } else { h - 1 - y };
        let row = &px[src * stride..src * stride + w * step];
        for x in 0..w {
            let p = &row[x * step..x * step + step];
            let o = (y * w + x) * 4;
            rgba[o] = p[2];
            rgba[o + 1] = p[1];
            rgba[o + 2] = p[0];
            rgba[o + 3] = if step == 4 { p[3] } else { 255 };
            any_alpha |= step == 4 && p[3] != 0;
        }
    }
    // Most 32-bit DIBs leave alpha at zero: treat them as opaque.
    if step == 4 && !any_alpha {
        for a in rgba.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().ok()?;
        wr.write_image_data(&rgba).ok()?;
    }
    Some(out)
}

/// PNG to RGBA8 (width, height, pixels).
fn png_to_rgba(png_bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(png_bytes));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = dec.read_info().ok()?;
    let (w, h) = (r.info().width, r.info().height);
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return None;
    }
    let mut buf = vec![0u8; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    let data = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => data.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    Some((w, h, rgba))
}

/// Place `bytes` in a new global block and on the clipboard as `format`.
///
/// # Safety
/// The clipboard must be open (and emptied) by this thread.
unsafe fn set_global(format: u32, bytes: &[u8]) {
    // SAFETY: ownership passes to the system when SetClipboardData succeeds.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
        if h.is_null() {
            return;
        }
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            GlobalFree(h);
            return;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        GlobalUnlock(h);
        if SetClipboardData(format, h).is_null() {
            GlobalFree(h);
        }
    }
}

unsafe fn write_image(hwnd: HWND, png_bytes: &[u8], text: Option<&str>) {
    let Some((w, h, rgba)) = png_to_rgba(png_bytes) else {
        return;
    };
    // CF_DIB: BITMAPINFOHEADER + bottom-up BGRA rows.
    let mut dib = Vec::with_capacity(40 + rgba.len());
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(w as i32).to_le_bytes());
    dib.extend_from_slice(&(h as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib.extend_from_slice(&(w * h * 4).to_le_bytes());
    dib.extend_from_slice(&[0u8; 16]); // resolution, colours
    let row = w as usize * 4;
    for y in (0..h as usize).rev() {
        for p in rgba[y * row..(y + 1) * row].as_chunks::<4>().0 {
            dib.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    // SAFETY: standard clipboard protocol.
    unsafe {
        if !open_clipboard(hwnd) {
            return;
        }
        EmptyClipboard();
        // PNG first: browsers and editors prefer it (keeps transparency).
        set_global(registered_format("PNG"), png_bytes);
        set_global(CF_DIB, &dib);
        if let Some(t) = text {
            let w = wide(t);
            let bytes: Vec<u8> = w.iter().flat_map(|u| u.to_le_bytes()).collect();
            set_global(CF_UNICODETEXT, &bytes);
        }
        CloseClipboard();
    }
}

unsafe fn write_files(hwnd: HWND, files: &[std::path::PathBuf]) {
    // DROPFILES header, then NUL-terminated wide paths, then a final NUL.
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&20u32.to_le_bytes()); // pFiles: offset of the list
    bytes.extend_from_slice(&[0u8; 8]); // pt
    bytes.extend_from_slice(&0i32.to_le_bytes()); // fNC
    bytes.extend_from_slice(&1i32.to_le_bytes()); // fWide
    for f in files {
        for u in f.as_os_str().to_string_lossy().encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        bytes.extend_from_slice(&[0, 0]);
    }
    bytes.extend_from_slice(&[0, 0]);
    // SAFETY: standard clipboard protocol.
    unsafe {
        if !open_clipboard(hwnd) {
            return;
        }
        EmptyClipboard();
        set_global(CF_HDROP, &bytes);
        // Paste copies (DROPEFFECT_COPY), it does not move.
        set_global(
            registered_format("Preferred DropEffect"),
            &1u32.to_le_bytes(),
        );
        CloseClipboard();
    }
}

unsafe fn read_text(hwnd: HWND) -> Option<String> {
    // SAFETY: standard clipboard protocol: open, read, close.
    unsafe {
        if !open_clipboard(hwnd) {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        let mut out = None;
        if !h.is_null() {
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() {
                let mut n = 0usize;
                while n < 16 * 1024 * 1024 && *p.add(n) != 0 {
                    n += 1;
                }
                out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        out
    }
}

unsafe fn write_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    // SAFETY: standard clipboard protocol; ownership of the global memory
    // passes to the system when SetClipboardData succeeds.
    unsafe {
        if !open_clipboard(hwnd) {
            return;
        }
        EmptyClipboard();
        let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
        if !h.is_null() {
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                GlobalFree(h);
            } else {
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                GlobalUnlock(h);
                if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                    GlobalFree(h);
                }
            }
        }
        CloseClipboard();
    }
}
