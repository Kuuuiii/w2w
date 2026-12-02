//! High-speed Win32 GDI `CreateDIBSection` fallback capturer with RAII GDI guards
//! (`ScopedScreenDc` and `GdiDibSurface`).

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ, SRCCOPY,
};

use super::primary_screen_size;
use crate::platform::{PixelFormat, PlatformError, ScreenCapturer, ScreenFrame};

/// RAII wrapper around `GetDC(NULL)` ensuring `ReleaseDC(NULL, hdc)` on every exit path.
struct ScopedScreenDc(HDC);

impl ScopedScreenDc {
    fn acquire() -> Result<Self, PlatformError> {
        // SAFETY: `GetDC(NULL)` acquires a device context for the entire screen.
        let dc = unsafe { GetDC(null_mut()) };
        if dc.is_null() {
            return Err(PlatformError::CaptureFailed(
                "GetDC(NULL) returned null".into(),
            ));
        }
        Ok(Self(dc))
    }

    #[inline]
    fn raw(&self) -> HDC {
        self.0
    }
}

impl Drop for ScopedScreenDc {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Releases the screen DC acquired by `GetDC(NULL)`.
            unsafe {
                ReleaseDC(null_mut(), self.0);
            }
        }
    }
}

/// RAII owner of a memory DC + top-down 32-bit BGRA `CreateDIBSection` bitmap.
struct GdiDibSurface {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    dib_bits: *mut u8,
    width: i32,
    height: i32,
}

// SAFETY: Win32 GDI handles inside `GdiDibSurface` are exclusively owned by one capturer thread.
unsafe impl Send for GdiDibSurface {}

impl GdiDibSurface {
    fn new(width: i32, height: i32) -> Result<Self, PlatformError> {
        let screen_dc = ScopedScreenDc::acquire()?;
        // SAFETY: `screen_dc.raw()` is a valid screen DC for creating a compatible memory DC.
        let mem_dc = unsafe { CreateCompatibleDC(screen_dc.raw()) };
        if mem_dc.is_null() {
            return Err(PlatformError::CaptureFailed(
                "CreateCompatibleDC returned null".into(),
            ));
        }

        // SAFETY: `BITMAPINFO` is a plain C POD struct valid when zero-initialized.
        let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down 32-bit BGRA DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };

        let mut bits: *mut c_void = null_mut();
        // SAFETY: `screen_dc.raw()` and `bmi` are valid; `CreateDIBSection` writes `bits` on success.
        let bitmap = unsafe {
            CreateDIBSection(
                screen_dc.raw(),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                null_mut(),
                0,
            )
        };
        drop(screen_dc);

        if bitmap.is_null() || bits.is_null() {
            // SAFETY: Clean up any partially allocated GDI handles on failure.
            unsafe {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(mem_dc);
            }
            return Err(PlatformError::CaptureFailed(
                "CreateDIBSection returned null".into(),
            ));
        }

        // SAFETY: Selects our newly created DIB bitmap into `mem_dc` and saves previous object.
        let old_obj = unsafe { SelectObject(mem_dc, bitmap) };
        Ok(Self {
            mem_dc,
            bitmap,
            old_obj,
            dib_bits: bits.cast(),
            width,
            height,
        })
    }

    fn capture_into_frame(&self) -> Result<ScreenFrame, PlatformError> {
        let screen_dc = ScopedScreenDc::acquire()?;
        // SAFETY: `self.mem_dc` holds a `width x height` 32-bit DIB and `screen_dc` is valid.
        // SRCCOPY only — deliberately omits CAPTUREBLT to eliminate DWM stall!
        let blt_ok = unsafe {
            BitBlt(
                self.mem_dc,
                0,
                0,
                self.width,
                self.height,
                screen_dc.raw(),
                0,
                0,
                SRCCOPY,
            )
        };
        drop(screen_dc);

        if blt_ok == 0 {
            return Err(PlatformError::CaptureFailed(
                "BitBlt(SRCCOPY) failed".into(),
            ));
        }
        // SAFETY: Flush pending GDI batch before reading `self.dib_bits`.
        unsafe {
            GdiFlush();
        }

        let byte_len = (self.width as usize) * (self.height as usize) * 4;
        // SAFETY: `self.dib_bits` points to `width * height * 4` bytes owned by `self.bitmap`.
        let slice = unsafe { std::slice::from_raw_parts(self.dib_bits, byte_len) };
        ScreenFrame::new_with_format(
            self.width as u32,
            self.height as u32,
            PixelFormat::Bgra,
            slice.to_vec(),
        )
    }
}

impl Drop for GdiDibSurface {
    fn drop(&mut self) {
        // SAFETY: Restore previous object, delete DIB bitmap, then delete compatible memory DC.
        unsafe {
            if !self.mem_dc.is_null() && !self.old_obj.is_null() {
                SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.mem_dc.is_null() {
                DeleteDC(self.mem_dc);
            }
        }
    }
}

/// High-speed Win32 GDI screen capturer using a top-down 32-bit `CreateDIBSection`
/// (`biHeight = -height`, zero `GetDIBits` copy, `SRCCOPY` only without `CAPTUREBLT` stall,
/// zero BGRA->RGBA swap).
pub struct FastGdiScreenCapturer {
    surface: Option<GdiDibSurface>,
}

impl FastGdiScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        let (w, h) = primary_screen_size();
        if w <= 0 || h <= 0 {
            return Err(PlatformError::DisplayUnavailable(
                "Win32 GetSystemMetrics reported empty display".into(),
            ));
        }
        let surface = GdiDibSurface::new(w, h)?;
        Ok(Self {
            surface: Some(surface),
        })
    }

    fn ensure_surface(&mut self, width: i32, height: i32) -> Result<&GdiDibSurface, PlatformError> {
        let needs_recreate = match &self.surface {
            Some(s) => s.width != width || s.height != height,
            None => true,
        };
        if needs_recreate {
            self.surface = None;
            self.surface = Some(GdiDibSurface::new(width, height)?);
        }
        Ok(self.surface.as_ref().expect("surface initialized"))
    }
}

impl ScreenCapturer for FastGdiScreenCapturer {
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError> {
        let (w, h) = primary_screen_size();
        if w <= 0 || h <= 0 {
            return Err(PlatformError::DisplayUnavailable(
                "primary screen dimensions are zero".into(),
            ));
        }
        let surface = self.ensure_surface(w, h)?;
        surface.capture_into_frame()
    }

    fn backend_name(&self) -> &'static str {
        "win32-gdi-dib"
    }
}
