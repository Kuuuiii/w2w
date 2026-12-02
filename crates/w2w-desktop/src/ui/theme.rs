//! Shared dark theme styling, reusable card/badge/QR widgets, Streamer Privacy Mask helpers,
//! CJK font loader, and embedded 256x256 application icon decoder.

use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, ColorImage, FontData, FontDefinitions, FontFamily, Margin, RichText, Rounding,
    Stroke, TextureHandle, TextureOptions, Vec2,
};
use w2w_proto::{DiagnosticSeverity, DiagnosticTriplet};

use super::app::ActiveTab;
use crate::i18n::{Language, Strings};
use crate::logger::LogLevel;
use crate::qr::generate_qr_rgba;

pub(crate) fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(20, 24, 32);
    visuals.panel_fill = Color32::from_rgb(15, 18, 25);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(30, 38, 52);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(44, 56, 76);
    visuals.widgets.active.bg_fill = Color32::from_rgb(37, 99, 235);
    visuals.selection.bg_fill = Color32::from_rgb(37, 99, 235);
    ctx.set_visuals(visuals);
}

pub(crate) fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(Color32::from_rgb(22, 27, 37))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 46, 61)))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(12.0))
}

pub(crate) fn subcard_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(Color32::from_rgb(28, 34, 46))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(45, 55, 72)))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::symmetric(10.0, 8.0))
}

pub(crate) fn badge(ui: &mut egui::Ui, text: &str, bg: Color32) {
    egui::Frame::none()
        .fill(bg)
        .rounding(Rounding::same(4.0))
        .inner_margin(Margin::symmetric(6.0, 2.0))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .size(11.0)
                    .strong()
                    .color(Color32::WHITE),
            );
        });
}

pub(crate) fn tab_button(
    ui: &mut egui::Ui,
    current: &mut ActiveTab,
    target: ActiveTab,
    label: &str,
) {
    let selected = *current == target;
    let fill = if selected {
        Color32::from_rgb(37, 99, 235)
    } else {
        Color32::from_rgb(30, 36, 48)
    };
    let btn = egui::Button::new(RichText::new(label).color(Color32::WHITE))
        .fill(fill)
        .rounding(Rounding::same(6.0));
    if ui.add(btn).clicked() {
        *current = target;
    }
}

pub(crate) fn render_log_level_button(
    ui: &mut egui::Ui,
    current: &mut Option<LogLevel>,
    target: Option<LogLevel>,
    label: &str,
    active_bg: Color32,
) {
    let selected = *current == target;
    let fill = if selected {
        active_bg
    } else {
        Color32::from_rgb(30, 38, 52)
    };
    let btn = egui::Button::new(
        RichText::new(label)
            .size(12.0)
            .strong()
            .color(Color32::WHITE),
    )
    .fill(fill)
    .rounding(Rounding::same(5.0));
    if ui.add(btn).clicked() {
        *current = target;
    }
}

pub(crate) fn render_diagnostic_card(
    ui: &mut egui::Ui,
    diag: &DiagnosticTriplet,
    lang: Language,
    privacy_mask: bool,
) {
    let s = lang.strings();
    let label = lang.diag_severity(diag.severity);
    let (bg, border, title_color) = match diag.severity {
        DiagnosticSeverity::Info => (
            Color32::from_rgb(17, 35, 30),
            Color32::from_rgb(21, 128, 61),
            Color32::from_rgb(134, 239, 172),
        ),
        DiagnosticSeverity::Warning => (
            Color32::from_rgb(46, 37, 15),
            Color32::from_rgb(202, 138, 4),
            Color32::from_rgb(253, 224, 71),
        ),
        DiagnosticSeverity::Error => (
            Color32::from_rgb(48, 20, 22),
            Color32::from_rgb(185, 28, 28),
            Color32::from_rgb(252, 165, 165),
        ),
    };

    let failure_text = if privacy_mask {
        mask_network_summary(&diag.failure_reason)
    } else {
        diag.failure_reason.clone()
    };
    let local_text = if privacy_mask {
        mask_network_summary(&diag.local_net)
    } else {
        diag.local_net.clone()
    };
    let remote_text = if privacy_mask {
        mask_network_summary(&diag.remote_net)
    } else {
        diag.remote_net.clone()
    };

    egui::Frame::none()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::same(10.0))
        .show(ui, |ui| {
            ui.label(
                RichText::new(format!("[{label}] {failure_text}"))
                    .strong()
                    .color(title_color),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "{}: {}  |  {}: {}",
                    s.diag_local, local_text, s.diag_remote, remote_text
                ))
                .size(12.0)
                .color(Color32::from_rgb(203, 213, 225)),
            );
            ui.label(
                RichText::new(format!("{}: {}", s.diag_action, diag.suggested_action))
                    .size(12.5)
                    .color(Color32::WHITE),
            );
        });
}

pub(crate) fn ensure_qr_texture(
    ctx: &egui::Context,
    cache: &mut Option<(String, TextureHandle)>,
    tex_name: &str,
    payload: &str,
) -> Option<TextureHandle> {
    if let Some((cached_payload, handle)) = cache.as_ref() {
        if cached_payload == payload {
            return Some(handle.clone());
        }
    }
    let (w, h, rgba) = generate_qr_rgba(payload, 3, 5).ok()?;
    let image = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
    let handle = ctx.load_texture(tex_name, image, TextureOptions::NEAREST);
    *cache = Some((payload.to_string(), handle.clone()));
    Some(handle)
}

pub(crate) fn render_qr_box(ui: &mut egui::Ui, tex: &TextureHandle, size_px: f32) {
    egui::Frame::none()
        .fill(Color32::WHITE)
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(8.0))
        .show(ui, |ui| {
            ui.add(egui::Image::new((tex.id(), Vec2::splat(size_px))));
        });
}

// =============================================================================
// Streamer Privacy Mask Helpers
// =============================================================================

/// Mask an IPv4/IPv6 address or `ip:port` / `[ipv6]:port` endpoint for safe display on livestreams.
pub fn mask_ip_or_endpoint(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return match sock {
            SocketAddr::V4(_) => "•••.•••.•••.•••:•••••".into(),
            SocketAddr::V6(_) => "[••••:••••:••••]:•••••".into(),
        };
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(_) => "•••.•••.•••.•••".into(),
            IpAddr::V6(_) => "••••:••••:••••".into(),
        };
    }
    if trimmed.starts_with('[') && trimmed.contains("]:") {
        return "[••••:••••:••••]:•••••".into();
    }
    if trimmed.contains(':') && !trimmed.contains(' ') {
        let colons = trimmed.chars().filter(|&c| c == ':').count();
        if colons >= 2 {
            return "••••:••••:••••".into();
        }
        return "•••.•••.•••.•••:•••••".into();
    }
    "••••••••".into()
}

/// Mask a compact `w2w1:...` connection code while preserving the protocol prefix for clarity.
pub fn mask_connect_code(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("w2w1:") {
        "w2w1:••••••••••••••••••••••••".into()
    } else {
        "••••••••••••••••••••••••".into()
    }
}

/// Redact IPv4 / IPv6 literals and `w2w1:...` tokens inside free-form summaries or log lines.
pub fn mask_network_summary(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let len = bytes.len();

    while start < len {
        // Advance through separators verbatim.
        if is_token_sep(bytes[start]) {
            let ch = text[start..].chars().next().unwrap();
            out.push(ch);
            start += ch.len_utf8();
            continue;
        }
        let mut end = start;
        while end < len && !is_token_sep(bytes[end]) {
            end += 1;
        }
        let token = &text[start..end];
        if token.starts_with("w2w1:") {
            out.push_str(&mask_connect_code(token));
        } else if looks_like_ip_or_endpoint(token) {
            out.push_str(&mask_ip_or_endpoint(token));
        } else {
            // Handle Rust debug list brackets around IPs, e.g. `[100.64.0.9]` or `[192.168.1.1:47821`
            let leading = token.bytes().take_while(|&b| b == b'[').count();
            let trailing = token
                .bytes()
                .rev()
                .take_while(|&b| b == b']')
                .count()
                .min(token.len() - leading);
            let inner = &token[leading..token.len() - trailing];
            if !inner.is_empty() && inner.starts_with("w2w1:") {
                out.push_str(&token[..leading]);
                out.push_str(&mask_connect_code(inner));
                out.push_str(&token[token.len() - trailing..]);
            } else if !inner.is_empty() && looks_like_ip_or_endpoint(inner) {
                out.push_str(&token[..leading]);
                out.push_str(&mask_ip_or_endpoint(inner));
                out.push_str(&token[token.len() - trailing..]);
            } else if leading > 0
                && looks_like_ip_or_endpoint(&token[leading - 1..token.len() - trailing])
            {
                out.push_str(&token[..leading - 1]);
                out.push_str(&mask_ip_or_endpoint(
                    &token[leading - 1..token.len() - trailing],
                ));
                out.push_str(&token[token.len() - trailing..]);
            } else {
                out.push_str(token);
            }
        }
        start = end;
    }
    out
}

fn is_token_sep(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t'
            | b'\n'
            | b'\r'
            | b','
            | b';'
            | b'('
            | b')'
            | b'\''
            | b'"'
            | b'='
            | b'{'
            | b'}'
    )
}

pub(crate) fn looks_like_ip_or_endpoint(token: &str) -> bool {
    let t = token.trim_matches(|c| c == ',' || c == ';');
    if t.parse::<SocketAddr>().is_ok() || t.parse::<IpAddr>().is_ok() {
        return true;
    }
    // Check IPv4:port where port may be non-standard or trailing punctuation
    if let Some((host, port)) = t.rsplit_once(':') {
        if !port.is_empty()
            && port.chars().all(|c| c.is_ascii_digit())
            && host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok()
        {
            return true;
        }
    }
    false
}

/// Render an opaque privacy shield over a QR code in Privacy Mode.
/// Returns `true` when the user explicitly clicks "Reveal QR".
pub(crate) fn render_masked_qr_box(ui: &mut egui::Ui, s: &Strings, size_px: f32) -> bool {
    let mut reveal_clicked = false;
    egui::Frame::none()
        .fill(Color32::from_rgb(30, 34, 46))
        .stroke(Stroke::new(1.5_f32, Color32::from_rgb(180, 83, 9)))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(12.0))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::splat(size_px));
            ui.set_max_size(Vec2::new(size_px + 16.0, size_px + 24.0));
            ui.vertical_centered(|ui| {
                ui.add_space((size_px * 0.18).max(16.0));
                badge(ui, "🔒 PRIVACY", Color32::from_rgb(180, 83, 9));
                ui.add_space(8.0);
                ui.label(
                    RichText::new(s.qr_hidden_title)
                        .strong()
                        .size(13.0)
                        .color(Color32::from_rgb(254, 243, 199)),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(s.qr_hidden_hint)
                        .size(11.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(10.0);
                let btn = egui::Button::new(
                    RichText::new(s.btn_reveal_qr)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(Color32::from_rgb(51, 65, 85));
                if ui.add(btn).clicked() {
                    reveal_clicked = true;
                }
            });
        });
    reveal_clicked
}

// =============================================================================
// CJK Font Loader & Embedded Window Icon
// =============================================================================

/// Register system CJK fonts as fallback in `egui` so Simplified Chinese and Japanese glyphs
/// render crisply without tofu boxes on Windows, macOS, and Linux.
pub(crate) fn install_cjk_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut added_names: Vec<String> = Vec::new();

    for (slot_name, candidates) in cjk_font_candidates() {
        for path in candidates {
            if let Ok(bytes) = fs::read(&path) {
                if bytes.len() > 16 * 1024 {
                    fonts
                        .font_data
                        .insert(slot_name.clone(), FontData::from_owned(bytes));
                    added_names.push(slot_name);
                    break;
                }
            }
        }
    }

    if !added_names.is_empty() {
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            if let Some(list) = fonts.families.get_mut(&family) {
                for name in &added_names {
                    list.push(name.clone());
                }
            }
        }
        ctx.set_fonts(fonts);
    }
}

/// Decode the embedded 256x256 PNG application icon into `egui::IconData` for the native window.
pub(crate) fn load_embedded_window_icon() -> Option<Arc<egui::IconData>> {
    const ICON_PNG: &[u8] = include_bytes!("../../../../assets/icons/w2w-icon-256.png");
    let mut decoder = png::Decoder::new(ICON_PNG);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];

    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        _ => return None,
    };

    Some(Arc::new(egui::IconData {
        rgba,
        width: info.width,
        height: info.height,
    }))
}

fn cjk_font_candidates() -> Vec<(String, Vec<PathBuf>)> {
    let mut groups: Vec<(String, Vec<PathBuf>)> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        if let Some(windir) = std::env::var_os("WINDIR") {
            let fonts_dir = PathBuf::from(windir).join("Fonts");
            groups.push((
                "w2w_cjk_zh".to_string(),
                vec![
                    fonts_dir.join("msyh.ttc"),
                    fonts_dir.join("msyh.ttf"),
                    fonts_dir.join("simhei.ttf"),
                    fonts_dir.join("simsun.ttc"),
                ],
            ));
            groups.push((
                "w2w_cjk_ja".to_string(),
                vec![
                    fonts_dir.join("YuGothM.ttc"),
                    fonts_dir.join("meiryo.ttc"),
                    fonts_dir.join("msgothic.ttc"),
                ],
            ));
        }
    }

    #[cfg(target_os = "macos")]
    {
        groups.push((
            "w2w_cjk_zh".to_string(),
            vec![
                PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
                PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"),
                PathBuf::from("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"),
            ],
        ));
        groups.push((
            "w2w_cjk_ja".to_string(),
            vec![
                PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"),
                PathBuf::from("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc"),
            ],
        ));
    }

    #[cfg(target_os = "linux")]
    {
        groups.push((
            "w2w_cjk_unified".to_string(),
            vec![
                PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
                PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"),
                PathBuf::from("/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc"),
                PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"),
                PathBuf::from("/usr/share/fonts/wqy-zenhei/wqy-zenhei.ttc"),
            ],
        ));
        groups.push((
            "w2w_cjk_ja".to_string(),
            vec![
                PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansJP-Regular.otf"),
                PathBuf::from("/usr/share/fonts/truetype/fonts-japanese-gothic.ttf"),
            ],
        ));
    }

    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_window_icon_decodes_to_256x256_rgba() {
        let icon = load_embedded_window_icon().expect("embedded icon should decode");
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    }

    #[test]
    fn privacy_mask_redacts_ipv4_ipv6_endpoints_and_codes() {
        assert_eq!(
            mask_ip_or_endpoint("192.168.1.25:47821"),
            "•••.•••.•••.•••:•••••"
        );
        assert_eq!(mask_ip_or_endpoint("100.64.0.9"), "•••.•••.•••.•••");
        assert_eq!(
            mask_ip_or_endpoint("[240e:390::10]:47821"),
            "[••••:••••:••••]:•••••"
        );
        assert_eq!(mask_ip_or_endpoint("240e:390::10"), "••••:••••:••••");
        assert_eq!(
            mask_connect_code("w2w1:eyJ2IjoxLCJyb2xlIjoib2ZmZXIifQ"),
            "w2w1:••••••••••••••••••••••••"
        );
        assert_eq!(mask_connect_code(""), "");

        let summary = "LAN=yes, IPv6=yes, Overlay=[100.64.0.9], Public=203.0.113.5:51234";
        let masked = mask_network_summary(summary);
        assert!(!masked.contains("100.64.0.9"));
        assert!(!masked.contains("203.0.113.5"));
        assert!(masked.contains("LAN=yes"));
        assert!(masked.contains("[•••.•••.•••.•••]"));

        let log_line = "candidates=[192.168.1.25:47821, [240e:390::1]:47821] code=w2w1:abc123";
        let masked_log = mask_network_summary(log_line);
        assert!(!masked_log.contains("192.168.1.25"));
        assert!(!masked_log.contains("240e:390::1"));
        assert!(!masked_log.contains("abc123"));
        assert!(masked_log.contains("w2w1:••••"));
    }
}
