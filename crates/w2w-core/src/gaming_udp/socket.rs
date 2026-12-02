//! Tuned 2 MiB UDP socket wrapper, Windows high-resolution waitable timer pacer,
//! and bidirectional encrypted peer reachability probe.
//!
//! All platform-specific `unsafe` FFI calls (`setsockopt`, Windows `CreateWaitableTimerExW` /
//! `SetWaitableTimer` / `WaitForSingleObject` / `CloseHandle`) are isolated inside this module
//! with explicit `// SAFETY:` invariants on every `unsafe` block.

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use rand::RngCore;
use w2w_proto::{
    ProbePacket, UdpPacketType, UDP_ENVELOPE_HEADER_LEN, UDP_GCM_TAG_LEN, UDP_MAX_DATAGRAM_LEN,
    UDP_MEDIA_MAGIC, UDP_PROBE_LEN,
};

use crate::error::CoreError;
use crate::gaming_udp::{GamingCipher, GAMING_UDP_SOCKET_BUF_BYTES};

/// UDP socket tuned with best-effort 2 MiB `SO_SNDBUF` / `SO_RCVBUF` across Windows, Linux,
/// Android, and macOS without external C/FFI crates.
pub struct GamingUdpSocket {
    socket: UdpSocket,
}

impl GamingUdpSocket {
    /// Bind an IPv4 or IPv6 UDP socket and configure 2 MiB kernel send/receive buffers (best-effort).
    pub fn bind(addr: SocketAddr) -> Result<Self, CoreError> {
        let socket = UdpSocket::bind(addr)?;
        tune_udp_socket_buffers(&socket, GAMING_UDP_SOCKET_BUF_BYTES);
        Ok(Self { socket })
    }

    /// Borrow the underlying [`UdpSocket`].
    pub fn inner(&self) -> &UdpSocket {
        &self.socket
    }

    /// Consume the wrapper and return the underlying [`UdpSocket`].
    pub fn into_inner(self) -> UdpSocket {
        self.socket
    }

    pub fn local_addr(&self) -> Result<SocketAddr, CoreError> {
        Ok(self.socket.local_addr()?)
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<(), CoreError> {
        Ok(self.socket.set_nonblocking(nonblocking)?)
    }

    pub fn set_read_timeout(&self, dur: Option<Duration>) -> Result<(), CoreError> {
        Ok(self.socket.set_read_timeout(dur)?)
    }

    pub fn send_to(&self, buf: &[u8], target: SocketAddr) -> Result<usize, CoreError> {
        Ok(self.socket.send_to(buf, target)?)
    }

    pub fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr), CoreError> {
        Ok(self.socket.recv_from(buf)?)
    }
}

#[cfg(target_os = "windows")]
fn tune_udp_socket_buffers(socket: &UdpSocket, size: i32) {
    use std::os::windows::io::AsRawSocket;

    const SOL_SOCKET: i32 = 0xFFFF;
    const SO_SNDBUF: i32 = 0x1001;
    const SO_RCVBUF: i32 = 0x1002;

    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
    }

    let raw = socket.as_raw_socket() as usize;
    let val_ptr = (&size as *const i32).cast::<u8>();
    let val_len = std::mem::size_of::<i32>() as i32;
    // SAFETY: `raw` is a live Winsock socket owned by `socket` for the duration of this call,
    // and `val_ptr` points to a valid stack-allocated `i32` of length `val_len` bytes.
    unsafe {
        let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, val_ptr, val_len);
        let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, val_ptr, val_len);
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn tune_udp_socket_buffers(socket: &UdpSocket, size: i32) {
    use std::os::unix::io::AsRawFd;

    const SOL_SOCKET: i32 = 1;
    const SO_SNDBUF: i32 = 7;
    const SO_RCVBUF: i32 = 8;

    extern "C" {
        fn setsockopt(
            socket: i32,
            level: i32,
            name: i32,
            value: *const core::ffi::c_void,
            option_len: u32,
        ) -> i32;
    }

    let fd = socket.as_raw_fd();
    let val_ptr = (&size as *const i32).cast::<core::ffi::c_void>();
    let val_len = std::mem::size_of::<i32>() as u32;
    // SAFETY: `fd` is a valid open UDP file descriptor borrowed from `socket`, and `val_ptr`
    // points to a live stack-allocated `i32` with exact size `val_len`.
    unsafe {
        let _ = setsockopt(fd, SOL_SOCKET, SO_SNDBUF, val_ptr, val_len);
        let _ = setsockopt(fd, SOL_SOCKET, SO_RCVBUF, val_ptr, val_len);
    }
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
fn tune_udp_socket_buffers(socket: &UdpSocket, size: i32) {
    use std::os::unix::io::AsRawFd;

    const SOL_SOCKET: i32 = 0xFFFF;
    const SO_SNDBUF: i32 = 0x1001;
    const SO_RCVBUF: i32 = 0x1002;

    extern "C" {
        fn setsockopt(
            socket: i32,
            level: i32,
            name: i32,
            value: *const core::ffi::c_void,
            option_len: u32,
        ) -> i32;
    }

    let fd = socket.as_raw_fd();
    let val_ptr = (&size as *const i32).cast::<core::ffi::c_void>();
    let val_len = std::mem::size_of::<i32>() as u32;
    // SAFETY: `fd` is a valid open UDP file descriptor borrowed from `socket`, and `val_ptr`
    // points to a live stack-allocated `i32` with exact size `val_len`.
    unsafe {
        let _ = setsockopt(fd, SOL_SOCKET, SO_SNDBUF, val_ptr, val_len);
        let _ = setsockopt(fd, SOL_SOCKET, SO_RCVBUF, val_ptr, val_len);
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd"
)))]
fn tune_udp_socket_buffers(_socket: &UdpSocket, _size: i32) {}

/// High-resolution packet & frame pacer.
///
/// On Windows 10 1803+, dynamically resolves `CreateWaitableTimerExW` with
/// `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION (0x2)` from `kernel32.dll` (never mutates global timer
/// resolution via `timeBeginPeriod`). Cleanly falls back to `std::thread::sleep` elsewhere.
pub struct HighResPacer {
    #[cfg(target_os = "windows")]
    timer_handle: *mut core::ffi::c_void,
}

// SAFETY: A Win32 kernel waitable timer `HANDLE` is not thread-affine; moving exclusive ownership
// of `HighResPacer` to another thread is sound (`HighResPacer` is not `Sync`).
#[cfg(target_os = "windows")]
unsafe impl Send for HighResPacer {}

impl Default for HighResPacer {
    fn default() -> Self {
        Self::new()
    }
}

impl HighResPacer {
    /// Construct a pacer (creates a reusable high-resolution waitable timer on Windows).
    pub fn new() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self {
                timer_handle: create_windows_high_res_timer(),
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self {}
        }
    }

    /// Returns `true` if backed by the Windows high-resolution waitable timer.
    pub fn is_high_resolution(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            !self.timer_handle.is_null()
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    /// Sleep for approximately `us` microseconds with minimal CPU wakeup overhead.
    pub fn sleep_us(&self, us: u64) {
        if us == 0 {
            return;
        }
        #[cfg(target_os = "windows")]
        {
            if !self.timer_handle.is_null() && wait_windows_timer_us(self.timer_handle, us) {
                return;
            }
        }
        std::thread::sleep(Duration::from_micros(us));
    }

    /// Sleep until `deadline` if it is still in the future.
    pub fn sleep_until(&self, deadline: Instant) {
        let now = Instant::now();
        if deadline > now {
            self.sleep_us((deadline - now).as_micros() as u64);
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for HighResPacer {
    fn drop(&mut self) {
        if !self.timer_handle.is_null() {
            #[link(name = "kernel32")]
            extern "system" {
                fn CloseHandle(hObject: *mut core::ffi::c_void) -> i32;
            }
            // SAFETY: `self.timer_handle` is a non-null waitable timer `HANDLE` exclusively owned
            // by this `HighResPacer` and is nulled immediately after closing so it cannot be double-closed.
            unsafe {
                let _ = CloseHandle(self.timer_handle);
            }
            self.timer_handle = core::ptr::null_mut();
        }
    }
}

#[cfg(target_os = "windows")]
fn create_windows_high_res_timer() -> *mut core::ffi::c_void {
    use core::ffi::c_void;

    const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
    const TIMER_ALL_ACCESS: u32 = 0x001F_0003;

    type CreateWaitableTimerExWFn = unsafe extern "system" fn(
        lp_timer_attributes: *const c_void,
        lp_timer_name: *const u16,
        dw_flags: u32,
        dw_desired_access: u32,
    ) -> *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleA(lpModuleName: *const core::ffi::c_char) -> *mut c_void;
        fn GetProcAddress(
            hModule: *mut c_void,
            lpProcName: *const core::ffi::c_char,
        ) -> *const c_void;
    }

    // SAFETY: `kernel32.dll` is always loaded in every Win32 process, both C strings are
    // null-terminated static `CStr` literals, and `CreateWaitableTimerExW` matches the exact
    // documented Win32 ABI (`HANDLE WINAPI CreateWaitableTimerExW(LPSECURITY_ATTRIBUTES, LPCWSTR, DWORD, DWORD)`).
    unsafe {
        let kernel32 = GetModuleHandleA(c"kernel32.dll".as_ptr());
        if kernel32.is_null() {
            return core::ptr::null_mut();
        }
        let proc = GetProcAddress(kernel32, c"CreateWaitableTimerExW".as_ptr());
        if proc.is_null() {
            return core::ptr::null_mut();
        }
        let create_fn: CreateWaitableTimerExWFn = core::mem::transmute(proc);
        create_fn(
            core::ptr::null(),
            core::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    }
}

#[cfg(target_os = "windows")]
fn wait_windows_timer_us(handle: *mut core::ffi::c_void, us: u64) -> bool {
    use core::ffi::c_void;

    const INFINITE: u32 = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetWaitableTimer(
            hTimer: *mut c_void,
            lpDueTime: *const i64,
            lPeriod: i32,
            pfnCompletionRoutine: *const c_void,
            lpArgToCompletionRoutine: *const c_void,
            fResume: i32,
        ) -> i32;
        fn WaitForSingleObject(hHandle: *mut c_void, dwMilliseconds: u32) -> u32;
    }

    // Negative value = relative interval in 100-nanosecond units (1 us = 10 × 100ns).
    let clamped_us = us.min((i64::MAX / 10) as u64) as i64;
    let due_time: i64 = -(clamped_us * 10);
    // SAFETY: Caller guarantees `handle` is a valid non-null waitable timer `HANDLE` owned by
    // `HighResPacer`, and `&due_time` points to a valid `LARGE_INTEGER` (`i64`) on the stack.
    unsafe {
        if SetWaitableTimer(
            handle,
            &due_time,
            0,
            core::ptr::null(),
            core::ptr::null(),
            0,
        ) == 0
        {
            return false;
        }
        WaitForSingleObject(handle, INFINITE) == 0
    }
}

/// Reply to an authenticated incoming [`UdpPacketType::ProbePing`] with an encrypted `ProbePong`.
pub fn handle_probe_ping(
    socket: &UdpSocket,
    from: SocketAddr,
    ping: ProbePacket,
    cipher_tx: &mut GamingCipher,
) -> Result<(), CoreError> {
    let mut tx_buf = [0u8; UDP_ENVELOPE_HEADER_LEN + UDP_PROBE_LEN + UDP_GCM_TAG_LEN];
    ping.encode_into(&mut tx_buf[UDP_ENVELOPE_HEADER_LEN..])?;
    let n = cipher_tx.seal_in_place(
        UDP_MEDIA_MAGIC,
        UdpPacketType::ProbePong.as_u8(),
        &mut tx_buf,
        UDP_PROBE_LEN,
    )?;
    socket.send_to(&tx_buf[..n], from)?;
    Ok(())
}

/// Perform a bidirectional encrypted `ProbePing` / `ProbePong` reachability check against
/// `peer_addr` within `timeout_ms` (recommended `250ms`), returning measured RTT in microseconds.
///
/// While awaiting our own `ProbePong`, automatically replies to any incoming `ProbePing` from the
/// peer so both endpoints can call `probe_udp_peer` simultaneously.
pub fn probe_udp_peer(
    socket: &UdpSocket,
    peer_addr: SocketAddr,
    cipher_tx: &mut GamingCipher,
    cipher_rx: &mut GamingCipher,
    timeout_ms: u64,
) -> Result<u64, CoreError> {
    let orig_timeout = socket.read_timeout().ok().flatten();
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));

    let nonce = rand::thread_rng().next_u64();
    let probe_start = Instant::now();
    let mut last_send = Instant::now() - Duration::from_secs(1);

    let mut tx_buf = [0u8; UDP_ENVELOPE_HEADER_LEN + UDP_PROBE_LEN + UDP_GCM_TAG_LEN];
    let mut rx_buf = [0u8; UDP_MAX_DATAGRAM_LEN];
    let mut result: Result<u64, CoreError> = Err(CoreError::Timeout(format!(
        "UDP peer probe to {peer_addr} timed out after {timeout_ms}ms"
    )));

    while Instant::now() < deadline {
        if last_send.elapsed() >= Duration::from_millis(30) {
            let ping = ProbePacket {
                nonce,
                sent_us: probe_start.elapsed().as_micros() as u64,
            };
            ping.encode_into(&mut tx_buf[UDP_ENVELOPE_HEADER_LEN..])?;
            let n = cipher_tx.seal_in_place(
                UDP_MEDIA_MAGIC,
                UdpPacketType::ProbePing.as_u8(),
                &mut tx_buf,
                UDP_PROBE_LEN,
            )?;
            let _ = socket.send_to(&tx_buf[..n], peer_addr);
            last_send = Instant::now();
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let slice_timeout = remaining.min(Duration::from_millis(25));
        let _ = socket.set_read_timeout(Some(slice_timeout));

        match socket.recv_from(&mut rx_buf) {
            Ok((n, from)) => {
                if let Ok((hdr, pt_len)) = cipher_rx.open_in_place(&mut rx_buf, n) {
                    if hdr.magic != UDP_MEDIA_MAGIC || pt_len < UDP_PROBE_LEN {
                        continue;
                    }
                    let pt = &rx_buf[UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + pt_len];
                    if hdr.packet_type == UdpPacketType::ProbePing.as_u8() {
                        if let Ok(ping) = ProbePacket::decode(pt) {
                            let _ = handle_probe_ping(socket, from, ping, cipher_tx);
                        }
                    } else if hdr.packet_type == UdpPacketType::ProbePong.as_u8() {
                        if let Ok(pong) = ProbePacket::decode(pt) {
                            if pong.nonce == nonce {
                                let now_us = probe_start.elapsed().as_micros() as u64;
                                let rtt_us = now_us.saturating_sub(pong.sent_us);
                                // Best-effort non-blocking drain in case peer's ProbePing is queued right behind Pong.
                                let _ = socket.set_read_timeout(Some(Duration::from_millis(1)));
                                if let Ok((n2, from2)) = socket.recv_from(&mut rx_buf) {
                                    if let Ok((h2, pt2_len)) =
                                        cipher_rx.open_in_place(&mut rx_buf, n2)
                                    {
                                        if h2.magic == UDP_MEDIA_MAGIC
                                            && h2.packet_type == UdpPacketType::ProbePing.as_u8()
                                            && pt2_len >= UDP_PROBE_LEN
                                        {
                                            let p2 = &rx_buf[UDP_ENVELOPE_HEADER_LEN
                                                ..UDP_ENVELOPE_HEADER_LEN + pt2_len];
                                            if let Ok(ping2) = ProbePacket::decode(p2) {
                                                let _ = handle_probe_ping(
                                                    socket, from2, ping2, cipher_tx,
                                                );
                                            }
                                        }
                                    }
                                }
                                result = Ok(rtt_us);
                                break;
                            }
                        }
                    }
                }
            }
            Err(e)
                if e.kind() == ErrorKind::WouldBlock
                    || e.kind() == ErrorKind::TimedOut
                    || e.kind() == ErrorKind::Interrupted
                    || e.kind() == ErrorKind::ConnectionReset =>
            {
                continue;
            }
            Err(e) => {
                result = Err(CoreError::Io(e));
                break;
            }
        }
    }

    let _ = socket.set_read_timeout(orig_timeout);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gaming_udp::{derive_gaming_keys, GamingKeypair};
    use std::thread;

    #[test]
    fn localhost_udp_probe_bidirectional_roundtrip_and_high_res_pacer() {
        let host_kp = GamingKeypair::generate();
        let ctrl_kp = GamingKeypair::generate();
        let shared = host_kp.diffie_hellman(&ctrl_kp.public_key_sec1()).unwrap();
        let keys = derive_gaming_keys(
            &shared,
            "1234",
            &host_kp.public_key_sec1(),
            &ctrl_kp.public_key_sec1(),
        );
        let (mut host_tx, mut host_rx) = keys.host_ciphers();
        let (mut ctrl_tx, mut ctrl_rx) = keys.controller_ciphers();

        let host_sock = GamingUdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let ctrl_sock = GamingUdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let host_addr = host_sock.local_addr().unwrap();
        let ctrl_addr = ctrl_sock.local_addr().unwrap();

        let host_thread = thread::spawn(move || {
            probe_udp_peer(
                host_sock.inner(),
                ctrl_addr,
                &mut host_tx,
                &mut host_rx,
                250,
            )
        });
        let ctrl_rtt = probe_udp_peer(
            ctrl_sock.inner(),
            host_addr,
            &mut ctrl_tx,
            &mut ctrl_rx,
            250,
        )
        .expect("controller probe_udp_peer should succeed");
        let host_rtt = host_thread
            .join()
            .unwrap()
            .expect("host probe_udp_peer should succeed");

        assert!(ctrl_rtt < 250_000);
        assert!(host_rtt < 250_000);

        // Smoke test HighResPacer (1ms sleep without panicking)
        let pacer = HighResPacer::new();
        pacer.sleep_us(1_000);
    }
}
