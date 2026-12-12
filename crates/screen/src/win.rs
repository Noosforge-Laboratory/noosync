//! Windows screen capture with GDI (`BitBlt` of the whole virtual desktop
//! into a top-down 32-bit DIB section), with the mouse cursor drawn in.
//!
//! GDI works on every Windows version and session type the agent runs in,
//! without COM. DXGI Desktop Duplication (GPU copy, dirty rectangles) is the
//! planned faster path; this is the always-available baseline.
//! Limits: the secure desktop (UAC prompts, lock screen) cannot be captured
//! by a user-level process; those frames are simply not published.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo,
    GetSystemMetrics, ICONINFO, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

use crate::source::{Producer, SourceStatus};
use crate::{ScreenError, ScreenHandle, ScreenPlatform, ScreenSettings};

pub struct GdiCapture;

impl ScreenPlatform for GdiCapture {
    fn name(&self) -> &'static str {
        "windows-gdi"
    }

    fn start(&self, settings: ScreenSettings) -> Result<ScreenHandle, ScreenError> {
        let (handle, producer) = ScreenHandle::channel();
        std::thread::Builder::new()
            .name("noosync-gdi-capture".into())
            .spawn(move || run(producer, settings))
            .map_err(|e| ScreenError::Capture(e.to_string()))?;
        Ok(handle)
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Area {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn virtual_desktop() -> Area {
    // SAFETY: plain metric queries.
    unsafe {
        Area {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

/// GDI objects for one capture size; released on drop.
struct Surface {
    area: Area,
    screen: HDC,
    mem: HDC,
    dib: HBITMAP,
    old: *mut c_void,
    bits: *mut u8,
}

impl Surface {
    fn new(area: Area) -> Option<Self> {
        if area.w <= 0 || area.h <= 0 {
            return None;
        }
        // SAFETY: standard GDI object creation; every handle is checked and
        // released in Drop (or right here on failure).
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            if screen.is_null() {
                return None;
            }
            let mem = CreateCompatibleDC(screen);
            if mem.is_null() {
                ReleaseDC(std::ptr::null_mut(), screen);
                return None;
            }
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: area.w,
                biHeight: -area.h, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(
                screen,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if dib.is_null() || bits.is_null() {
                DeleteDC(mem);
                ReleaseDC(std::ptr::null_mut(), screen);
                return None;
            }
            let old = SelectObject(mem, dib);
            Some(Self {
                area,
                screen,
                mem,
                dib,
                old,
                bits: bits.cast(),
            })
        }
    }

    fn len(&self) -> usize {
        self.area.w as usize * self.area.h as usize * 4
    }

    /// Copy the screen (plus cursor) into the DIB. False if GDI refused
    /// (for example while the secure desktop is shown).
    fn grab(&self) -> bool {
        let a = self.area;
        // SAFETY: both DCs are valid for the lifetime of self.
        let ok = unsafe { BitBlt(self.mem, 0, 0, a.w, a.h, self.screen, a.x, a.y, SRCCOPY) } != 0;
        if ok {
            self.draw_cursor();
        }
        ok
    }

    fn draw_cursor(&self) {
        // SAFETY: CURSORINFO is initialised with its size; icon bitmaps
        // returned by GetIconInfo are owned by us and deleted.
        unsafe {
            let mut ci: CURSORINFO = std::mem::zeroed();
            ci.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
            if GetCursorInfo(&mut ci) == 0 || ci.flags & CURSOR_SHOWING == 0 || ci.hCursor.is_null()
            {
                return;
            }
            let mut ii: ICONINFO = std::mem::zeroed();
            let (hx, hy) = if GetIconInfo(ci.hCursor, &mut ii) != 0 {
                if !ii.hbmMask.is_null() {
                    DeleteObject(ii.hbmMask);
                }
                if !ii.hbmColor.is_null() {
                    DeleteObject(ii.hbmColor);
                }
                (ii.xHotspot as i32, ii.yHotspot as i32)
            } else {
                (0, 0)
            };
            DrawIconEx(
                self.mem,
                ci.ptScreenPos.x - self.area.x - hx,
                ci.ptScreenPos.y - self.area.y - hy,
                ci.hCursor,
                0,
                0,
                0,
                std::ptr::null_mut(),
                DI_NORMAL,
            );
        }
    }

    fn copy_out(&self) -> Vec<u8> {
        // SAFETY: the DIB section holds exactly w*h*4 bytes while selected.
        unsafe { std::slice::from_raw_parts(self.bits, self.len()) }.to_vec()
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: releasing exactly what `new` created.
        unsafe {
            SelectObject(self.mem, self.old);
            DeleteObject(self.dib);
            DeleteDC(self.mem);
            ReleaseDC(std::ptr::null_mut(), self.screen);
        }
    }
}

fn run(mut p: Producer, settings: ScreenSettings) {
    // SAFETY: process-wide DPI awareness so the capture is in physical pixels
    // (fails harmlessly if already set).
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let interval = Duration::from_secs_f32(1.0 / settings.max_fps.clamp(1.0, 120.0));
    let mut surface: Option<Surface> = None;
    let mut checked = Instant::now() - Duration::from_secs(10);
    let mut next = Instant::now();
    let mut started = false;
    while !p.stopped() {
        // Re-check the desktop size about once a second (monitor changes).
        if checked.elapsed() >= Duration::from_secs(1) || surface.is_none() {
            checked = Instant::now();
            let area = virtual_desktop();
            if surface.as_ref().is_none_or(|s| s.area != area) {
                surface = Surface::new(area);
            }
        }
        match surface.as_ref() {
            Some(s) if s.grab() => {
                if !started {
                    started = true;
                    p.status(SourceStatus::Running);
                }
                let (w, h) = (s.area.w as u32, s.area.h as u32);
                p.publish(w, h, w as usize * 4, s.copy_out());
            }
            Some(_) => {}
            None => {
                p.status(SourceStatus::Failed(
                    "cannot create a GDI capture surface".into(),
                ));
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        next += interval;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}
