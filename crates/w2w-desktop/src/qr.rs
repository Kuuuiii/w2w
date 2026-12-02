//! Pure-Rust QR code generation, QR image decoding (`rqrr`), clipboard QR reading,
//! and unified direct-connect target parsing (LAN IPv4, IPv6, `w2w://`, `w2w1:...`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use std::path::Path;

use qrcode::{Color, EcLevel, QrCode};
use w2w_proto::OFFLINE_SIGNAL_PREFIX;

/// Normalized connection target parsed from user input or a decoded QR payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedTarget {
    /// Compact offline or direct-candidate signal (`w2w1:<base64url(deflate(json))>`).
    OfflineCode(String),
    /// Direct IPv4 socket address (auto-filled with default port if omitted).
    DirectIpv4(SocketAddr),
    /// Direct IPv6 socket address (auto-filled with default port if omitted).
    DirectIpv6(SocketAddr),
    /// Hostname with explicit port (`host:port`).
    DirectHost(String),
}

/// Parse user input or a QR code payload into a normalized [`ParsedTarget`].
///
/// Supported formats:
/// 1. `w2w1:...` compact offline / host QR signal (whitespace/newlines stripped)
/// 2. `w2w://connect?...` or `w2w://[ipv6]:port` / `w2w://ip:port`
/// 3. Bracketed IPv6 with or without port: `[240e:390::1]:47821` or `[240e:390::1]`
/// 4. Bare IPv6 without port: `240e:390::1` (auto-fills `default_port`)
/// 5. IPv4 with port: `192.168.1.88:47821`
/// 6. Bare IPv4 without port: `192.168.1.88` (auto-fills `default_port`)
/// 7. `hostname:port`
pub fn parse_direct_target(raw: &str, default_port: u16) -> Result<ParsedTarget, String> {
    let trimmed = raw.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    if trimmed.is_empty() {
        return Err("Target address or QR payload is empty".into());
    }
    if default_port == 0 {
        return Err("Default port must be non-zero".into());
    }

    // 1. Compact w2w1:... offline / host direct signal (tolerate chat/QR line wraps).
    let compact_no_ws: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact_no_ws.starts_with(OFFLINE_SIGNAL_PREFIX) {
        if compact_no_ws.len() <= OFFLINE_SIGNAL_PREFIX.len() {
            return Err("Incomplete w2w1: payload".into());
        }
        return Ok(ParsedTarget::OfflineCode(compact_no_ws));
    }

    // 2. w2w:// URI scheme
    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "w2w://") {
        return parse_w2w_uri(rest, default_port);
    }

    parse_host_or_ip(trimmed, default_port)
}

fn parse_w2w_uri(rest: &str, default_port: u16) -> Result<ParsedTarget, String> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return Err("Empty w2w:// URI".into());
    }

    // w2w://connect?code=... or w2w://connect?host=...&port=... or w2w://connect?target=...
    if let Some(after_connect) = strip_prefix_ignore_ascii_case(trimmed, "connect") {
        if let Some(query) = after_connect.strip_prefix('?') {
            let mut code_param: Option<String> = None;
            let mut target_param: Option<String> = None;
            let mut host_param: Option<String> = None;
            let mut port_param: Option<u16> = None;

            for pair in query.split('&') {
                if pair.is_empty() {
                    continue;
                }
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                let key = k.trim().to_ascii_lowercase();
                let val = percent_decode(v.trim());
                match key.as_str() {
                    "code" | "signal" | "offer" => {
                        if !val.is_empty() {
                            code_param = Some(val);
                        }
                    }
                    "target" | "addr" | "address" => {
                        if !val.is_empty() {
                            target_param = Some(val);
                        }
                    }
                    "host" | "ip" => {
                        if !val.is_empty() {
                            host_param = Some(val);
                        }
                    }
                    "port" => {
                        let p = val
                            .parse::<u16>()
                            .map_err(|_| format!("Invalid port in w2w:// URI: '{val}'"))?;
                        if p == 0 {
                            return Err("Port in w2w:// URI must be between 1 and 65535".into());
                        }
                        port_param = Some(p);
                    }
                    _ => {}
                }
            }

            if let Some(code) = code_param {
                return parse_direct_target(&code, port_param.unwrap_or(default_port));
            }
            if let Some(target) = target_param {
                return parse_direct_target(&target, port_param.unwrap_or(default_port));
            }
            if let Some(host) = host_param {
                return parse_host_or_ip(&host, port_param.unwrap_or(default_port));
            }
            return Err(
                "w2w://connect URI is missing 'code', 'target', or 'host' parameter".into(),
            );
        }
    }

    // w2w://[ipv6]:port[/...] or w2w://ip:port[/...]
    let authority = trimmed.split(['/', '?']).next().unwrap_or("").trim();
    if authority.is_empty() {
        return Err("Missing host in w2w:// URI".into());
    }
    parse_host_or_ip(authority, default_port)
}

fn parse_host_or_ip(input: &str, default_port: u16) -> Result<ParsedTarget, String> {
    let trimmed = input.trim();

    // 3. Bracketed IPv6: [240e:390::1]:47821 or [240e:390::1]
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((ip_part, after_bracket)) = rest.split_once(']') else {
            return Err(format!("Unclosed IPv6 bracket in '{trimmed}'"));
        };
        let v6: Ipv6Addr = ip_part
            .parse()
            .map_err(|_| format!("Invalid IPv6 address '{ip_part}'"))?;
        let port = if after_bracket.is_empty() {
            default_port
        } else if let Some(port_str) = after_bracket.strip_prefix(':') {
            parse_nonzero_port(port_str)?
        } else {
            return Err(format!(
                "Unexpected suffix after IPv6 address: '{after_bracket}'"
            ));
        };
        return Ok(ParsedTarget::DirectIpv6(SocketAddr::new(
            IpAddr::V6(v6),
            port,
        )));
    }

    // 4. Bare IPv6 without brackets/port: 240e:390::1
    if let Ok(v6) = trimmed.parse::<Ipv6Addr>() {
        return Ok(ParsedTarget::DirectIpv6(SocketAddr::new(
            IpAddr::V6(v6),
            default_port,
        )));
    }

    // 5. IPv4 with port: 192.168.1.88:47821
    if let Ok(sock_v4) = trimmed.parse::<SocketAddrV4>() {
        if sock_v4.port() == 0 {
            return Err("Port must be between 1 and 65535".into());
        }
        return Ok(ParsedTarget::DirectIpv4(SocketAddr::V4(sock_v4)));
    }

    // 6. Bare IPv4 without port: 192.168.1.88
    if let Ok(v4) = trimmed.parse::<Ipv4Addr>() {
        return Ok(ParsedTarget::DirectIpv4(SocketAddr::new(
            IpAddr::V4(v4),
            default_port,
        )));
    }

    // 7. Hostname:port (ensure host does not contain ':' so malformed IPv6 is rejected clearly)
    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        if host.contains(':') {
            return Err(format!(
                "Invalid IPv6 address '{trimmed}'. Wrap IPv6 with port in brackets, e.g. [240e:390::1]:{default_port}"
            ));
        }
        let port = parse_nonzero_port(port_str)?;
        if is_valid_hostname(host) {
            return Ok(ParsedTarget::DirectHost(format!("{host}:{port}")));
        }
        return Err(format!("Invalid host '{host}' in target '{trimmed}'"));
    }

    Err(format!(
        "Could not parse target '{trimmed}'. Expected IPv4, IPv6, hostname:port, w2w:// URI, or w2w1: code."
    ))
}

fn parse_nonzero_port(port_str: &str) -> Result<u16, String> {
    let port = port_str
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("Invalid port '{port_str}'"))?;
    if port == 0 {
        return Err("Port must be between 1 and 65535".into());
    }
    Ok(port)
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host.starts_with('.') || host.ends_with('.') || host.starts_with('-') || host.ends_with('-')
    {
        return false;
    }
    // Reject all-numeric dotted strings (malformed IPv4 like 999.999.1.1).
    let looks_like_bad_ipv4 = host
        .split('.')
        .all(|label| !label.is_empty() && label.chars().all(|c| c.is_ascii_digit()));
    if looks_like_bad_ipv4 {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    })
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let prefix_len = prefix.len();
    if s.len() < prefix_len || !s.is_char_boundary(prefix_len) {
        return None;
    }
    if s[..prefix_len].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix_len..])
    } else {
        None
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Generate a high-contrast white-background black-module RGBA QR code image suitable
/// for uploading directly into `egui::ColorImage`.
pub fn generate_qr_rgba(
    payload: &str,
    quiet_zone_modules: usize,
    module_px: usize,
) -> Result<(u32, u32, Vec<u8>), String> {
    if payload.is_empty() {
        return Err("QR payload must not be empty".into());
    }
    let preferred_ec = if payload.len() > 100 {
        EcLevel::L
    } else {
        EcLevel::M
    };
    let code = QrCode::with_error_correction_level(payload.as_bytes(), preferred_ec)
        .or_else(|_| QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::L))
        .map_err(|e| format!("Failed to encode QR code: {e}"))?;

    let matrix_w = code.width();
    let module_px = module_px.max(1);
    let total_modules = matrix_w + quiet_zone_modules.saturating_mul(2);
    let img_dim = total_modules
        .checked_mul(module_px)
        .ok_or_else(|| "QR image dimensions overflow".to_string())?;
    let total_bytes = img_dim
        .checked_mul(img_dim)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "QR image buffer size overflow".to_string())?;

    // Pure opaque white background.
    let mut rgba = vec![255u8; total_bytes];

    for my in 0..matrix_w {
        for mx in 0..matrix_w {
            if code[(mx, my)] == Color::Dark {
                let start_x = (mx + quiet_zone_modules) * module_px;
                let start_y = (my + quiet_zone_modules) * module_px;
                for dy in 0..module_px {
                    let row_offset = (start_y + dy) * img_dim;
                    for dx in 0..module_px {
                        let px_idx = (row_offset + start_x + dx) * 4;
                        rgba[px_idx] = 0;
                        rgba[px_idx + 1] = 0;
                        rgba[px_idx + 2] = 0;
                        rgba[px_idx + 3] = 255;
                    }
                }
            }
        }
    }

    Ok((img_dim as u32, img_dim as u32, rgba))
}

/// Decode the first valid QR code found in an unmultiplied RGBA pixel buffer using `rqrr`.
pub fn decode_qr_from_rgba(width: usize, height: usize, rgba: &[u8]) -> Result<String, String> {
    if width == 0 || height == 0 {
        return Err("Image dimensions must be non-zero".into());
    }
    let expected_len = width
        .checked_mul(height)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "Image dimensions overflow".to_string())?;
    if rgba.len() < expected_len {
        return Err("RGBA buffer is smaller than declared dimensions".into());
    }

    let mut luma = vec![255u8; width * height];
    for (idx, px) in rgba[..expected_len].as_chunks::<4>().0.iter().enumerate() {
        let r = px[0] as u32;
        let g = px[1] as u32;
        let b = px[2] as u32;
        let a = px[3] as u32;
        let gray = (77 * r + 150 * g + 29 * b) >> 8;
        // Composite transparency against a white background so transparent PNG QR codes decode cleanly.
        let composited = (gray * a + 255 * (255 - a)) / 255;
        luma[idx] = composited as u8;
    }

    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| luma[y * width + x]);
    let grids = prepared.detect_grids();
    for grid in grids {
        if let Ok((_meta, content)) = grid.decode() {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
    }

    Err("No readable QR code found in image".into())
}

/// Open an image file (`png`, `jpeg`, `bmp`, `webp`) and decode its QR code payload.
pub fn decode_qr_from_image_file(path: &Path) -> Result<String, String> {
    if !path.exists() {
        return Err(format!("Image file not found: {}", path.display()));
    }
    let img = image::open(path).map_err(|e| format!("Failed to open image file: {e}"))?;
    let rgba = img.to_rgba8();
    decode_qr_from_rgba(rgba.width() as usize, rgba.height() as usize, rgba.as_raw())
}

/// Read an image (or image file path) from the OS clipboard and decode its QR code payload.
pub fn decode_qr_from_clipboard() -> Result<String, String> {
    let mut clipboard =
        arboard::Clipboard::new().map_err(|e| format!("Clipboard unavailable: {e}"))?;

    if let Ok(img) = clipboard.get_image() {
        return decode_qr_from_rgba(img.width, img.height, img.bytes.as_ref());
    }

    if let Ok(text) = clipboard.get_text() {
        let trimmed = text.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if !trimmed.is_empty() {
            let candidate_path = Path::new(trimmed);
            if candidate_path.is_file() {
                return decode_qr_from_image_file(candidate_path);
            }
        }
    }

    Err("No QR image found in clipboard (copy a screenshot of the QR code first)".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_generate_and_decode_roundtrip_short_and_w2w1_payload() {
        let short_payload = "w2w://[240e:390::1]:47821";
        let (w, h, rgba) = generate_qr_rgba(short_payload, 4, 4).expect("generate short QR");
        assert_eq!(w, h);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        let decoded = decode_qr_from_rgba(w as usize, h as usize, &rgba).expect("decode short QR");
        assert_eq!(decoded, short_payload);

        // Longer w2w1: payload simulating a multi-candidate host direct connect QR code
        let w2w1_payload = "w2w1:eJxLTEpOSU0sSixJLS5JycxLLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJLEpJ";
        let (w2, h2, rgba2) = generate_qr_rgba(w2w1_payload, 4, 3).expect("generate w2w1 QR");
        let decoded2 =
            decode_qr_from_rgba(w2 as usize, h2 as usize, &rgba2).expect("decode w2w1 QR");
        assert_eq!(decoded2, w2w1_payload);
    }

    #[test]
    fn qr_image_file_png_roundtrip() {
        let payload = "192.168.1.88:47821";
        let (w, h, rgba) = generate_qr_rgba(payload, 4, 4).unwrap();
        let img = image::RgbaImage::from_raw(w, h, rgba).expect("valid rgba image");

        let unique = format!(
            "w2w-qr-test-{}.png",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        img.save(&path).expect("save png");

        let decoded = decode_qr_from_image_file(&path).expect("decode from png file");
        assert_eq!(decoded, payload);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parse_direct_target_handles_all_supported_formats() {
        assert_eq!(
            parse_direct_target("  w2w1:abc\n123  ", 47821).unwrap(),
            ParsedTarget::OfflineCode("w2w1:abc123".into())
        );

        assert_eq!(
            parse_direct_target("192.168.1.88:47821", 47821).unwrap(),
            ParsedTarget::DirectIpv4("192.168.1.88:47821".parse().unwrap())
        );

        assert_eq!(
            parse_direct_target("192.168.1.88", 47821).unwrap(),
            ParsedTarget::DirectIpv4("192.168.1.88:47821".parse().unwrap())
        );

        assert_eq!(
            parse_direct_target("[240e:390::1]:47821", 47821).unwrap(),
            ParsedTarget::DirectIpv6("[240e:390::1]:47821".parse().unwrap())
        );

        assert_eq!(
            parse_direct_target("[240e:390::1]", 47821).unwrap(),
            ParsedTarget::DirectIpv6("[240e:390::1]:47821".parse().unwrap())
        );

        assert_eq!(
            parse_direct_target("240e:390::1", 47821).unwrap(),
            ParsedTarget::DirectIpv6("[240e:390::1]:47821".parse().unwrap())
        );

        assert_eq!(
            parse_direct_target("w2w://[240e:390::1]:47821", 47821).unwrap(),
            ParsedTarget::DirectIpv6("[240e:390::1]:47821".parse().unwrap())
        );

        assert_eq!(
            parse_direct_target("w2w://192.168.1.88:47821", 47821).unwrap(),
            ParsedTarget::DirectIpv4("192.168.1.88:47821".parse().unwrap())
        );

        assert_eq!(
            parse_direct_target("w2w://connect?code=w2w1%3Axyz999", 47821).unwrap(),
            ParsedTarget::OfflineCode("w2w1:xyz999".into())
        );

        assert_eq!(
            parse_direct_target("w2w://connect?host=240e%3A390%3A%3A1&port=47829", 47821).unwrap(),
            ParsedTarget::DirectIpv6("[240e:390::1]:47829".parse().unwrap())
        );

        assert_eq!(
            parse_direct_target("my-host.local:47821", 47821).unwrap(),
            ParsedTarget::DirectHost("my-host.local:47821".into())
        );

        // Invalid targets must return Err
        assert!(parse_direct_target("", 47821).is_err());
        assert!(parse_direct_target("999.999.1.1:47821", 47821).is_err());
        assert!(parse_direct_target("192.168.1.1:0", 47821).is_err());
        assert!(parse_direct_target("[240e:390::1", 47821).is_err());
    }
}
