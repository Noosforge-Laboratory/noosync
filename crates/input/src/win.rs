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
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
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
static CLIP_PENDING: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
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
        while let Some(ClipboardCmd::SetText(text)) = crx.blocking_recv() {
            CLIP_PENDING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(text);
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
            if let Some(text) = unsafe { read_text(hwnd) }
                && let Some(tx) = CLIP_EVENTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
            {
                let _ = tx.try_send(ClipboardEvent::Changed(text));
            }
            0
        }
        WM_SET_TEXT => {
            let pending: Vec<String> = CLIP_PENDING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain(..)
                .collect();
            if let Some(text) = pending.last() {
                // SAFETY: as above.
                unsafe { write_text(hwnd, text) };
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
