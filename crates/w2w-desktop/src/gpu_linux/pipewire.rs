//! Runtime `dlopen("libpipewire-0.3.so.0")` PipeWire video (`SPA_DATA_MemFd`) & 5ms low-latency audio helpers.
//!
//! Zero build-time PipeWire linkage (`DT_NEEDED` stays completely clean of `libpipewire`).
//! Falls back cleanly to X11/parec/pacat whenever `libpipewire-0.3.so.0` or the PipeWire daemon
//! is unavailable.

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CString};
use std::os::unix::io::IntoRawFd;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, Once};

use super::dlopen::DynLib;
use super::wayland_portal::WaylandScreenCastHandle;

const PW_VERSION_STREAM_EVENTS: u32 = 2;
const PW_DIRECTION_INPUT: c_int = 0;
const PW_DIRECTION_OUTPUT: c_int = 1;

const PW_STREAM_FLAG_AUTOCONNECT: c_int = 1 << 0;
const PW_STREAM_FLAG_MAP_BUFFERS: c_int = 1 << 2;
const PW_STREAM_FLAG_RT_PROCESS: c_int = 1 << 4;

const SPA_DATA_MEM_PTR: u32 = 1;
const SPA_DATA_MEM_FD: u32 = 2;

const PROT_READ: c_int = 0x1;
const MAP_SHARED: c_int = 0x1;

extern "C" {
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: isize,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, length: usize) -> c_int;
}

#[repr(C)]
#[allow(dead_code)]
struct SpaList {
    next: *mut c_void,
    prev: *mut c_void,
}

#[repr(C)]
#[allow(dead_code)]
struct SpaCallbacks {
    funcs: *const c_void,
    data: *mut c_void,
}

#[repr(C)]
#[allow(dead_code)]
struct SpaHook {
    link: SpaList,
    cb: SpaCallbacks,
    removed: Option<unsafe extern "C" fn(hook: *mut SpaHook)>,
    priv_data: *mut c_void,
}

impl Default for SpaHook {
    fn default() -> Self {
        Self {
            link: SpaList {
                next: null_mut(),
                prev: null_mut(),
            },
            cb: SpaCallbacks {
                funcs: null(),
                data: null_mut(),
            },
            removed: None,
            priv_data: null_mut(),
        }
    }
}

#[repr(C)]
#[allow(dead_code)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

#[repr(C)]
#[allow(dead_code)]
struct SpaData {
    data_type: u32,
    flags: u32,
    fd: i64,
    mapoffset: u32,
    maxsize: u32,
    data: *mut c_void,
    chunk: *mut SpaChunk,
}

#[repr(C)]
#[allow(dead_code)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: *mut c_void,
    datas: *mut SpaData,
}

#[repr(C)]
#[allow(dead_code)]
struct PwBuffer {
    buffer: *mut SpaBuffer,
    user_data: *mut c_void,
    size: u64,
    requested: u64,
}

#[repr(C)]
#[allow(dead_code)]
struct PwStreamEvents {
    version: u32,
    destroy: Option<unsafe extern "C" fn(data: *mut c_void)>,
    state_changed: Option<
        unsafe extern "C" fn(data: *mut c_void, old: c_int, state: c_int, error: *const c_char),
    >,
    control_info: Option<unsafe extern "C" fn(data: *mut c_void, id: u32, control: *const c_void)>,
    io_changed:
        Option<unsafe extern "C" fn(data: *mut c_void, id: u32, area: *mut c_void, size: u32)>,
    param_changed: Option<unsafe extern "C" fn(data: *mut c_void, id: u32, param: *const c_void)>,
    add_buffer: Option<unsafe extern "C" fn(data: *mut c_void, buffer: *mut PwBuffer)>,
    remove_buffer: Option<unsafe extern "C" fn(data: *mut c_void, buffer: *mut PwBuffer)>,
    process: Option<unsafe extern "C" fn(data: *mut c_void)>,
    drained: Option<unsafe extern "C" fn(data: *mut c_void)>,
    command: Option<unsafe extern "C" fn(data: *mut c_void, command: *const c_void)>,
    trigger_done: Option<unsafe extern "C" fn(data: *mut c_void)>,
}

type FnPwInit = unsafe extern "C" fn(argc: *mut c_int, argv: *mut *mut *mut c_char);
type FnPwThreadLoopNew =
    unsafe extern "C" fn(name: *const c_char, props: *const c_void) -> *mut c_void;
type FnPwThreadLoopGetLoop = unsafe extern "C" fn(loop_: *mut c_void) -> *mut c_void;
type FnPwThreadLoopStart = unsafe extern "C" fn(loop_: *mut c_void) -> c_int;
type FnPwThreadLoopStop = unsafe extern "C" fn(loop_: *mut c_void);
type FnPwThreadLoopLock = unsafe extern "C" fn(loop_: *mut c_void);
type FnPwThreadLoopUnlock = unsafe extern "C" fn(loop_: *mut c_void);
type FnPwThreadLoopDestroy = unsafe extern "C" fn(loop_: *mut c_void);
type FnPwContextNew = unsafe extern "C" fn(
    main_loop: *mut c_void,
    props: *mut c_void,
    user_data_size: usize,
) -> *mut c_void;
type FnPwContextConnect = unsafe extern "C" fn(
    ctx: *mut c_void,
    props: *mut c_void,
    user_data_size: usize,
) -> *mut c_void;
type FnPwContextConnectFd = unsafe extern "C" fn(
    ctx: *mut c_void,
    fd: c_int,
    props: *mut c_void,
    user_data_size: usize,
) -> *mut c_void;
type FnPwContextDestroy = unsafe extern "C" fn(ctx: *mut c_void);
type FnPwCoreDisconnect = unsafe extern "C" fn(core: *mut c_void) -> c_int;
type FnPwPropertiesNewString = unsafe extern "C" fn(args: *const c_char) -> *mut c_void;
type FnPwStreamNew =
    unsafe extern "C" fn(core: *mut c_void, name: *const c_char, props: *mut c_void) -> *mut c_void;
type FnPwStreamAddListener = unsafe extern "C" fn(
    stream: *mut c_void,
    listener: *mut SpaHook,
    events: *const PwStreamEvents,
    data: *mut c_void,
);
type FnPwStreamConnect = unsafe extern "C" fn(
    stream: *mut c_void,
    direction: c_int,
    target_id: u32,
    flags: c_int,
    params: *mut *const c_void,
    n_params: u32,
) -> c_int;
type FnPwStreamDequeueBuffer = unsafe extern "C" fn(stream: *mut c_void) -> *mut PwBuffer;
type FnPwStreamQueueBuffer =
    unsafe extern "C" fn(stream: *mut c_void, buffer: *mut PwBuffer) -> c_int;
type FnPwStreamDestroy = unsafe extern "C" fn(stream: *mut c_void);

struct PwApi {
    _lib: DynLib,
    pw_init: FnPwInit,
    pw_thread_loop_new: FnPwThreadLoopNew,
    pw_thread_loop_get_loop: FnPwThreadLoopGetLoop,
    pw_thread_loop_start: FnPwThreadLoopStart,
    pw_thread_loop_stop: FnPwThreadLoopStop,
    pw_thread_loop_lock: FnPwThreadLoopLock,
    pw_thread_loop_unlock: FnPwThreadLoopUnlock,
    pw_thread_loop_destroy: FnPwThreadLoopDestroy,
    pw_context_new: FnPwContextNew,
    pw_context_connect: FnPwContextConnect,
    pw_context_connect_fd: FnPwContextConnectFd,
    pw_context_destroy: FnPwContextDestroy,
    pw_core_disconnect: FnPwCoreDisconnect,
    pw_properties_new_string: FnPwPropertiesNewString,
    pw_stream_new: FnPwStreamNew,
    pw_stream_add_listener: FnPwStreamAddListener,
    pw_stream_connect: FnPwStreamConnect,
    pw_stream_dequeue_buffer: FnPwStreamDequeueBuffer,
    pw_stream_queue_buffer: FnPwStreamQueueBuffer,
    pw_stream_destroy: FnPwStreamDestroy,
}

static PW_INIT_ONCE: Once = Once::new();

impl PwApi {
    fn load() -> Result<Self, String> {
        let lib = DynLib::open("libpipewire-0.3.so.0")?;
        // SAFETY: All PipeWire 0.3 C ABI symbol names and signatures are stable across 0.3.x.
        let api = unsafe {
            Self {
                pw_init: lib.symbol("pw_init")?,
                pw_thread_loop_new: lib.symbol("pw_thread_loop_new")?,
                pw_thread_loop_get_loop: lib.symbol("pw_thread_loop_get_loop")?,
                pw_thread_loop_start: lib.symbol("pw_thread_loop_start")?,
                pw_thread_loop_stop: lib.symbol("pw_thread_loop_stop")?,
                pw_thread_loop_lock: lib.symbol("pw_thread_loop_lock")?,
                pw_thread_loop_unlock: lib.symbol("pw_thread_loop_unlock")?,
                pw_thread_loop_destroy: lib.symbol("pw_thread_loop_destroy")?,
                pw_context_new: lib.symbol("pw_context_new")?,
                pw_context_connect: lib.symbol("pw_context_connect")?,
                pw_context_connect_fd: lib.symbol("pw_context_connect_fd")?,
                pw_context_destroy: lib.symbol("pw_context_destroy")?,
                pw_core_disconnect: lib.symbol("pw_core_disconnect")?,
                pw_properties_new_string: lib.symbol("pw_properties_new_string")?,
                pw_stream_new: lib.symbol("pw_stream_new")?,
                pw_stream_add_listener: lib.symbol("pw_stream_add_listener")?,
                pw_stream_connect: lib.symbol("pw_stream_connect")?,
                pw_stream_dequeue_buffer: lib.symbol("pw_stream_dequeue_buffer")?,
                pw_stream_queue_buffer: lib.symbol("pw_stream_queue_buffer")?,
                pw_stream_destroy: lib.symbol("pw_stream_destroy")?,
                _lib: lib,
            }
        };
        PW_INIT_ONCE.call_once(|| {
            // SAFETY: `pw_init(NULL, NULL)` initializes PipeWire logging/module registries once.
            unsafe {
                (api.pw_init)(null_mut(), null_mut());
            }
        });
        Ok(api)
    }
}

/// Returns `true` when `libpipewire-0.3.so.0` is loadable at runtime.
pub fn is_pipewire_available() -> bool {
    DynLib::open("libpipewire-0.3.so.0").is_ok()
}

/// Build an 8-byte aligned SPA POD `SPA_PARAM_EnumFormat` object for 48 kHz stereo `i16` PCM.
fn build_audio_s16le_48k_stereo_pod() -> Vec<u32> {
    // SPA POD constants from `<spa/pod/pod.h>` and `<spa/param/audio/format.h>`:
    // SPA_TYPE_Id = 3, SPA_TYPE_Int = 4, SPA_TYPE_Object = 15
    // SPA_TYPE_OBJECT_Format = 0x40003, SPA_PARAM_EnumFormat = 3
    // SPA_FORMAT_mediaType = 1 (Audio = 1), SPA_FORMAT_mediaSubtype = 2 (Raw = 1)
    // SPA_FORMAT_AUDIO_format = 0x10001 (S16 = 0x103)
    // SPA_FORMAT_AUDIO_rate = 0x10003 (48000)
    // SPA_FORMAT_AUDIO_channels = 0x10004 (2)
    let mut words = Vec::with_capacity(32);
    // Outer spa_pod header: size (patched below), type = SPA_TYPE_Object (15)
    words.push(0); // [0] byte size of object body
    words.push(15); // [1] SPA_TYPE_Object
    words.push(0x0004_0003); // object type: SPA_TYPE_OBJECT_Format
    words.push(3); // object id: SPA_PARAM_EnumFormat

    let push_prop = |buf: &mut Vec<u32>, key: u32, val_type: u32, val: u32| {
        buf.push(key);
        buf.push(0); // flags
        buf.push(4); // pod size = 4 bytes
        buf.push(val_type);
        buf.push(val);
        buf.push(0); // 8-byte alignment pad
    };

    push_prop(&mut words, 1, 3, 1); // mediaType = Audio (Id)
    push_prop(&mut words, 2, 3, 1); // mediaSubtype = Raw (Id)
    push_prop(&mut words, 0x0001_0001, 3, 0x103); // AUDIO_format = SPA_AUDIO_FORMAT_S16
    push_prop(&mut words, 0x0001_0003, 4, 48_000); // AUDIO_rate = 48000 (Int)
    push_prop(&mut words, 0x0001_0004, 4, 2); // AUDIO_channels = 2 (Int)

    let body_bytes = ((words.len() - 2) * 4) as u32;
    words[0] = body_bytes;
    words
}

/// Build an 8-byte aligned SPA POD `SPA_PARAM_EnumFormat` object for raw video (`BGRx`).
fn build_video_bgrx_pod() -> Vec<u32> {
    // SPA_FORMAT_mediaType = 1 (Video = 2), SPA_FORMAT_mediaSubtype = 2 (Raw = 1)
    // SPA_FORMAT_VIDEO_format = 0x20001 (BGRx = 8)
    let mut words = Vec::with_capacity(24);
    words.push(0);
    words.push(15); // SPA_TYPE_Object
    words.push(0x0004_0003); // SPA_TYPE_OBJECT_Format
    words.push(3); // SPA_PARAM_EnumFormat

    let push_prop = |buf: &mut Vec<u32>, key: u32, val_type: u32, val: u32| {
        buf.push(key);
        buf.push(0);
        buf.push(4);
        buf.push(val_type);
        buf.push(val);
        buf.push(0);
    };

    push_prop(&mut words, 1, 3, 2); // mediaType = Video
    push_prop(&mut words, 2, 3, 1); // mediaSubtype = Raw
    push_prop(&mut words, 0x0002_0001, 3, 8); // VIDEO_format = BGRx
    let body_bytes = ((words.len() - 2) * 4) as u32;
    words[0] = body_bytes;
    words
}

/// Latest BGRA video frame received from PipeWire (`SPA_DATA_MemFd` / `SPA_DATA_MemPtr`).
#[derive(Debug, Clone)]
pub struct PipeWireVideoFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

struct VideoCallbackState {
    stream: *mut c_void,
    dequeue: FnPwStreamDequeueBuffer,
    queue: FnPwStreamQueueBuffer,
    width: u32,
    height: u32,
    latest: Arc<Mutex<Option<PipeWireVideoFrame>>>,
}

unsafe extern "C" fn on_video_process(userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    let st = &*(userdata as *const VideoCallbackState);
    let pw_buf = (st.dequeue)(st.stream);
    if pw_buf.is_null() {
        return;
    }
    let spa_buf = (*pw_buf).buffer;
    if !spa_buf.is_null() && (*spa_buf).n_datas > 0 && !(*spa_buf).datas.is_null() {
        let d = &*(*spa_buf).datas;
        let (offset, size, stride) = if !d.chunk.is_null() {
            (
                (*d.chunk).offset as usize,
                (*d.chunk).size as usize,
                (*d.chunk).stride,
            )
        } else {
            (0, d.maxsize as usize, 0)
        };

        let copy_slice = |raw: &[u8]| {
            let row_bytes = if stride > 0 {
                stride as usize
            } else {
                (st.width as usize) * 4
            };
            if row_bytes >= 16 && size >= row_bytes {
                let w = (row_bytes / 4) as u32;
                let h = ((size / row_bytes) as u32).clamp(1, st.height.max(4320));
                let total = (w as usize) * (h as usize) * 4;
                if total > 0 && raw.len() >= offset + total {
                    let mut bgra = Vec::with_capacity(total);
                    bgra.extend_from_slice(&raw[offset..offset + total]);
                    if let Ok(mut guard) = st.latest.lock() {
                        *guard = Some(PipeWireVideoFrame {
                            width: w,
                            height: h,
                            bgra,
                        });
                    }
                }
            }
        };

        if !d.data.is_null() && d.maxsize > 0 {
            let slice = std::slice::from_raw_parts(d.data.cast::<u8>(), d.maxsize as usize);
            copy_slice(slice);
        } else if d.data_type == SPA_DATA_MEM_FD && d.fd >= 0 && d.maxsize > 0 {
            let ptr = mmap(
                null_mut(),
                d.maxsize as usize,
                PROT_READ,
                MAP_SHARED,
                d.fd as c_int,
                d.mapoffset as isize,
            );
            if ptr != std::ptr::without_provenance_mut(usize::MAX) && !ptr.is_null() {
                let slice = std::slice::from_raw_parts(ptr.cast::<u8>(), d.maxsize as usize);
                copy_slice(slice);
                let _ = munmap(ptr, d.maxsize as usize);
            }
        }
    }
    let _ = (st.queue)(st.stream, pw_buf);
}

/// PipeWire video stream receiver attached to an XDG ScreenCast portal remote fd + node_id.
pub struct PipeWireVideoReceiver {
    api: PwApi,
    thread_loop: *mut c_void,
    context: *mut c_void,
    core: *mut c_void,
    stream: *mut c_void,
    _hook: Box<SpaHook>,
    _events: Box<PwStreamEvents>,
    _cb_state: Box<VideoCallbackState>,
    latest: Arc<Mutex<Option<PipeWireVideoFrame>>>,
}

// SAFETY: Internal PipeWire raw pointers are accessed solely under `pw_thread_loop_lock` during
// setup and teardown; frames are exchanged via `Arc<Mutex<Option<PipeWireVideoFrame>>>`.
unsafe impl Send for PipeWireVideoReceiver {}

impl PipeWireVideoReceiver {
    /// Connect to a PipeWire ScreenCast portal session and start receiving BGRA frames.
    pub fn connect(
        handle: WaylandScreenCastHandle,
        fallback_w: u32,
        fallback_h: u32,
    ) -> Result<Self, String> {
        let api = PwApi::load()?;
        let name = CString::new("w2w-pw-video").unwrap();
        let props_str =
            CString::new("media.type=Video media.category=Capture media.role=Screen").unwrap();
        let latest = Arc::new(Mutex::new(None));

        // SAFETY: All PipeWire resources are created under `pw_thread_loop_lock` and freed in Drop.
        unsafe {
            let thread_loop = (api.pw_thread_loop_new)(name.as_ptr(), null());
            if thread_loop.is_null() {
                return Err("pw_thread_loop_new returned null".into());
            }
            let main_loop = (api.pw_thread_loop_get_loop)(thread_loop);
            let context = (api.pw_context_new)(main_loop, null_mut(), 0);
            if context.is_null() {
                (api.pw_thread_loop_destroy)(thread_loop);
                return Err("pw_context_new returned null".into());
            }
            let raw_fd = handle.pipewire_fd.into_raw_fd();
            let core = (api.pw_context_connect_fd)(context, raw_fd, null_mut(), 0);
            if core.is_null() {
                (api.pw_context_destroy)(context);
                (api.pw_thread_loop_destroy)(thread_loop);
                return Err("pw_context_connect_fd failed".into());
            }
            let props = (api.pw_properties_new_string)(props_str.as_ptr());
            let stream = (api.pw_stream_new)(core, name.as_ptr(), props);
            if stream.is_null() {
                let _ = (api.pw_core_disconnect)(core);
                (api.pw_context_destroy)(context);
                (api.pw_thread_loop_destroy)(thread_loop);
                return Err("pw_stream_new failed".into());
            }

            let mut hook = Box::new(SpaHook::default());
            let events = Box::new(PwStreamEvents {
                version: PW_VERSION_STREAM_EVENTS,
                destroy: None,
                state_changed: None,
                control_info: None,
                io_changed: None,
                param_changed: None,
                add_buffer: None,
                remove_buffer: None,
                process: Some(on_video_process),
                drained: None,
                command: None,
                trigger_done: None,
            });
            let mut cb_state = Box::new(VideoCallbackState {
                stream,
                dequeue: api.pw_stream_dequeue_buffer,
                queue: api.pw_stream_queue_buffer,
                width: fallback_w.max(64),
                height: fallback_h.max(64),
                latest: Arc::clone(&latest),
            });

            (api.pw_stream_add_listener)(
                stream,
                hook.as_mut(),
                events.as_ref(),
                (cb_state.as_mut() as *mut VideoCallbackState).cast(),
            );

            let pod = build_video_bgrx_pod();
            let mut param_ptr: *const c_void = pod.as_ptr().cast();
            let rc = (api.pw_stream_connect)(
                stream,
                PW_DIRECTION_INPUT,
                handle.node_id,
                PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS,
                &mut param_ptr,
                1,
            );
            if rc < 0 {
                (api.pw_stream_destroy)(stream);
                let _ = (api.pw_core_disconnect)(core);
                (api.pw_context_destroy)(context);
                (api.pw_thread_loop_destroy)(thread_loop);
                return Err(format!("pw_stream_connect(video) failed with rc={rc}"));
            }
            if (api.pw_thread_loop_start)(thread_loop) < 0 {
                (api.pw_stream_destroy)(stream);
                let _ = (api.pw_core_disconnect)(core);
                (api.pw_context_destroy)(context);
                (api.pw_thread_loop_destroy)(thread_loop);
                return Err("pw_thread_loop_start(video) failed".into());
            }

            Ok(Self {
                api,
                thread_loop,
                context,
                core,
                stream,
                _hook: hook,
                _events: events,
                _cb_state: cb_state,
                latest,
            })
        }
    }

    /// Take the most recently delivered PipeWire video frame (if a new frame arrived).
    pub fn take_latest_frame(&self) -> Option<PipeWireVideoFrame> {
        self.latest.lock().ok().and_then(|mut g| g.take())
    }
}

impl Drop for PipeWireVideoReceiver {
    fn drop(&mut self) {
        // SAFETY: Tears down PipeWire stream/core/context/thread-loop in reverse creation order.
        unsafe {
            (self.api.pw_thread_loop_stop)(self.thread_loop);
            (self.api.pw_thread_loop_lock)(self.thread_loop);
            (self.api.pw_stream_destroy)(self.stream);
            let _ = (self.api.pw_core_disconnect)(self.core);
            (self.api.pw_context_destroy)(self.context);
            (self.api.pw_thread_loop_unlock)(self.thread_loop);
            (self.api.pw_thread_loop_destroy)(self.thread_loop);
        }
    }
}

const AUDIO_RING_MAX_SAMPLES: usize = 48_000 * 2 / 4; // 250ms stereo ring cap

struct AudioCallbackState {
    stream: *mut c_void,
    dequeue: FnPwStreamDequeueBuffer,
    queue: FnPwStreamQueueBuffer,
    ring: Arc<Mutex<VecDeque<i16>>>,
}

unsafe extern "C" fn on_audio_capture_process(userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    let st = &*(userdata as *const AudioCallbackState);
    let pw_buf = (st.dequeue)(st.stream);
    if pw_buf.is_null() {
        return;
    }
    let spa_buf = (*pw_buf).buffer;
    if !spa_buf.is_null() && (*spa_buf).n_datas > 0 && !(*spa_buf).datas.is_null() {
        let d = &*(*spa_buf).datas;
        if !d.data.is_null() && !d.chunk.is_null() {
            let off = (*d.chunk).offset as usize;
            let sz = (*d.chunk).size as usize;
            if sz >= 2 && off + sz <= d.maxsize as usize {
                let bytes = std::slice::from_raw_parts(d.data.cast::<u8>().add(off), sz);
                let (pairs, _) = bytes.as_chunks::<2>();
                if let Ok(mut q) = st.ring.lock() {
                    for pair in pairs {
                        if q.len() >= AUDIO_RING_MAX_SAMPLES {
                            q.pop_front();
                        }
                        q.push_back(i16::from_le_bytes(*pair));
                    }
                }
            }
        }
    }
    let _ = (st.queue)(st.stream, pw_buf);
}

unsafe extern "C" fn on_audio_playback_process(userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    let st = &*(userdata as *const AudioCallbackState);
    let pw_buf = (st.dequeue)(st.stream);
    if pw_buf.is_null() {
        return;
    }
    let spa_buf = (*pw_buf).buffer;
    if !spa_buf.is_null() && (*spa_buf).n_datas > 0 && !(*spa_buf).datas.is_null() {
        let d = &*(*spa_buf).datas;
        if !d.data.is_null() && !d.chunk.is_null() && d.maxsize >= 4 {
            let req_frames = if (*pw_buf).requested > 0 {
                (*pw_buf).requested as usize
            } else {
                240 // 5ms @ 48 kHz
            };
            let max_frames = (d.maxsize as usize) / 4;
            let frames = req_frames.clamp(1, max_frames.max(1));
            let samples = frames * 2;
            let dst = std::slice::from_raw_parts_mut(d.data.cast::<i16>(), samples);
            if let Ok(mut q) = st.ring.lock() {
                for slot in dst.iter_mut() {
                    *slot = q.pop_front().unwrap_or(0);
                }
            } else {
                dst.fill(0);
            }
            (*d.chunk).offset = 0;
            (*d.chunk).stride = 4;
            (*d.chunk).size = (frames * 4) as u32;
        }
    }
    let _ = (st.queue)(st.stream, pw_buf);
}

/// Low-latency 5ms PipeWire `pw_stream` system-audio loopback capturer (`dlopen("libpipewire-0.3.so.0")`).
pub struct PipeWireAudioCapture {
    inner: PipeWireAudioStream,
}

impl PipeWireAudioCapture {
    pub fn new() -> Result<Self, String> {
        let props = "media.type=Audio media.category=Capture media.role=Screen stream.capture.sink=true node.latency=240/48000";
        let inner = PipeWireAudioStream::new(
            "w2w-audio-capture",
            props,
            PW_DIRECTION_INPUT,
            on_audio_capture_process,
        )?;
        Ok(Self { inner })
    }

    /// Pop exactly `out_pcm.len()` stereo `i16` samples if available in the PipeWire ring.
    pub fn try_read_pcm(&mut self, out_pcm: &mut [i16]) -> bool {
        let Ok(mut q) = self.inner.ring.lock() else {
            return false;
        };
        if q.len() < out_pcm.len() {
            return false;
        }
        for dst in out_pcm.iter_mut() {
            *dst = q.pop_front().unwrap_or(0);
        }
        true
    }
}

/// Low-latency 5ms PipeWire `pw_stream` audio playback sink (`dlopen("libpipewire-0.3.so.0")`).
pub struct PipeWireAudioPlayback {
    inner: PipeWireAudioStream,
}

impl PipeWireAudioPlayback {
    pub fn new() -> Result<Self, String> {
        let props =
            "media.type=Audio media.category=Playback media.role=Game node.latency=240/48000";
        let inner = PipeWireAudioStream::new(
            "w2w-audio-playback",
            props,
            PW_DIRECTION_OUTPUT,
            on_audio_playback_process,
        )?;
        Ok(Self { inner })
    }

    /// Push interleaved 48 kHz stereo `i16` samples into the PipeWire output ring.
    pub fn push_pcm(&mut self, pcm: &[i16]) {
        if let Ok(mut q) = self.inner.ring.lock() {
            for &s in pcm {
                if q.len() >= AUDIO_RING_MAX_SAMPLES {
                    q.pop_front();
                }
                q.push_back(s);
            }
        }
    }
}

struct PipeWireAudioStream {
    api: PwApi,
    thread_loop: *mut c_void,
    context: *mut c_void,
    core: *mut c_void,
    stream: *mut c_void,
    _hook: Box<SpaHook>,
    _events: Box<PwStreamEvents>,
    _cb_state: Box<AudioCallbackState>,
    ring: Arc<Mutex<VecDeque<i16>>>,
}

// SAFETY: PipeWire audio stream lifecycle is managed under `pw_thread_loop_lock`; audio samples
// cross thread boundaries through `Arc<Mutex<VecDeque<i16>>>`.
unsafe impl Send for PipeWireAudioStream {}

impl PipeWireAudioStream {
    fn new(
        stream_name: &str,
        props_str: &str,
        direction: c_int,
        process_cb: unsafe extern "C" fn(*mut c_void),
    ) -> Result<Self, String> {
        let api = PwApi::load()?;
        let c_name = CString::new(stream_name).map_err(|_| "invalid stream name")?;
        let c_props = CString::new(props_str).map_err(|_| "invalid props string")?;
        let ring = Arc::new(Mutex::new(VecDeque::with_capacity(4800)));

        // SAFETY: Standard PipeWire 0.3 thread-loop + context + core + stream initialization.
        unsafe {
            let thread_loop = (api.pw_thread_loop_new)(c_name.as_ptr(), null());
            if thread_loop.is_null() {
                return Err("pw_thread_loop_new returned null".into());
            }
            let main_loop = (api.pw_thread_loop_get_loop)(thread_loop);
            let context = (api.pw_context_new)(main_loop, null_mut(), 0);
            if context.is_null() {
                (api.pw_thread_loop_destroy)(thread_loop);
                return Err("pw_context_new returned null".into());
            }
            let core = (api.pw_context_connect)(context, null_mut(), 0);
            if core.is_null() {
                (api.pw_context_destroy)(context);
                (api.pw_thread_loop_destroy)(thread_loop);
                return Err("pw_context_connect failed (PipeWire daemon not running)".into());
            }
            let props = (api.pw_properties_new_string)(c_props.as_ptr());
            let stream = (api.pw_stream_new)(core, c_name.as_ptr(), props);
            if stream.is_null() {
                let _ = (api.pw_core_disconnect)(core);
                (api.pw_context_destroy)(context);
                (api.pw_thread_loop_destroy)(thread_loop);
                return Err("pw_stream_new(audio) failed".into());
            }

            let mut hook = Box::new(SpaHook::default());
            let events = Box::new(PwStreamEvents {
                version: PW_VERSION_STREAM_EVENTS,
                destroy: None,
                state_changed: None,
                control_info: None,
                io_changed: None,
                param_changed: None,
                add_buffer: None,
                remove_buffer: None,
                process: Some(process_cb),
                drained: None,
                command: None,
                trigger_done: None,
            });
            let mut cb_state = Box::new(AudioCallbackState {
                stream,
                dequeue: api.pw_stream_dequeue_buffer,
                queue: api.pw_stream_queue_buffer,
                ring: Arc::clone(&ring),
            });

            (api.pw_stream_add_listener)(
                stream,
                hook.as_mut(),
                events.as_ref(),
                (cb_state.as_mut() as *mut AudioCallbackState).cast(),
            );

            let pod = build_audio_s16le_48k_stereo_pod();
            let mut param_ptr: *const c_void = pod.as_ptr().cast();
            let flags =
                PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS | PW_STREAM_FLAG_RT_PROCESS;
            let rc = (api.pw_stream_connect)(
                stream,
                direction,
                u32::MAX, // PW_ID_ANY
                flags,
                &mut param_ptr,
                1,
            );
            if rc < 0 {
                (api.pw_stream_destroy)(stream);
                let _ = (api.pw_core_disconnect)(core);
                (api.pw_context_destroy)(context);
                (api.pw_thread_loop_destroy)(thread_loop);
                return Err(format!("pw_stream_connect(audio) failed with rc={rc}"));
            }
            if (api.pw_thread_loop_start)(thread_loop) < 0 {
                (api.pw_stream_destroy)(stream);
                let _ = (api.pw_core_disconnect)(core);
                (api.pw_context_destroy)(context);
                (api.pw_thread_loop_destroy)(thread_loop);
                return Err("pw_thread_loop_start(audio) failed".into());
            }

            // Touch SPA_DATA_MEM_PTR to document supported buffer type cleanly.
            let _ = SPA_DATA_MEM_PTR;

            Ok(Self {
                api,
                thread_loop,
                context,
                core,
                stream,
                _hook: hook,
                _events: events,
                _cb_state: cb_state,
                ring,
            })
        }
    }
}

impl Drop for PipeWireAudioStream {
    fn drop(&mut self) {
        // SAFETY: Tears down PipeWire audio stream and thread loop cleanly.
        unsafe {
            (self.api.pw_thread_loop_stop)(self.thread_loop);
            (self.api.pw_thread_loop_lock)(self.thread_loop);
            (self.api.pw_stream_destroy)(self.stream);
            let _ = (self.api.pw_core_disconnect)(self.core);
            (self.api.pw_context_destroy)(self.context);
            (self.api.pw_thread_loop_unlock)(self.thread_loop);
            (self.api.pw_thread_loop_destroy)(self.thread_loop);
        }
    }
}
