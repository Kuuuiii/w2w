//! Core COM ABI primitives (`HResult`, `Guid`, `PropVariant`, `Unknown`, `CoInitGuard`).
//!
//! Pure leaf module depending only on `std` and `windows-sys` (via `loaders`).
//! Deliberately does NOT implement `Sync` on [`Unknown`] so single-threaded COM interfaces
//! (`ID3D11DeviceContext`, `IMFTransform`, `IAudioClient`) cannot be shared concurrently
//! across threads without synchronization.

use std::ffi::c_void;
use std::mem::transmute;
use std::ptr::null_mut;

use super::loaders::load_ole32;

pub type HResult = i32;

pub const S_OK: HResult = 0;
pub const S_FALSE: HResult = 1;
pub const RPC_E_CHANGED_MODE: HResult = 0x8001_0106u32 as i32;

pub const COINIT_MULTITHREADED: u32 = 0x0;
pub const CLSCTX_ALL: u32 = 0x17;

/// Standard 16-byte Windows COM `GUID` / `IID` / `CLSID`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn new(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        Self {
            data1,
            data2,
            data3,
            data4,
        }
    }

    pub const fn from_fcc(fcc: [u8; 4]) -> Self {
        Self {
            data1: u32::from_le_bytes(fcc),
            data2: 0x0000,
            data3: 0x0010,
            data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
        }
    }
}

/// Owned RAII wrapper around a non-null COM `IUnknown*` pointer.
///
/// Implements `Send` (MTA/free-threaded ownership transfer) but intentionally NOT `Sync`
/// so callers cannot share thread-affine COM interfaces concurrently without a lock.
pub struct Unknown {
    ptr: *mut c_void,
}

impl Unknown {
    /// Take ownership of a raw COM interface pointer that already holds a reference count >= 1.
    #[inline]
    pub fn from_raw(ptr: *mut c_void) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self { ptr })
        }
    }

    #[inline]
    pub fn as_ptr(&self) -> *mut c_void {
        self.ptr
    }

    /// Read function pointer at vtable `index`.
    ///
    /// # Safety
    /// Caller must ensure `index` is within the actual COM interface's vtable bounds.
    #[inline]
    pub unsafe fn vtbl_slot(&self, index: usize) -> *const c_void {
        // SAFETY: `self.ptr` is a valid non-null COM object whose first word points to its vtable.
        let vtbl = *(self.ptr as *const *const *const c_void);
        *vtbl.add(index)
    }

    /// Increment reference count (`IUnknown::AddRef`, vtable slot 1) and return an owned clone.
    pub fn add_ref(&self) -> Self {
        // SAFETY: Every valid COM object implements `IUnknown::AddRef` at vtable slot 1.
        unsafe {
            let f = transmute::<*const c_void, unsafe extern "system" fn(*mut c_void) -> u32>(
                self.vtbl_slot(1),
            );
            f(self.ptr);
        }
        Self { ptr: self.ptr }
    }

    /// Query for another COM interface (`IUnknown::QueryInterface`, vtable slot 0).
    pub fn query_interface(&self, iid: &Guid) -> Result<Unknown, HResult> {
        // SAFETY: Every valid COM object implements `IUnknown::QueryInterface` at vtable slot 0.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
            >(self.vtbl_slot(0));
            let mut out: *mut c_void = null_mut();
            let hr = f(self.ptr, iid, &mut out);
            if hr >= S_OK {
                Unknown::from_raw(out).ok_or(hr)
            } else {
                Err(hr)
            }
        }
    }
}

impl Clone for Unknown {
    fn clone(&self) -> Self {
        self.add_ref()
    }
}

impl Drop for Unknown {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: Every valid COM object implements `IUnknown::Release` at vtable slot 2.
            unsafe {
                let release = transmute::<
                    *const c_void,
                    unsafe extern "system" fn(*mut c_void) -> u32,
                >(self.vtbl_slot(2));
                release(self.ptr);
            }
            self.ptr = null_mut();
        }
    }
}

// SAFETY: Ownership of COM pointers used across w2w (MTA / D3D11 / DXGI / MF / WASAPI)
// can be transferred between worker threads. `Sync` is intentionally omitted.
unsafe impl Send for Unknown {}

/// Win32 `VARIANT` / `PROPVARIANT` compatible container for scalar `VT_BOOL` and `VT_UI4` (`ICodecAPI::SetValue`).
#[repr(C)]
pub struct PropVariant {
    pub vt: u16,
    pub reserved1: u16,
    pub reserved2: u16,
    pub reserved3: u16,
    pub data: [u64; 2],
}

pub const VT_EMPTY: u16 = 0;
pub const VT_BOOL: u16 = 11;
pub const VT_UI4: u16 = 19;

impl PropVariant {
    pub const fn from_bool(v: bool) -> Self {
        // VARIANT_TRUE = -1i16 (0xFFFF), VARIANT_FALSE = 0
        let raw: u64 = if v { 0xFFFF } else { 0 };
        Self {
            vt: VT_BOOL,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            data: [raw, 0],
        }
    }

    pub const fn from_u32(v: u32) -> Self {
        Self {
            vt: VT_UI4,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            data: [v as u64, 0],
        }
    }
}

impl Drop for PropVariant {
    fn drop(&mut self) {
        // Scalar VT_BOOL / VT_UI4 / VT_EMPTY hold no heap allocations; zero cleanly.
        self.vt = VT_EMPTY;
        self.data = [0, 0];
    }
}

/// RAII guard for `CoInitializeEx(NULL, COINIT_MULTITHREADED)`.
pub struct CoInitGuard {
    should_uninit: bool,
}

impl CoInitGuard {
    pub fn init_multithreaded() -> Result<Self, String> {
        let ole = load_ole32()?;
        // SAFETY: `CoInitializeEx(NULL, COINIT_MULTITHREADED)` initializes COM for the calling thread.
        let hr = unsafe { (ole.co_initialize_ex)(null_mut(), COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread already initialized COM in another apartment; do not call CoUninitialize.
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(format!("CoInitializeEx failed: 0x{:08X}", hr as u32))
        }
    }
}

impl Drop for CoInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            if let Ok(ole) = load_ole32() {
                // SAFETY: Matches the prior successful `CoInitializeEx` on this thread.
                unsafe {
                    (ole.co_uninitialize)();
                }
            }
        }
    }
}
