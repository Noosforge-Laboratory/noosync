//! Windows drag and drop target (OLE `IDropTarget`).
//!
//! Accepts what Explorer and browsers drag: files (`CF_HDROP`), web
//! addresses (`UniformResourceLocatorW`, e.g. a link or the icon in a
//! browser's address bar) and text. Used by the edge catcher (a file or link
//! dragged to the screen edge goes to the device beyond it) and by the dock.
//!
//! Dropped files are only sent on, never opened or run.

#![allow(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{HSTRING, PCWSTR, Ref};
use windows_core::implement;

pub use crate::backend::DropData;

/// Called on the window's thread: `(data, screen x, screen y)`.
pub type DropFn = Arc<dyn Fn(DropData, i32, i32) + Send + Sync>;
/// Called while something is dragged over the window (`true`) or leaves
/// it / is dropped (`false`).
pub type HoverFn = Arc<dyn Fn(bool, i32, i32) + Send + Sync>;

const CF_UNICODETEXT: u16 = 13;
const CF_HDROP: u16 = 15;
const MAX_FILES: u32 = 10_000;
const MAX_TEXT: usize = 4 * 1024 * 1024;

#[implement(IDropTarget)]
struct Target {
    on_drop: DropFn,
    on_hover: Option<HoverFn>,
}

fn format(cf: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn registered(name: &str) -> u16 {
    // SAFETY: a valid wide string.
    unsafe { RegisterClipboardFormatW(&HSTRING::from(name)) as u16 }
}

fn offers(obj: &IDataObject, cf: u16) -> bool {
    // SAFETY: plain query on a live data object.
    unsafe { obj.QueryGetData(&format(cf)) }.is_ok()
}

/// Bytes of one HGLOBAL format.
fn bytes(obj: &IDataObject, cf: u16) -> Option<Vec<u8>> {
    // SAFETY: standard IDataObject::GetData use; the medium is released.
    unsafe {
        let mut medium = obj.GetData(&format(cf)).ok()?;
        let h = medium.u.hGlobal;
        let n = GlobalSize(h);
        let out = if n == 0 || n > MAX_TEXT {
            None
        } else {
            let p = GlobalLock(h) as *const u8;
            if p.is_null() {
                None
            } else {
                let v = std::slice::from_raw_parts(p, n).to_vec();
                let _ = GlobalUnlock(h);
                Some(v)
            }
        };
        ReleaseStgMedium(&mut medium);
        out
    }
}

fn utf16_string(b: &[u8]) -> String {
    let w: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&w)
}

fn files(obj: &IDataObject) -> Vec<PathBuf> {
    let mut out = Vec::new();
    // SAFETY: as in `bytes`; DragQueryFileW on the locked HDROP.
    unsafe {
        let Ok(mut medium) = obj.GetData(&format(CF_HDROP)) else {
            return out;
        };
        let hdrop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None).min(MAX_FILES);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 || len > 32_767 {
                continue;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let got = DragQueryFileW(hdrop, i, Some(&mut buf));
            buf.truncate(got as usize);
            out.push(PathBuf::from(String::from_utf16_lossy(&buf)));
        }
        ReleaseStgMedium(&mut medium);
    }
    out
}

fn is_web_address(s: &str) -> bool {
    let l = s.trim().to_ascii_lowercase();
    (l.starts_with("https://") || l.starts_with("http://")) && !l.contains(char::is_whitespace)
}

/// Read everything useful from a dropped data object.
pub fn read(obj: &IDataObject) -> DropData {
    let mut d = DropData::default();
    if offers(obj, CF_HDROP) {
        d.files = files(obj);
    }
    let url_format = registered("UniformResourceLocatorW");
    if let Some(b) = bytes(obj, url_format) {
        let u = utf16_string(&b);
        if is_web_address(&u) {
            d.url = Some(u.trim().to_string());
        }
    }
    if let Some(b) = bytes(obj, CF_UNICODETEXT) {
        let t = utf16_string(&b);
        if d.url.is_none() && is_web_address(&t) {
            d.url = Some(t.trim().to_string());
        } else if !t.is_empty() && d.files.is_empty() {
            d.text = Some(t);
        }
    }
    // A link's text is just its address: don't send it twice.
    if d.url.is_some() && d.text.as_deref().map(str::trim) == d.url.as_deref() {
        d.text = None;
    }
    d
}

fn acceptable(obj: &IDataObject) -> bool {
    offers(obj, CF_HDROP)
        || offers(obj, CF_UNICODETEXT)
        || offers(obj, registered("UniformResourceLocatorW"))
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        obj: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let ok = obj.as_ref().is_some_and(acceptable);
        if !effect.is_null() {
            // SAFETY: OLE passes a valid out pointer.
            unsafe { *effect = if ok { DROPEFFECT_COPY } else { DROPEFFECT_NONE } };
        }
        if let Some(h) = &self.on_hover {
            h(ok, pt.x, pt.y);
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        if !effect.is_null() {
            // SAFETY: as above. Only acceptable drags got here with COPY.
            unsafe {
                if *effect != DROPEFFECT_NONE {
                    *effect = DROPEFFECT_COPY;
                }
            }
        }
        if let Some(h) = &self.on_hover {
            h(true, pt.x, pt.y);
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        if let Some(h) = &self.on_hover {
            h(false, 0, 0);
        }
        Ok(())
    }

    fn Drop(
        &self,
        obj: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        if let Some(h) = &self.on_hover {
            h(false, pt.x, pt.y);
        }
        let data = obj.as_ref().map(read).unwrap_or_default();
        if !effect.is_null() {
            // SAFETY: as above.
            unsafe {
                *effect = if data.is_empty() {
                    DROPEFFECT_NONE
                } else {
                    DROPEFFECT_COPY
                }
            };
        }
        if !data.is_empty() {
            (self.on_drop)(data, pt.x, pt.y);
        }
        Ok(())
    }
}

/// Make `hwnd` (owned by the calling thread, which has OLE initialized) a
/// drop target, replacing any previous registration.
pub fn register(
    hwnd: isize,
    on_drop: DropFn,
    on_hover: Option<HoverFn>,
) -> windows::core::Result<()> {
    let hwnd = HWND(hwnd as *mut core::ffi::c_void);
    let target: IDropTarget = Target { on_drop, on_hover }.into();
    // SAFETY: a window of this thread; the system keeps its own reference
    // to the target until RevokeDragDrop or the window is destroyed.
    unsafe {
        let _ = RevokeDragDrop(hwnd);
        RegisterDragDrop(hwnd, &target)
    }
}

/// A top-level window of this process with this exact title.
pub fn find_window(title: &str) -> Option<isize> {
    // SAFETY: plain lookup with a valid wide string.
    let h = unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowW(PCWSTR::null(), &HSTRING::from(title))
    }
    .ok()?;
    (!h.is_invalid()).then_some(h.0 as isize)
}
