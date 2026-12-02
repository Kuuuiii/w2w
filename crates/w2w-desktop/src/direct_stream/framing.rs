//! Framed TCP direct stream reader/writer (`"W2"` media + `"WA"` audio + `"WK"` JSON control).

use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use w2w_proto::{
    AudioFrame, AudioFrameHeader, ControlMessage, MediaFrame, MediaFrameHeader,
    AUDIO_FRAME_HEADER_LEN, AUDIO_FRAME_MAGIC, MEDIA_FRAME_HEADER_LEN, MEDIA_FRAME_MAGIC,
};

use super::{DirectPacket, StreamError, CONTROL_STREAM_MAGIC, MAX_CONTROL_FRAME_BYTES};
use crate::logger::{log_info, log_warn};

/// Per-frame completion deadline once a 2-byte frame magic has been read, preventing framing
/// corruption under short probe timeouts or transient network jitter.
const MID_FRAME_READ_DEADLINE: Duration = Duration::from_secs(5);

/// Thread-safe writer half for an Android-compatible `"W2"` / `"WA"` / `"WK"` direct TCP stream.
#[derive(Clone)]
pub struct DirectStreamWriter {
    inner: Arc<Mutex<BufWriter<TcpStream>>>,
    peer_addr: SocketAddr,
}

impl DirectStreamWriter {
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    /// Transmit a `"WK"` + 4B big-endian len + JSON [`ControlMessage`].
    pub fn send_control(&self, msg: &ControlMessage) -> Result<(), StreamError> {
        let json = msg
            .to_json_bytes()
            .map_err(|e| StreamError::Protocol(e.to_string()))?;
        if json.len() > MAX_CONTROL_FRAME_BYTES {
            return Err(StreamError::Protocol(
                "control frame exceeds 256 KiB".into(),
            ));
        }
        let mut header = [0u8; 6];
        header[0..2].copy_from_slice(&CONTROL_STREAM_MAGIC);
        header[2..6].copy_from_slice(&(json.len() as u32).to_be_bytes());

        let mut guard = self
            .inner
            .lock()
            .map_err(|_| StreamError::Protocol("writer lock poisoned".into()))?;
        guard.write_all(&header)?;
        guard.write_all(&json)?;
        guard.flush()?;
        Ok(())
    }

    /// Transmit a SPEC 24B `"W2"` [`MediaFrame`].
    pub fn send_media_frame(&self, frame: &MediaFrame) -> Result<(), StreamError> {
        let encoded = frame
            .encode()
            .map_err(|e| StreamError::Protocol(e.to_string()))?;
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| StreamError::Protocol("writer lock poisoned".into()))?;
        guard.write_all(&encoded)?;
        guard.flush()?;
        Ok(())
    }

    /// Transmit a 20B `"WA"` [`AudioFrame`] + encoded audio payload.
    pub fn send_audio_frame(&self, frame: &AudioFrame) -> Result<(), StreamError> {
        let encoded = frame
            .encode()
            .map_err(|e| StreamError::Protocol(e.to_string()))?;
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| StreamError::Protocol("writer lock poisoned".into()))?;
        guard.write_all(&encoded)?;
        guard.flush()?;
        Ok(())
    }

    /// Shut down the underlying TCP socket immediately (unblocks blocking reader threads in <1ms).
    pub fn close(&self) {
        if let Ok(guard) = self.inner.lock() {
            let _ = guard.get_ref().shutdown(Shutdown::Both);
        }
    }
}

/// Reader half for an Android-compatible `"W2"` / `"WA"` / `"WK"` direct TCP stream.
pub struct DirectStreamReader {
    reader: BufReader<TcpStream>,
    prefetched_magic: Option<[u8; 2]>,
    pending_magic: Option<u8>,
}

impl DirectStreamReader {
    /// Update the underlying TCP socket read timeout (`None` for pure blocking `recv`).
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.reader.get_ref().set_read_timeout(timeout)
    }

    /// Read the next packet (blocking until data arrives, timeout, or EOF).
    /// Returns `Ok(None)` on non-fatal read timeout (`WouldBlock`/`TimedOut`) between packets
    /// while preserving any partially read first magic byte.
    pub fn read_packet(&mut self) -> Result<Option<DirectPacket>, StreamError> {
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

/// Split a connected `TcpStream` into `(DirectStreamWriter, DirectStreamReader)`.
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
        inner: Arc::new(Mutex::new(BufWriter::with_capacity(64 * 1024, write_clone))),
        peer_addr,
    };
    let reader = DirectStreamReader {
        reader: BufReader::with_capacity(64 * 1024, stream),
        prefetched_magic,
        pending_magic: None,
    };
    Ok((writer, reader))
}

/// Connect as Controller to an Android or Desktop direct-stream host (supports IPv4 & IPv6).
pub fn connect_direct_stream(
    target: SocketAddr,
    connect_timeout: Duration,
    read_timeout: Option<Duration>,
) -> Result<(DirectStreamWriter, DirectStreamReader), StreamError> {
    log_info(
        "stream",
        format!("Connecting direct TCP stream to {target}"),
    );
    let stream = match TcpStream::connect_timeout(&target, connect_timeout) {
        Ok(s) => s,
        Err(e) => {
            log_warn(
                "stream",
                format!("Direct TCP connect to {target} failed: {e}"),
            );
            return Err(StreamError::Io(e));
        }
    };
    log_info(
        "stream",
        format!("Direct TCP stream established with {target}"),
    );
    split_direct_stream(stream, None, read_timeout)
}
