//! Zero-async synchronous XDG Desktop Portal ScreenCast client via runtime `dlopen("libdbus-1.so.3")`.
//!
//! Executes `org.freedesktop.portal.ScreenCast`:
//!   `CreateSession` -> `SelectSources` (with `restore_token`) -> `Start` -> `OpenPipeWireRemote`
//! protected by a single-shot `PORTAL_PROMPT_IN_FLIGHT` anti-loop fuse so portal prompts never
//! stack or loop, and NEVER bypasses Host 4-digit SAS / `HostConsentGuard`.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::fs;
use std::os::unix::io::{FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::dlopen::DynLib;

const DBUS_BUS_SESSION: c_int = 0;
const DBUS_TYPE_UINT32: c_int = b'u' as c_int;
const DBUS_TYPE_STRING: c_int = b's' as c_int;
const DBUS_TYPE_OBJECT_PATH: c_int = b'o' as c_int;
const DBUS_TYPE_ARRAY: c_int = b'a' as c_int;
const DBUS_TYPE_VARIANT: c_int = b'v' as c_int;
const DBUS_TYPE_STRUCT: c_int = b'r' as c_int;
const DBUS_TYPE_DICT_ENTRY: c_int = b'e' as c_int;
const DBUS_TYPE_UNIX_FD: c_int = b'h' as c_int;

const PORTAL_BUS_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
const SCREENCAST_IFACE: &str = "org.freedesktop.portal.ScreenCast";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";

/// Single-shot anti-loop fuse ensuring at most one portal authorization dialog is active.
static PORTAL_PROMPT_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static TOKEN_SEQ: AtomicU32 = AtomicU32::new(1);

struct PortalPromptGuard;

impl PortalPromptGuard {
    fn acquire() -> Result<Self, String> {
        if PORTAL_PROMPT_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("Wayland ScreenCast portal prompt is already in flight".into());
        }
        Ok(Self)
    }
}

impl Drop for PortalPromptGuard {
    fn drop(&mut self) {
        PORTAL_PROMPT_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// Oversized 8-byte aligned storage for libdbus `DBusError` (40 bytes on 64-bit).
#[repr(C, align(8))]
struct DBusErrorBuf([u8; 64]);

/// Oversized 8-byte aligned storage for libdbus `DBusMessageIter` (~112 bytes on 64-bit).
#[repr(C, align(8))]
struct DBusMessageIterBuf([u8; 128]);

type FnErrorInit = unsafe extern "C" fn(err: *mut DBusErrorBuf);
type FnErrorFree = unsafe extern "C" fn(err: *mut DBusErrorBuf);
type FnErrorIsSet = unsafe extern "C" fn(err: *const DBusErrorBuf) -> c_uint;
type FnBusGet = unsafe extern "C" fn(bus_type: c_int, err: *mut DBusErrorBuf) -> *mut c_void;
type FnBusGetUniqueName = unsafe extern "C" fn(conn: *mut c_void) -> *const c_char;
type FnBusAddMatch =
    unsafe extern "C" fn(conn: *mut c_void, rule: *const c_char, err: *mut DBusErrorBuf);
type FnConnUnref = unsafe extern "C" fn(conn: *mut c_void);
type FnConnSendReplyBlock = unsafe extern "C" fn(
    conn: *mut c_void,
    msg: *mut c_void,
    timeout_ms: c_int,
    err: *mut DBusErrorBuf,
) -> *mut c_void;
type FnConnReadWrite = unsafe extern "C" fn(conn: *mut c_void, timeout_ms: c_int) -> c_uint;
type FnConnPopMessage = unsafe extern "C" fn(conn: *mut c_void) -> *mut c_void;
type FnMsgNewMethodCall = unsafe extern "C" fn(
    dest: *const c_char,
    path: *const c_char,
    iface: *const c_char,
    method: *const c_char,
) -> *mut c_void;
type FnMsgUnref = unsafe extern "C" fn(msg: *mut c_void);
type FnMsgIsSignal =
    unsafe extern "C" fn(msg: *mut c_void, iface: *const c_char, name: *const c_char) -> c_uint;
type FnMsgGetPath = unsafe extern "C" fn(msg: *mut c_void) -> *const c_char;
type FnIterInit = unsafe extern "C" fn(msg: *mut c_void, iter: *mut DBusMessageIterBuf) -> c_uint;
type FnIterInitAppend = unsafe extern "C" fn(msg: *mut c_void, iter: *mut DBusMessageIterBuf);
type FnIterAppendBasic = unsafe extern "C" fn(
    iter: *mut DBusMessageIterBuf,
    arg_type: c_int,
    value: *const c_void,
) -> c_uint;
type FnIterOpenContainer = unsafe extern "C" fn(
    iter: *mut DBusMessageIterBuf,
    arg_type: c_int,
    contained_sig: *const c_char,
    sub: *mut DBusMessageIterBuf,
) -> c_uint;
type FnIterCloseContainer =
    unsafe extern "C" fn(iter: *mut DBusMessageIterBuf, sub: *mut DBusMessageIterBuf) -> c_uint;
type FnIterGetArgType = unsafe extern "C" fn(iter: *mut DBusMessageIterBuf) -> c_int;
type FnIterGetBasic = unsafe extern "C" fn(iter: *mut DBusMessageIterBuf, value: *mut c_void);
type FnIterNext = unsafe extern "C" fn(iter: *mut DBusMessageIterBuf) -> c_uint;
type FnIterRecurse =
    unsafe extern "C" fn(iter: *mut DBusMessageIterBuf, sub: *mut DBusMessageIterBuf);

struct DbusApi {
    _lib: DynLib,
    error_init: FnErrorInit,
    error_free: FnErrorFree,
    error_is_set: FnErrorIsSet,
    bus_get: FnBusGet,
    bus_get_unique_name: FnBusGetUniqueName,
    bus_add_match: FnBusAddMatch,
    conn_unref: FnConnUnref,
    conn_send_reply_block: FnConnSendReplyBlock,
    conn_read_write: FnConnReadWrite,
    conn_pop_message: FnConnPopMessage,
    msg_new_method_call: FnMsgNewMethodCall,
    msg_unref: FnMsgUnref,
    msg_is_signal: FnMsgIsSignal,
    msg_get_path: FnMsgGetPath,
    iter_init: FnIterInit,
    iter_init_append: FnIterInitAppend,
    iter_append_basic: FnIterAppendBasic,
    iter_open_container: FnIterOpenContainer,
    iter_close_container: FnIterCloseContainer,
    iter_get_arg_type: FnIterGetArgType,
    iter_get_basic: FnIterGetBasic,
    iter_next: FnIterNext,
    iter_recurse: FnIterRecurse,
}

impl DbusApi {
    fn load() -> Result<Self, String> {
        let lib = DynLib::open("libdbus-1.so.3")?;
        // SAFETY: All symbol names and signatures strictly match `dbus/dbus.h` stable ABI.
        unsafe {
            Ok(Self {
                error_init: lib.symbol("dbus_error_init")?,
                error_free: lib.symbol("dbus_error_free")?,
                error_is_set: lib.symbol("dbus_error_is_set")?,
                bus_get: lib.symbol("dbus_bus_get")?,
                bus_get_unique_name: lib.symbol("dbus_bus_get_unique_name")?,
                bus_add_match: lib.symbol("dbus_bus_add_match")?,
                conn_unref: lib.symbol("dbus_connection_unref")?,
                conn_send_reply_block: lib.symbol("dbus_connection_send_with_reply_and_block")?,
                conn_read_write: lib.symbol("dbus_connection_read_write")?,
                conn_pop_message: lib.symbol("dbus_connection_pop_message")?,
                msg_new_method_call: lib.symbol("dbus_message_new_method_call")?,
                msg_unref: lib.symbol("dbus_message_unref")?,
                msg_is_signal: lib.symbol("dbus_message_is_signal")?,
                msg_get_path: lib.symbol("dbus_message_get_path")?,
                iter_init: lib.symbol("dbus_message_iter_init")?,
                iter_init_append: lib.symbol("dbus_message_iter_init_append")?,
                iter_append_basic: lib.symbol("dbus_message_iter_append_basic")?,
                iter_open_container: lib.symbol("dbus_message_iter_open_container")?,
                iter_close_container: lib.symbol("dbus_message_iter_close_container")?,
                iter_get_arg_type: lib.symbol("dbus_message_iter_get_arg_type")?,
                iter_get_basic: lib.symbol("dbus_message_iter_get_basic")?,
                iter_next: lib.symbol("dbus_message_iter_next")?,
                iter_recurse: lib.symbol("dbus_message_iter_recurse")?,
                _lib: lib,
            })
        }
    }

    unsafe fn append_dict_string(
        &self,
        dict: &mut DBusMessageIterBuf,
        key: &str,
        val: &str,
    ) -> Result<(), String> {
        let c_key = CString::new(key).map_err(|_| "invalid dbus key")?;
        let c_val = CString::new(val).map_err(|_| "invalid dbus value")?;
        let sig_s = CString::new("s").unwrap();
        let mut entry = DBusMessageIterBuf([0u8; 128]);
        let mut var = DBusMessageIterBuf([0u8; 128]);
        (self.iter_open_container)(dict, DBUS_TYPE_DICT_ENTRY, null(), &mut entry);
        let kp = c_key.as_ptr();
        (self.iter_append_basic)(
            &mut entry,
            DBUS_TYPE_STRING,
            (&kp as *const *const c_char).cast(),
        );
        (self.iter_open_container)(&mut entry, DBUS_TYPE_VARIANT, sig_s.as_ptr(), &mut var);
        let vp = c_val.as_ptr();
        (self.iter_append_basic)(
            &mut var,
            DBUS_TYPE_STRING,
            (&vp as *const *const c_char).cast(),
        );
        (self.iter_close_container)(&mut entry, &mut var);
        (self.iter_close_container)(dict, &mut entry);
        Ok(())
    }

    unsafe fn append_dict_u32(
        &self,
        dict: &mut DBusMessageIterBuf,
        key: &str,
        val: u32,
    ) -> Result<(), String> {
        let c_key = CString::new(key).map_err(|_| "invalid dbus key")?;
        let sig_u = CString::new("u").unwrap();
        let mut entry = DBusMessageIterBuf([0u8; 128]);
        let mut var = DBusMessageIterBuf([0u8; 128]);
        (self.iter_open_container)(dict, DBUS_TYPE_DICT_ENTRY, null(), &mut entry);
        let kp = c_key.as_ptr();
        (self.iter_append_basic)(
            &mut entry,
            DBUS_TYPE_STRING,
            (&kp as *const *const c_char).cast(),
        );
        (self.iter_open_container)(&mut entry, DBUS_TYPE_VARIANT, sig_u.as_ptr(), &mut var);
        (self.iter_append_basic)(&mut var, DBUS_TYPE_UINT32, (&val as *const u32).cast());
        (self.iter_close_container)(&mut entry, &mut var);
        (self.iter_close_container)(dict, &mut entry);
        Ok(())
    }

    unsafe fn read_string(&self, iter: &mut DBusMessageIterBuf) -> Option<String> {
        let ty = (self.iter_get_arg_type)(iter);
        if ty != DBUS_TYPE_STRING && ty != DBUS_TYPE_OBJECT_PATH {
            return None;
        }
        let mut ptr: *const c_char = null();
        (self.iter_get_basic)(iter, (&mut ptr as *mut *const c_char).cast());
        if ptr.is_null() {
            return None;
        }
        Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
    }
}

/// Active Wayland XDG ScreenCast portal handle containing the authorized PipeWire remote fd & node.
pub struct WaylandScreenCastHandle {
    pub pipewire_fd: OwnedFd,
    pub node_id: u32,
    pub restore_token: Option<String>,
    pub session_handle: String,
}

/// Synchronous Wayland ScreenCast portal opener.
pub struct WaylandScreenCastSession;

impl WaylandScreenCastSession {
    /// Returns `true` when `libdbus-1.so.3` can be loaded at runtime.
    pub fn is_dbus_available() -> bool {
        DynLib::open("libdbus-1.so.3").is_ok()
    }

    /// Open a ScreenCast portal session using any persisted `restore_token` (or user prompt once).
    pub fn open_default() -> Result<WaylandScreenCastHandle, String> {
        let saved = load_restore_token();
        let handle = Self::open_screencast(saved.as_deref())?;
        if let Some(tok) = handle.restore_token.as_deref() {
            save_restore_token(tok);
        }
        Ok(handle)
    }

    /// Execute `CreateSession` -> `SelectSources` -> `Start` -> `OpenPipeWireRemote`.
    pub fn open_screencast(restore_token: Option<&str>) -> Result<WaylandScreenCastHandle, String> {
        let _prompt_guard = PortalPromptGuard::acquire()?;
        let api = DbusApi::load()?;

        let mut err = DBusErrorBuf([0u8; 64]);
        // SAFETY: `err` is aligned 64-byte buffer passed to `dbus_error_init` and freed on exit.
        let conn = unsafe {
            (api.error_init)(&mut err);
            let c = (api.bus_get)(DBUS_BUS_SESSION, &mut err);
            let failed = (api.error_is_set)(&err) != 0 || c.is_null();
            (api.error_free)(&mut err);
            if failed {
                return Err("failed to connect to D-Bus session bus".into());
            }
            c
        };

        let result = Self::run_portal_flow(&api, conn, restore_token);
        // SAFETY: `conn` was acquired from `dbus_bus_get` and is unref'd once here.
        unsafe {
            (api.conn_unref)(conn);
        }
        result
    }

    fn run_portal_flow(
        api: &DbusApi,
        conn: *mut c_void,
        restore_token: Option<&str>,
    ) -> Result<WaylandScreenCastHandle, String> {
        // SAFETY: `conn` is a valid session D-Bus connection.
        let sender = unsafe {
            let p = (api.bus_get_unique_name)(conn);
            if p.is_null() {
                return Err("D-Bus unique name unavailable".into());
            }
            CStr::from_ptr(p)
                .to_string_lossy()
                .trim_start_matches(':')
                .replace('.', "_")
        };

        let match_rule = CString::new(format!(
            "type='signal',interface='{REQUEST_IFACE}',member='Response'"
        ))
        .unwrap();
        // SAFETY: Registers match rule for portal Request::Response signals on `conn`.
        unsafe {
            let mut err = DBusErrorBuf([0u8; 64]);
            (api.error_init)(&mut err);
            (api.bus_add_match)(conn, match_rule.as_ptr(), &mut err);
            (api.error_free)(&mut err);
        }

        // 1. CreateSession
        let req_tok_1 = next_token("create");
        let sess_tok = next_token("sess");
        let req_path_1 = format!("/org/freedesktop/portal/desktop/request/{sender}/{req_tok_1}");
        let session_handle =
            Self::call_create_session(api, conn, &req_tok_1, &sess_tok, &req_path_1)?;

        // 2. SelectSources
        let req_tok_2 = next_token("select");
        let req_path_2 = format!("/org/freedesktop/portal/desktop/request/{sender}/{req_tok_2}");
        Self::call_select_sources(
            api,
            conn,
            &session_handle,
            &req_tok_2,
            restore_token,
            &req_path_2,
        )?;

        // 3. Start (user confirmation if no valid restore_token)
        let req_tok_3 = next_token("start");
        let req_path_3 = format!("/org/freedesktop/portal/desktop/request/{sender}/{req_tok_3}");
        let (node_id, new_token) =
            Self::call_start(api, conn, &session_handle, &req_tok_3, &req_path_3)?;

        // 4. OpenPipeWireRemote
        let pipewire_fd = Self::call_open_pipewire_remote(api, conn, &session_handle)?;

        Ok(WaylandScreenCastHandle {
            pipewire_fd,
            node_id,
            restore_token: new_token,
            session_handle,
        })
    }

    fn call_create_session(
        api: &DbusApi,
        conn: *mut c_void,
        handle_token: &str,
        session_token: &str,
        expected_req_path: &str,
    ) -> Result<String, String> {
        let reply = Self::send_method(api, conn, "CreateSession", |iter| unsafe {
            let sig = CString::new("{sv}").unwrap();
            let mut dict = DBusMessageIterBuf([0u8; 128]);
            (api.iter_open_container)(iter, DBUS_TYPE_ARRAY, sig.as_ptr(), &mut dict);
            api.append_dict_string(&mut dict, "handle_token", handle_token)?;
            api.append_dict_string(&mut dict, "session_handle_token", session_token)?;
            (api.iter_close_container)(iter, &mut dict);
            Ok(())
        })?;
        let req_path =
            Self::extract_first_path(api, reply).unwrap_or_else(|| expected_req_path.to_string());
        // SAFETY: `reply` was returned by `dbus_connection_send_with_reply_and_block`.
        unsafe { (api.msg_unref)(reply) };

        let resp_msg = Self::wait_for_response(api, conn, &req_path, Duration::from_secs(10))?;
        let parsed = Self::parse_response_dict(api, resp_msg);
        // SAFETY: `resp_msg` was popped from `dbus_connection_pop_message`.
        unsafe { (api.msg_unref)(resp_msg) };
        let parsed = parsed?;
        parsed
            .session_handle
            .ok_or_else(|| "portal CreateSession response missing session_handle".into())
    }

    fn call_select_sources(
        api: &DbusApi,
        conn: *mut c_void,
        session_handle: &str,
        handle_token: &str,
        restore_token: Option<&str>,
        expected_req_path: &str,
    ) -> Result<(), String> {
        let c_sess = CString::new(session_handle).map_err(|_| "invalid session handle")?;
        let reply = Self::send_method(api, conn, "SelectSources", |iter| unsafe {
            let sp = c_sess.as_ptr();
            (api.iter_append_basic)(
                iter,
                DBUS_TYPE_OBJECT_PATH,
                (&sp as *const *const c_char).cast(),
            );
            let sig = CString::new("{sv}").unwrap();
            let mut dict = DBusMessageIterBuf([0u8; 128]);
            (api.iter_open_container)(iter, DBUS_TYPE_ARRAY, sig.as_ptr(), &mut dict);
            api.append_dict_string(&mut dict, "handle_token", handle_token)?;
            api.append_dict_u32(&mut dict, "types", 1)?; // 1 = MONITOR
            api.append_dict_u32(&mut dict, "cursor_mode", 2)?; // 2 = Embedded
            api.append_dict_u32(&mut dict, "persist_mode", 2)?; // 2 = Persist until explicitly revoked
            if let Some(tok) = restore_token {
                if !tok.is_empty() {
                    api.append_dict_string(&mut dict, "restore_token", tok)?;
                }
            }
            (api.iter_close_container)(iter, &mut dict);
            Ok(())
        })?;
        let req_path =
            Self::extract_first_path(api, reply).unwrap_or_else(|| expected_req_path.to_string());
        // SAFETY: `reply` is an owned D-Bus message.
        unsafe { (api.msg_unref)(reply) };

        let resp_msg = Self::wait_for_response(api, conn, &req_path, Duration::from_secs(10))?;
        let parsed = Self::parse_response_dict(api, resp_msg);
        // SAFETY: `resp_msg` is an owned D-Bus message.
        unsafe { (api.msg_unref)(resp_msg) };
        parsed.map(|_| ())
    }

    fn call_start(
        api: &DbusApi,
        conn: *mut c_void,
        session_handle: &str,
        handle_token: &str,
        expected_req_path: &str,
    ) -> Result<(u32, Option<String>), String> {
        let c_sess = CString::new(session_handle).map_err(|_| "invalid session handle")?;
        let c_empty = CString::new("").unwrap();
        let reply = Self::send_method(api, conn, "Start", |iter| unsafe {
            let sp = c_sess.as_ptr();
            let ep = c_empty.as_ptr();
            (api.iter_append_basic)(
                iter,
                DBUS_TYPE_OBJECT_PATH,
                (&sp as *const *const c_char).cast(),
            );
            (api.iter_append_basic)(iter, DBUS_TYPE_STRING, (&ep as *const *const c_char).cast());
            let sig = CString::new("{sv}").unwrap();
            let mut dict = DBusMessageIterBuf([0u8; 128]);
            (api.iter_open_container)(iter, DBUS_TYPE_ARRAY, sig.as_ptr(), &mut dict);
            api.append_dict_string(&mut dict, "handle_token", handle_token)?;
            (api.iter_close_container)(iter, &mut dict);
            Ok(())
        })?;
        let req_path =
            Self::extract_first_path(api, reply).unwrap_or_else(|| expected_req_path.to_string());
        // SAFETY: `reply` is an owned D-Bus message.
        unsafe { (api.msg_unref)(reply) };

        // Give the user up to 45s to respond to the single portal consent prompt.
        let resp_msg = Self::wait_for_response(api, conn, &req_path, Duration::from_secs(45))?;
        let parsed = Self::parse_response_dict(api, resp_msg);
        // SAFETY: `resp_msg` is an owned D-Bus message.
        unsafe { (api.msg_unref)(resp_msg) };
        let parsed = parsed?;
        let node_id = parsed
            .node_id
            .ok_or_else(|| "portal Start response returned no PipeWire stream node_id".into())?;
        Ok((node_id, parsed.restore_token))
    }

    fn call_open_pipewire_remote(
        api: &DbusApi,
        conn: *mut c_void,
        session_handle: &str,
    ) -> Result<OwnedFd, String> {
        let c_sess = CString::new(session_handle).map_err(|_| "invalid session handle")?;
        let reply = Self::send_method(api, conn, "OpenPipeWireRemote", |iter| unsafe {
            let sp = c_sess.as_ptr();
            (api.iter_append_basic)(
                iter,
                DBUS_TYPE_OBJECT_PATH,
                (&sp as *const *const c_char).cast(),
            );
            let sig = CString::new("{sv}").unwrap();
            let mut dict = DBusMessageIterBuf([0u8; 128]);
            (api.iter_open_container)(iter, DBUS_TYPE_ARRAY, sig.as_ptr(), &mut dict);
            (api.iter_close_container)(iter, &mut dict);
            Ok(())
        })?;

        // SAFETY: Extracts duplicated `DBUS_TYPE_UNIX_FD` owned by us from `reply`.
        let fd_res = unsafe {
            let mut iter = DBusMessageIterBuf([0u8; 128]);
            if (api.iter_init)(reply, &mut iter) != 0
                && (api.iter_get_arg_type)(&mut iter) == DBUS_TYPE_UNIX_FD
            {
                let mut raw_fd: c_int = -1;
                (api.iter_get_basic)(&mut iter, (&mut raw_fd as *mut c_int).cast());
                if raw_fd >= 0 {
                    Ok(OwnedFd::from_raw_fd(raw_fd))
                } else {
                    Err("OpenPipeWireRemote returned invalid negative fd".into())
                }
            } else {
                Err("OpenPipeWireRemote reply did not contain a UNIX_FD".into())
            }
        };
        // SAFETY: `reply` is an owned D-Bus message.
        unsafe { (api.msg_unref)(reply) };
        fd_res
    }

    fn send_method<F>(
        api: &DbusApi,
        conn: *mut c_void,
        method: &str,
        build_args: F,
    ) -> Result<*mut c_void, String>
    where
        F: FnOnce(&mut DBusMessageIterBuf) -> Result<(), String>,
    {
        let c_dest = CString::new(PORTAL_BUS_NAME).unwrap();
        let c_path = CString::new(PORTAL_OBJECT_PATH).unwrap();
        let c_iface = CString::new(SCREENCAST_IFACE).unwrap();
        let c_method = CString::new(method).map_err(|_| "invalid method name")?;

        // SAFETY: Creates a D-Bus method call, appends arguments, sends synchronously, and unrefs call.
        unsafe {
            let msg = (api.msg_new_method_call)(
                c_dest.as_ptr(),
                c_path.as_ptr(),
                c_iface.as_ptr(),
                c_method.as_ptr(),
            );
            if msg.is_null() {
                return Err(format!(
                    "dbus_message_new_method_call({method}) returned null"
                ));
            }
            let mut iter = DBusMessageIterBuf([0u8; 128]);
            (api.iter_init_append)(msg, &mut iter);
            if let Err(e) = build_args(&mut iter) {
                (api.msg_unref)(msg);
                return Err(e);
            }
            let mut err = DBusErrorBuf([0u8; 64]);
            (api.error_init)(&mut err);
            let reply = (api.conn_send_reply_block)(conn, msg, 10_000, &mut err);
            (api.msg_unref)(msg);
            let failed = (api.error_is_set)(&err) != 0 || reply.is_null();
            (api.error_free)(&mut err);
            if failed {
                return Err(format!("D-Bus portal method {method} failed or timed out"));
            }
            Ok(reply)
        }
    }

    fn extract_first_path(api: &DbusApi, msg: *mut c_void) -> Option<String> {
        // SAFETY: `msg` is a valid D-Bus reply message.
        unsafe {
            let mut iter = DBusMessageIterBuf([0u8; 128]);
            if (api.iter_init)(msg, &mut iter) == 0 {
                return None;
            }
            api.read_string(&mut iter)
        }
    }

    fn wait_for_response(
        api: &DbusApi,
        conn: *mut c_void,
        expected_path: &str,
        timeout: Duration,
    ) -> Result<*mut c_void, String> {
        let c_iface = CString::new(REQUEST_IFACE).unwrap();
        let c_member = CString::new("Response").unwrap();
        let deadline = Instant::now() + timeout;

        while Instant::now() < deadline {
            // SAFETY: Pumps D-Bus socket up to 100ms and inspects popped signals.
            unsafe {
                let _ = (api.conn_read_write)(conn, 100);
                loop {
                    let msg = (api.conn_pop_message)(conn);
                    if msg.is_null() {
                        break;
                    }
                    let is_resp =
                        (api.msg_is_signal)(msg, c_iface.as_ptr(), c_member.as_ptr()) != 0;
                    if is_resp {
                        let path_ptr = (api.msg_get_path)(msg);
                        let matched = !path_ptr.is_null()
                            && CStr::from_ptr(path_ptr).to_string_lossy() == expected_path;
                        if matched {
                            return Ok(msg);
                        }
                    }
                    (api.msg_unref)(msg);
                }
            }
        }
        Err("timed out waiting for Wayland ScreenCast portal Response signal".into())
    }

    fn parse_response_dict(api: &DbusApi, msg: *mut c_void) -> Result<PortalResponseData, String> {
        // SAFETY: Parses `(u, a{sv})` from `org.freedesktop.portal.Request.Response`.
        unsafe {
            let mut iter = DBusMessageIterBuf([0u8; 128]);
            if (api.iter_init)(msg, &mut iter) == 0
                || (api.iter_get_arg_type)(&mut iter) != DBUS_TYPE_UINT32
            {
                return Err("malformed portal Response signal".into());
            }
            let mut code: u32 = u32::MAX;
            (api.iter_get_basic)(&mut iter, (&mut code as *mut u32).cast());
            if code != 0 {
                return Err(format!(
                    "Wayland ScreenCast portal denied or cancelled (response code={code})"
                ));
            }
            if (api.iter_next)(&mut iter) == 0
                || (api.iter_get_arg_type)(&mut iter) != DBUS_TYPE_ARRAY
            {
                return Ok(PortalResponseData::default());
            }

            let mut out = PortalResponseData::default();
            let mut dict = DBusMessageIterBuf([0u8; 128]);
            (api.iter_recurse)(&mut iter, &mut dict);
            while (api.iter_get_arg_type)(&mut dict) == DBUS_TYPE_DICT_ENTRY {
                let mut entry = DBusMessageIterBuf([0u8; 128]);
                (api.iter_recurse)(&mut dict, &mut entry);
                if let Some(key) = api.read_string(&mut entry) {
                    if (api.iter_next)(&mut entry) != 0
                        && (api.iter_get_arg_type)(&mut entry) == DBUS_TYPE_VARIANT
                    {
                        let mut var = DBusMessageIterBuf([0u8; 128]);
                        (api.iter_recurse)(&mut entry, &mut var);
                        match key.as_str() {
                            "session_handle" => out.session_handle = api.read_string(&mut var),
                            "restore_token" => out.restore_token = api.read_string(&mut var),
                            "streams" => {
                                if (api.iter_get_arg_type)(&mut var) == DBUS_TYPE_ARRAY {
                                    let mut arr = DBusMessageIterBuf([0u8; 128]);
                                    (api.iter_recurse)(&mut var, &mut arr);
                                    if (api.iter_get_arg_type)(&mut arr) == DBUS_TYPE_STRUCT {
                                        let mut st = DBusMessageIterBuf([0u8; 128]);
                                        (api.iter_recurse)(&mut arr, &mut st);
                                        if (api.iter_get_arg_type)(&mut st) == DBUS_TYPE_UINT32 {
                                            let mut nid: u32 = 0;
                                            (api.iter_get_basic)(
                                                &mut st,
                                                (&mut nid as *mut u32).cast(),
                                            );
                                            out.node_id = Some(nid);
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if (api.iter_next)(&mut dict) == 0 {
                    break;
                }
            }
            Ok(out)
        }
    }
}

#[derive(Default)]
struct PortalResponseData {
    session_handle: Option<String>,
    restore_token: Option<String>,
    node_id: Option<u32>,
}

fn next_token(prefix: &str) -> String {
    let seq = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("w2w_{prefix}_{}_{seq}", std::process::id())
}

fn restore_token_path() -> Option<PathBuf> {
    crate::platform::config_dir().map(|dir| dir.join("wayland_screencast_token"))
}

fn load_restore_token() -> Option<String> {
    let path = restore_token_path()?;
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn save_restore_token(token: &str) {
    if let Some(path) = restore_token_path() {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, token);
    }
}
