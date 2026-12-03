//! Framed TCP direct stream reader/writer supporting:
//! - **v1.4.0 Encrypted `"WE"` 1-RTT AEAD mode (Default, Fail-Closed)**:
//!   P-256 ECDH + HKDF-SHA256 + Transcript-bound 4-digit SAS + 32 KiB chunked AES-128-GCM records
//!   with mid-frame Control (`rec_type=1`) and Audio (`rec_type=3`) preemption over fragmented Media
//!   (`rec_type=2`) frames.
//! - **Legacy Cleartext mode (Explicit user opt-in only)**:
//!   `"W2"` media + `"WA"` audio + `"WK"` JSON control for v1.3.2 interop on trusted LAN/Overlay.

use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use w2w_core::{
    GamingKeypair, WeCipher, WeHello, WeReassembler, WeRecordHeader, WeRecordType, WeRole,
    WeSessionKeys, WE_GCM_TAG_LEN, WE_HANDSHAKE_TIMEOUT, WE_HELLO_LEN, WE_MAGIC,
    WE_MAX_RECORD_PLAINTEXT, WE_RECORD_HEADER_LEN,
};
use w2w_proto::{
    AudioFrame, AudioFrameHeader, ControlMessage, MediaFrame, MediaFrameHeader,
    AUDIO_FRAME_HEADER_LEN, AUDIO_FRAME_MAGIC, LOCAL_CAPABILITIES, MEDIA_FRAME_HEADER_LEN,
    MEDIA_FRAME_MAGIC,
};

use super::{DirectPacket, StreamError, CONTROL_STREAM_MAGIC, MAX_CONTROL_FRAME_BYTES};
use crate::logger::{log_info, log_warn};

/// Per-frame completion deadline once a frame/record header has started, preventing framing
/// corruption under short probe timeouts or transient network jitter.
const MID_FRAME_READ_DEADLINE: Duration = Duration::from_secs(5);

struct DirectWriterInner {
    stream: BufWriter<TcpStream>,
    we_tx: Option<WeCipher>,
}

/// Thread-safe writer half for a direct TCP stream (`"WE"` 32 KiB AEAD encrypted or legacy plaintext).
///
/// In encrypted `"WE"` mode, large `"W2"` Media frames are split into `<= 32 KiB` records and the
/// socket/cipher mutex is acquired & released per chunk (while a separate `media_send_lock` keeps
/// chunks of a single Media frame contiguous), allowing urgent `"WK"` Control and `"WA"` Audio
/// records to preempt between video chunks with sub-millisecond latency!
#[derive(Clone)]
pub struct DirectStreamWriter {
    inner: Arc<Mutex<DirectWriterInner>>,
    media_send_lock: Arc<Mutex<()>>,
    peer_addr: SocketAddr,
    encrypted: bool,
}

impl DirectStreamWriter {
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    /// True if this writer encrypts all traffic using DirectStream `"WE"` AES-128-GCM.
    pub fn is_encrypted(&self) -> bool {
        self.encrypted
    }

    /// Transmit a [`ControlMessage`] (encrypted `WeRecordType::Control` or legacy `"WK"` frame).
    pub fn send_control(&self, msg: &ControlMessage) -> Result<(), StreamError> {
        let json = msg
            .to_json_bytes()
            .map_err(|e| StreamError::Protocol(e.to_string()))?;
        if json.len() > MAX_CONTROL_FRAME_BYTES {
            return Err(StreamError::Protocol(
                "control frame exceeds 256 KiB".into(),
            ));
        }

        if self.encrypted {
            self.write_we_chunks_atomic(WeRecordType::Control, &json)
        } else {
            let mut header = [0u8; 6];
            header[0..2].copy_from_slice(&CONTROL_STREAM_MAGIC);
            header[2..6].copy_from_slice(&(json.len() as u32).to_be_bytes());

            let mut guard = self
                .inner
                .lock()
                .map_err(|_| StreamError::Protocol("writer lock poisoned".into()))?;
            guard.stream.write_all(&header)?;
            guard.stream.write_all(&json)?;
            guard.stream.flush()?;
            Ok(())
        }
    }

    /// Transmit a SPEC 24B `"W2"` [`MediaFrame`].
    ///
    /// In encrypted `"WE"` mode, chunks into `<= 32_768 B` records and releases the inner socket
    /// mutex between chunks so urgent Control/Audio messages can interleave immediately.
    pub fn send_media_frame(&self, frame: &MediaFrame) -> Result<(), StreamError> {
        let encoded = frame
            .encode()
            .map_err(|e| StreamError::Protocol(e.to_string()))?;
        if self.encrypted {
            let _media_guard = self
                .media_send_lock
                .lock()
                .map_err(|_| StreamError::Protocol("media send lock poisoned".into()))?;
            let total_chunks = encoded.len().div_ceil(WE_MAX_RECORD_PLAINTEXT);
            for (idx, chunk) in encoded.chunks(WE_MAX_RECORD_PLAINTEXT).enumerate() {
                let more_fragments = idx + 1 < total_chunks;
                let mut guard = self
                    .inner
                    .lock()
                    .map_err(|_| StreamError::Protocol("writer lock poisoned".into()))?;
                let DirectWriterInner { stream, we_tx } = &mut *guard;
                let cipher = we_tx.as_mut().ok_or_else(|| {
                    StreamError::Protocol("missing WE cipher on encrypted writer".into())
                })?;
                cipher.write_record(stream, WeRecordType::Media, more_fragments, chunk)?;
                stream.flush()?;
            }
            Ok(())
        } else {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| StreamError::Protocol("writer lock poisoned".into()))?;
            guard.stream.write_all(&encoded)?;
            guard.stream.flush()?;
            Ok(())
        }
    }

    /// Transmit a 20B `"WA"` [`AudioFrame`] + encoded audio payload.
    pub fn send_audio_frame(&self, frame: &AudioFrame) -> Result<(), StreamError> {
        let encoded = frame
            .encode()
            .map_err(|e| StreamError::Protocol(e.to_string()))?;
        if self.encrypted {
            self.write_we_chunks_atomic(WeRecordType::Audio, &encoded)
        } else {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| StreamError::Protocol("writer lock poisoned".into()))?;
            guard.stream.write_all(&encoded)?;
            guard.stream.flush()?;
            Ok(())
        }
    }

    fn write_we_chunks_atomic(
        &self,
        rec_type: WeRecordType,
        payload: &[u8],
    ) -> Result<(), StreamError> {
        let total_chunks = payload.len().div_ceil(WE_MAX_RECORD_PLAINTEXT);
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| StreamError::Protocol("writer lock poisoned".into()))?;
        let DirectWriterInner { stream, we_tx } = &mut *guard;
        let cipher = we_tx
            .as_mut()
            .ok_or_else(|| StreamError::Protocol("missing WE cipher on encrypted writer".into()))?;
        for (idx, chunk) in payload.chunks(WE_MAX_RECORD_PLAINTEXT).enumerate() {
            let more_fragments = idx + 1 < total_chunks;
            cipher.write_record(stream, rec_type, more_fragments, chunk)?;
        }
        stream.flush()?;
        Ok(())
    }

    /// Shut down the underlying TCP socket immediately (unblocks blocking reader threads in <1ms).
    pub fn close(&self) {
        if let Ok(guard) = self.inner.lock() {
            let _ = guard.stream.get_ref().shutdown(Shutdown::Both);
        }
    }
}

struct WeReaderState {
    cipher: WeCipher,
    reassembler: WeReassembler,
}

/// Reader half for a direct TCP stream (`"WE"` 32 KiB AEAD encrypted or legacy `"W2"`/`"WA"`/`"WK"`).
pub struct DirectStreamReader {
    reader: BufReader<TcpStream>,
    prefetched_magic: Option<[u8; 2]>,
    pending_magic: Option<u8>,
    we_rx: Option<WeReaderState>,
}

impl DirectStreamReader {
    /// True if this reader authenticates & decrypts `"WE"` AES-128-GCM records.
    pub fn is_encrypted(&self) -> bool {
        self.we_rx.is_some()
    }

    /// Update the underlying TCP socket read timeout (`None` for pure blocking `recv`).
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.reader.get_ref().set_read_timeout(timeout)
    }

    /// Read the next packet (blocking until data arrives, timeout, or EOF).
    /// Returns `Ok(None)` on non-fatal read timeout (`WouldBlock`/`TimedOut`) between packets
    /// while preserving any partially read first byte.
    pub fn read_packet(&mut self) -> Result<Option<DirectPacket>, StreamError> {
        if self.we_rx.is_some() {
            return self.read_we_packet();
        }
        self.read_legacy_packet()
    }

    fn read_we_packet(&mut self) -> Result<Option<DirectPacket>, StreamError> {
        loop {
            let b0 = if let Some(first) = self.pending_magic {
                first
            } else {
                match read_single_byte(&mut self.reader)? {
                    Some(b) => {
                        self.pending_magic = Some(b);
                        b
                    }
                    None => return Ok(None),
                }
            };

            let b1 = match read_single_byte(&mut self.reader)? {
                Some(b) => b,
                None => return Ok(None),
            };
            self.pending_magic = None;

            let mut hdr_buf = [0u8; WE_RECORD_HEADER_LEN];
            hdr_buf[0] = b0;
            hdr_buf[1] = b1;
            read_exact_with_deadline(&mut self.reader, &mut hdr_buf[2..], MID_FRAME_READ_DEADLINE)?;

            let header = WeRecordHeader::decode(&hdr_buf)?;
            let body_len = (header.pt_len as usize) + WE_GCM_TAG_LEN;
            let mut body = vec![0u8; body_len];
            read_exact_with_deadline(&mut self.reader, &mut body, MID_FRAME_READ_DEADLINE)?;

            let completed = {
                let we = self
                    .we_rx
                    .as_mut()
                    .expect("we_rx checked Some before read_we_packet");
                let plaintext = we.cipher.open_record_parts(&header, &body)?;
                we.reassembler.push(&header, plaintext)?
            };

            let Some((rec_type, payload)) = completed else {
                // Multi-chunk Media frame still collecting remaining 32 KiB fragments.
                continue;
            };

            match rec_type {
                WeRecordType::Media => {
                    let frame = MediaFrame::decode(&payload)
                        .map_err(|e| StreamError::Protocol(e.to_string()))?;
                    return Ok(Some(DirectPacket::Media(frame)));
                }
                WeRecordType::Audio => {
                    let frame = AudioFrame::decode(&payload)
                        .map_err(|e| StreamError::Protocol(e.to_string()))?;
                    return Ok(Some(DirectPacket::Audio(frame)));
                }
                WeRecordType::Control => {
                    // Accept canonical raw UTF-8 JSON bytes (and tolerate legacy "WK"+len4 prefix).
                    let json_slice = if payload.len() >= 6 && payload[0..2] == CONTROL_STREAM_MAGIC
                    {
                        let decl =
                            u32::from_be_bytes([payload[2], payload[3], payload[4], payload[5]])
                                as usize;
                        if decl == payload.len() - 6 {
                            &payload[6..]
                        } else {
                            payload.as_slice()
                        }
                    } else {
                        payload.as_slice()
                    };
                    match ControlMessage::from_json_tolerant(json_slice) {
                        Ok(Some(msg)) => return Ok(Some(DirectPacket::Control(msg))),
                        Ok(None) => {
                            log_warn(
                                "stream",
                                format!(
                                    "Skipping unknown future encrypted control message ({} bytes)",
                                    json_slice.len()
                                ),
                            );
                            continue;
                        }
                        Err(e) => return Err(StreamError::Protocol(e.to_string())),
                    }
                }
            }
        }
    }

    fn read_legacy_packet(&mut self) -> Result<Option<DirectPacket>, StreamError> {
        loop {
            let magic = if let Some(m) = self.prefetched_magic.take() {
                m
            } else {
                let b0 = if let Some(first) = self.pending_magic {
                    first
                } else {
                    match read_single_byte(&mut self.reader)? {
                        Some(b) => {
                            self.pending_magic = Some(b);
                            b
                        }
                        None => return Ok(None),
                    }
                };

                let b1 = match read_single_byte(&mut self.reader)? {
                    Some(b) => b,
                    None => {
                        // Preserve `pending_magic` so the next call completes the 2-byte magic cleanly.
                        return Ok(None);
                    }
                };
                self.pending_magic = None;
                [b0, b1]
            };

            if magic == MEDIA_FRAME_MAGIC {
                let mut header_buf = [0u8; MEDIA_FRAME_HEADER_LEN];
                header_buf[0..2].copy_from_slice(&magic);
                read_exact_with_deadline(
                    &mut self.reader,
                    &mut header_buf[2..],
                    MID_FRAME_READ_DEADLINE,
                )?;
                let header = MediaFrameHeader::decode(&header_buf)
                    .map_err(|e| StreamError::Protocol(e.to_string()))?;
                let mut payload = vec![0u8; header.payload_len as usize];
                read_exact_with_deadline(&mut self.reader, &mut payload, MID_FRAME_READ_DEADLINE)?;
                return Ok(Some(DirectPacket::Media(MediaFrame { header, payload })));
            } else if magic == AUDIO_FRAME_MAGIC {
                let mut header_buf = [0u8; AUDIO_FRAME_HEADER_LEN];
                header_buf[0..2].copy_from_slice(&magic);
                read_exact_with_deadline(
                    &mut self.reader,
                    &mut header_buf[2..],
                    MID_FRAME_READ_DEADLINE,
                )?;
                let header = AudioFrameHeader::decode(&header_buf)
                    .map_err(|e| StreamError::Protocol(e.to_string()))?;
                let mut payload = vec![0u8; header.payload_len as usize];
                read_exact_with_deadline(&mut self.reader, &mut payload, MID_FRAME_READ_DEADLINE)?;
                return Ok(Some(DirectPacket::Audio(AudioFrame { header, payload })));
            } else if magic == CONTROL_STREAM_MAGIC {
                let mut len_buf = [0u8; 4];
                read_exact_with_deadline(&mut self.reader, &mut len_buf, MID_FRAME_READ_DEADLINE)?;
                let len = u32::from_be_bytes(len_buf) as usize;
                if len == 0 || len > MAX_CONTROL_FRAME_BYTES {
                    return Err(StreamError::Protocol(format!(
                        "invalid control frame length: {len}"
                    )));
                }
                let mut payload = vec![0u8; len];
                read_exact_with_deadline(&mut self.reader, &mut payload, MID_FRAME_READ_DEADLINE)?;
                match ControlMessage::from_json_tolerant(&payload) {
                    Ok(Some(msg)) => return Ok(Some(DirectPacket::Control(msg))),
                    Ok(None) => {
                        log_warn(
                            "stream",
                            format!("Skipping unknown future control message ({len} bytes)"),
                        );
                        continue;
                    }
                    Err(e) => return Err(StreamError::Protocol(e.to_string())),
                }
            } else {
                return Err(StreamError::Protocol(format!(
                    "unknown stream frame magic: 0x{:02X} 0x{:02X}",
                    magic[0], magic[1]
                )));
            }
        }
    }
}

/// Result of establishing a Controller direct TCP stream (either `"WE"` AEAD encrypted or explicit
/// legacy plaintext fallback).
pub struct ConnectedDirectStream {
    pub writer: DirectStreamWriter,
    pub reader: DirectStreamReader,
    pub is_encrypted: bool,
    pub we_sas_code: Option<String>,
    pub we_peer_caps: Option<u32>,
}

/// Read one byte from `reader`, returning `Ok(None)` on `WouldBlock`/`TimedOut` and
/// `Err(UnexpectedEof)` on EOF.
fn read_single_byte<R: Read>(reader: &mut R) -> Result<Option<u8>, std::io::Error> {
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "failed to fill whole buffer",
                ));
            }
            Ok(_) => return Ok(Some(byte[0])),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Fill `buf` completely once a frame magic has already been consumed, tolerating transient
/// `WouldBlock`/`TimedOut`/`Interrupted` up to `deadline_dur` so a frame is never split or lost.
fn read_exact_with_deadline<R: Read>(
    reader: &mut R,
    mut buf: &mut [u8],
    deadline_dur: Duration,
) -> Result<(), std::io::Error> {
    let deadline = Instant::now() + deadline_dur;
    while !buf.is_empty() {
        match reader.read(buf) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "failed to fill whole buffer",
                ));
            }
            Ok(n) => {
                let tmp = buf;
                buf = &mut tmp[n..];
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                if Instant::now() >= deadline {
                    return Err(e);
                }
                if e.kind() == ErrorKind::WouldBlock {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Split a connected `TcpStream` into a legacy cleartext `(DirectStreamWriter, DirectStreamReader)`.
pub fn split_direct_stream(
    stream: TcpStream,
    prefetched_magic: Option<[u8; 2]>,
    read_timeout: Option<Duration>,
) -> Result<(DirectStreamWriter, DirectStreamReader), StreamError> {
    let _ = stream.set_nodelay(true);
    let peer_addr = stream.peer_addr()?;
    let write_clone = stream.try_clone()?;
    write_clone.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_read_timeout(read_timeout)?;

    let writer = DirectStreamWriter {
        inner: Arc::new(Mutex::new(DirectWriterInner {
            stream: BufWriter::with_capacity(64 * 1024, write_clone),
            we_tx: None,
        })),
        media_send_lock: Arc::new(Mutex::new(())),
        peer_addr,
        encrypted: false,
    };
    let reader = DirectStreamReader {
        reader: BufReader::with_capacity(64 * 1024, stream),
        prefetched_magic,
        pending_magic: None,
        we_rx: None,
    };
    Ok((writer, reader))
}

/// Split a connected `TcpStream` into an encrypted `"WE"` 32 KiB AES-128-GCM
/// `(DirectStreamWriter, DirectStreamReader)` pair.
pub fn split_encrypted_direct_stream(
    stream: TcpStream,
    tx_cipher: WeCipher,
    rx_cipher: WeCipher,
    read_timeout: Option<Duration>,
) -> Result<(DirectStreamWriter, DirectStreamReader), StreamError> {
    let _ = stream.set_nodelay(true);
    let peer_addr = stream.peer_addr()?;
    let write_clone = stream.try_clone()?;
    write_clone.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_read_timeout(read_timeout)?;

    let writer = DirectStreamWriter {
        inner: Arc::new(Mutex::new(DirectWriterInner {
            stream: BufWriter::with_capacity(64 * 1024, write_clone),
            we_tx: Some(tx_cipher),
        })),
        media_send_lock: Arc::new(Mutex::new(())),
        peer_addr,
        encrypted: true,
    };
    let reader = DirectStreamReader {
        reader: BufReader::with_capacity(64 * 1024, stream),
        prefetched_magic: None,
        pending_magic: None,
        we_rx: Some(WeReaderState {
            cipher: rx_cipher,
            reassembler: WeReassembler::new(),
        }),
    };
    Ok((writer, reader))
}

/// Connect as Controller using `"WE"` 1-RTT AES-128-GCM encryption (default, Fail-Closed).
///
/// - Sends 89B `WeHello(Controller)` and awaits the Host's 89B `WeHello(Host)` within `3s`.
/// - Derives Transcript-bound 4-digit SAS & directional AES-128-GCM keys.
/// - **Fail-Closed**: When `allow_legacy_plaintext == false` (default), rejects peers that do not
///   complete `"WE"` with a clear actionable error (never silently downgrades!).
/// - When `allow_legacy_plaintext == true` (explicit user opt-in for legacy v1.3.2 peers on trusted
///   LAN/Overlay), reconnects in legacy cleartext mode and sets `is_encrypted = false`.
pub fn connect_direct_stream_with_options(
    target: SocketAddr,
    local_caps: u32,
    allow_legacy_plaintext: bool,
    connect_timeout: Duration,
    read_timeout: Option<Duration>,
) -> Result<ConnectedDirectStream, StreamError> {
    log_info(
        "stream",
        format!(
            "Connecting DirectStream TCP to {target} (encrypted_we=true, allow_legacy_plaintext={allow_legacy_plaintext})"
        ),
    );
    let mut stream = match TcpStream::connect_timeout(&target, connect_timeout) {
        Ok(s) => s,
        Err(e) => {
            log_warn(
                "stream",
                format!("Direct TCP connect to {target} failed: {e}"),
            );
            return Err(StreamError::Io(e));
        }
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(WE_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WE_HANDSHAKE_TIMEOUT));

    let ctrl_kp = GamingKeypair::generate();
    let ctrl_hello = WeHello::generate(WeRole::Controller, local_caps, &ctrl_kp);
    let ctrl_wire = ctrl_hello.encode();

    if let Err(e) = stream.write_all(&ctrl_wire).and_then(|_| stream.flush()) {
        return Err(StreamError::Io(e));
    }

    let mut host_hello_buf = [0u8; WE_HELLO_LEN];
    let handshake_res: Result<WeHello, String> = match stream.read_exact(&mut host_hello_buf[0..2])
    {
        Ok(()) if host_hello_buf[0..2] == WE_MAGIC => {
            match stream.read_exact(&mut host_hello_buf[2..]) {
                Ok(()) => WeHello::decode(&host_hello_buf).map_err(|e| e.to_string()),
                Err(e) => Err(format!("truncated WE Host Hello: {e}")),
            }
        }
        Ok(()) => Err(format!(
            "peer replied with non-WE magic 0x{:02X} 0x{:02X} (likely legacy v1.3.2 plaintext host)",
            host_hello_buf[0], host_hello_buf[1]
        )),
        Err(e) => Err(format!("WE handshake read failed: {e}")),
    };

    match handshake_res {
        Ok(host_hello) => {
            let keys = WeSessionKeys::derive_from_handshake(
                WeRole::Controller,
                &ctrl_kp,
                &ctrl_hello,
                &host_hello,
            )?;
            let tx_cipher = keys.to_cipher(WeRole::Controller);
            let rx_cipher = keys.to_cipher(WeRole::Controller);
            let (writer, reader) =
                split_encrypted_direct_stream(stream, tx_cipher, rx_cipher, read_timeout)?;
            log_info(
                "stream",
                format!(
                    "DirectStream TCP WE AES-128-GCM established with {target} (SAS={}, peer_caps=0x{:X})",
                    keys.sas_code, host_hello.caps
                ),
            );
            Ok(ConnectedDirectStream {
                writer,
                reader,
                is_encrypted: true,
                we_sas_code: Some(keys.sas_code),
                we_peer_caps: Some(host_hello.caps),
            })
        }
        Err(reason) => {
            let _ = stream.shutdown(Shutdown::Both);
            drop(stream);

            if !allow_legacy_plaintext {
                log_warn(
                    "stream",
                    format!(
                        "Fail-Closed: DirectStream WE handshake with {target} failed ({reason}); refusing plaintext downgrade"
                    ),
                );
                return Err(StreamError::Protocol(format!(
                    "Encrypted DirectStream (\"WE\") handshake failed ({reason}). Upgrade the remote host to v1.4+ or explicitly enable \"Allow legacy unencrypted TCP\" for trusted LAN/Overlay interop."
                )));
            }

            log_warn(
                "stream",
                format!(
                    "WE handshake with {target} failed ({reason}); reconnecting in LEGACY UNENCRYPTED mode (explicit user opt-in)"
                ),
            );
            let legacy_stream = TcpStream::connect_timeout(&target, connect_timeout)?;
            let (writer, reader) = split_direct_stream(legacy_stream, None, read_timeout)?;
            Ok(ConnectedDirectStream {
                writer,
                reader,
                is_encrypted: false,
                we_sas_code: None,
                we_peer_caps: None,
            })
        }
    }
}

/// Connect as Controller in legacy cleartext mode (explicit opt-in / backwards-compat test helper).
pub fn connect_direct_stream_legacy(
    target: SocketAddr,
    connect_timeout: Duration,
    read_timeout: Option<Duration>,
) -> Result<(DirectStreamWriter, DirectStreamReader), StreamError> {
    let stream = TcpStream::connect_timeout(&target, connect_timeout)?;
    split_direct_stream(stream, None, read_timeout)
}

/// Connect as Controller to an Android or Desktop direct-stream host using `"WE"` AEAD encryption
/// (Fail-Closed default).
pub fn connect_direct_stream(
    target: SocketAddr,
    connect_timeout: Duration,
    read_timeout: Option<Duration>,
) -> Result<ConnectedDirectStream, StreamError> {
    connect_direct_stream_with_options(
        target,
        LOCAL_CAPABILITIES,
        false,
        connect_timeout,
        read_timeout,
    )
}
