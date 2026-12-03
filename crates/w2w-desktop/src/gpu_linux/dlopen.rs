//! Minimal POSIX `dlopen`/`dlsym`/`dlclose` wrapper for zero-hardlink Linux runtime loading.
//!
//! Uses only standard glibc `dlopen`/`dlsym`/`dlclose`/`dlerror` (built into `libc.so.6` on
//! glibc >= 2.34, with zero `libva`/`libpipewire`/`libdbus`/`libnvidia-encode` `DT_NEEDED` entries).

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::mem::size_of;

const RTLD_NOW: c_int = 0x0002;
const RTLD_LOCAL: c_int = 0x0000;

extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *const c_char;
}

/// RAII handle for a dynamically loaded Linux shared library (`.so`).
pub struct DynLib {
    handle: *mut c_void,
}

// SAFETY: POSIX `dlopen` handles are process-global opaque pointers safe to pass across threads;
// symbol lookup (`dlsym`) and final teardown (`dlclose`) are synchronized by glibc's dynamic loader.
unsafe impl Send for DynLib {}
// SAFETY: Shared read-only `dlsym` lookups on an open `DynLib` are thread-safe in POSIX/glibc.
unsafe impl Sync for DynLib {}

impl DynLib {
    /// Load a shared library by SONAME (e.g. `"libva.so.2"`).
    pub fn open(name: &str) -> Result<Self, String> {
        let c_name = CString::new(name).map_err(|_| format!("invalid library name: {name}"))?;
        // SAFETY: `c_name` is a valid NUL-terminated C string; `RTLD_NOW | RTLD_LOCAL` avoids
        // polluting the global symbol namespace.
        let handle = unsafe { dlopen(c_name.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
        if handle.is_null() {
            return Err(format!("dlopen({name}) failed: {}", last_dlerror()));
        }
        Ok(Self { handle })
    }

    /// Try loading the first available shared library from `candidates`.
    pub fn open_any(candidates: &[&str]) -> Result<Self, String> {
        let mut last_err = String::from("no candidate libraries provided");
        for &name in candidates {
            match Self::open(name) {
                Ok(lib) => return Ok(lib),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    /// Resolve a C symbol from this library and transmute its address into function pointer `T`.
    ///
    /// # Safety
    /// Caller MUST guarantee that `T` has the exact C ABI signature of the exported symbol `name`
    /// and that `self` stays loaded for as long as the returned function pointer is invoked.
    pub unsafe fn symbol<T: Copy>(&self, name: &str) -> Result<T, String> {
        debug_assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
        let c_name = CString::new(name).map_err(|_| format!("invalid symbol name: {name}"))?;
        let ptr = dlsym(self.handle, c_name.as_ptr());
        if ptr.is_null() {
            return Err(format!("dlsym({name}) failed: {}", last_dlerror()));
        }
        Ok(std::mem::transmute_copy(&ptr))
    }
}

impl Drop for DynLib {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was returned by a successful `dlopen` call and is closed once.
            unsafe {
                let _ = dlclose(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

fn last_dlerror() -> String {
    // SAFETY: `dlerror` returns either NULL or a thread-local NUL-terminated static/buffer string.
    let ptr = unsafe { dlerror() };
    if ptr.is_null() {
        return "unknown error".into();
    }
    // SAFETY: `ptr` is non-null and NUL-terminated per POSIX `dlerror`.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}
