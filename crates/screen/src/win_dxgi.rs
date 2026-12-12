//! DXGI Desktop Duplication: the GPU hands over each monitor's picture when
//! it changes, far cheaper than GDI `BitBlt` of the whole desktop.
//!
//! Only the pixels come from here; the caller still draws the cursor (DXGI
//! leaves it out). Any failure (secure desktop, mode change, no GPU output)
//! is reported so the caller can fall back to GDI and retry later.

#![allow(unsafe_code)]

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIDevice, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

/// One duplicated monitor.
struct Output {
    dup: IDXGIOutputDuplication,
    /// Position in desktop coordinates.
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    staging: Option<ID3D11Texture2D>,
}

pub(crate) struct Duplicator {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    outputs: Vec<Output>,
}

impl Duplicator {
    /// Duplicate every monitor of the primary GPU. Fails when any is
    /// rotated or none can be duplicated (GDI then does the job).
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
            let (Some(device), Some(ctx)) = (device, ctx) else {
                return Err(windows::core::Error::from_hresult(
                    windows::Win32::Foundation::E_FAIL,
                ));
            };
            let adapter = device.cast::<IDXGIDevice>()?.GetAdapter()?;
            let mut outputs = Vec::new();
            let mut i = 0;
            while let Ok(out) = adapter.EnumOutputs(i) {
                i += 1;
                let desc = out.GetDesc()?;
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY
                    && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED
                {
                    return Err(windows::core::Error::from_hresult(
                        windows::Win32::Foundation::E_NOTIMPL,
                    ));
                }
                let dup = out.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?;
                let r = desc.DesktopCoordinates;
                outputs.push(Output {
                    dup,
                    x: r.left,
                    y: r.top,
                    w: r.right - r.left,
                    h: r.bottom - r.top,
                    staging: None,
                });
            }
            if outputs.is_empty() {
                return Err(windows::core::Error::from_hresult(
                    windows::Win32::Foundation::E_FAIL,
                ));
            }
            Ok(Self {
                device,
                ctx,
                outputs,
            })
        }
    }

    /// Whether the duplicated monitors cover exactly this desktop area
    /// (otherwise a monitor sits on another GPU: use GDI).
    pub fn covers(&self, x: i32, y: i32, w: i32, h: i32) -> bool {
        let x0 = self.outputs.iter().map(|o| o.x).min().unwrap_or(0);
        let y0 = self.outputs.iter().map(|o| o.y).min().unwrap_or(0);
        let x1 = self.outputs.iter().map(|o| o.x + o.w).max().unwrap_or(0);
        let y1 = self.outputs.iter().map(|o| o.y + o.h).max().unwrap_or(0);
        let area: i64 = self
            .outputs
            .iter()
            .map(|o| i64::from(o.w) * i64::from(o.h))
            .sum();
        (x0, y0, x1 - x0, y1 - y0) == (x, y, w, h) && area == i64::from(w) * i64::from(h)
    }

    /// Wait up to `timeout_ms` for a change, copying every changed monitor
    /// into `dst` (BGRA, `dst_w` x `dst_h`, desktop origin `ox`,`oy`).
    /// Returns whether anything changed.
    pub fn grab(
        &mut self,
        timeout_ms: u32,
        dst: &mut [u8],
        dst_w: i32,
        ox: i32,
        oy: i32,
    ) -> windows::core::Result<bool> {
        let mut changed = false;
        for (n, o) in self.outputs.iter_mut().enumerate() {
            let wait = if n == 0 { timeout_ms } else { 0 };
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match unsafe { o.dup.AcquireNextFrame(wait, &mut info, &mut res) } {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                Err(e) => return Err(e),
            }
            // Pointer-only updates have no new picture.
            let result = if info.LastPresentTime != 0 {
                match res {
                    Some(r) => copy_output(&self.device, &self.ctx, o, &r, dst, dst_w, ox, oy),
                    None => Ok(()),
                }
            } else {
                Ok(())
            };
            if info.LastPresentTime != 0 && result.is_ok() {
                changed = true;
            }
            unsafe { o.dup.ReleaseFrame() }?;
            result?;
        }
        Ok(changed)
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_output(
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    o: &mut Output,
    res: &IDXGIResource,
    dst: &mut [u8],
    dst_w: i32,
    ox: i32,
    oy: i32,
) -> windows::core::Result<()> {
    unsafe {
        let tex: ID3D11Texture2D = res.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_NOTIMPL,
            ));
        }
        let fits = o.staging.as_ref().is_some_and(|s| {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            s.GetDesc(&mut d);
            d.Width == desc.Width && d.Height == desc.Height
        });
        if !fits {
            let sd = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: desc.SampleDesc,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut s = None;
            device.CreateTexture2D(&sd, None, Some(&mut s))?;
            o.staging = s;
        }
        let Some(staging) = o.staging.as_ref() else {
            return Ok(());
        };
        ctx.CopyResource(staging, &tex);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let w = (desc.Width as i32).min(o.w).max(0) as usize;
        let h = (desc.Height as i32).min(o.h).max(0) as usize;
        let pitch = m.RowPitch as usize;
        let src = m.pData as *const u8;
        let (dx, dy) = ((o.x - ox).max(0) as usize, (o.y - oy).max(0) as usize);
        let dst_stride = dst_w.max(0) as usize * 4;
        for row in 0..h {
            let d0 = (dy + row) * dst_stride + dx * 4;
            let Some(d) = dst.get_mut(d0..d0 + w * 4) else {
                break;
            };
            d.copy_from_slice(std::slice::from_raw_parts(src.add(row * pitch), w * 4));
        }
        ctx.Unmap(staging, 0);
        Ok(())
    }
}
