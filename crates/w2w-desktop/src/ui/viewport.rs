//! Pure geometry & coordinate transform for the remote viewer surface:
//! Fit/Fill scaling, active-content sub-rectangle UV cropping (`DisplayInfo.content_*`),
//! clockwise 0°/90°/180°/270° GPU UV rotation, zoom/pan clamping, and pixel-exact inverse
//! pointer mapping.

use eframe::egui::{self, Color32, Pos2, Rect, Vec2};
use eframe::epaint::{Mesh, Vertex};

/// Full-frame normalized active content sub-rectangle `[left, top, right, bottom]`.
pub const FULL_CONTENT_RECT: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// Width (logical points) of the collapsed fullscreen top-edge micro-handle.
pub const FULLSCREEN_HANDLE_WIDTH: f32 = 80.0;
/// Height (logical points) of the collapsed fullscreen top-edge micro-handle.
pub const FULLSCREEN_HANDLE_HEIGHT: f32 = 7.0;
/// Dwell time (ms) hovering over the micro-handle before expanding the floating HUD.
pub const FULLSCREEN_HANDLE_HOVER_OPEN_MS: u64 = 250;
/// Grace period (ms) after leaving the unpinned floating HUD before auto-collapsing.
pub const FULLSCREEN_HUD_LEAVE_CLOSE_MS: u64 = 450;

/// Local viewer hotkeys intercepted before remote keyboard forwarding.
/// Bare `F11` is deliberately excluded so remote apps/games receive it unmodified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerLocalHotkey {
    ToggleFullscreen,
    ToggleHud,
    ResetZoom,
}

/// Match local viewer hotkeys (`Ctrl+Alt+Shift+F`, `Ctrl+Alt+Shift+H`, `Ctrl+Alt+Shift+0`).
pub fn match_viewer_local_hotkey(
    key: egui::Key,
    modifiers: egui::Modifiers,
) -> Option<ViewerLocalHotkey> {
    if !(modifiers.ctrl && modifiers.alt && modifiers.shift) {
        return None;
    }
    match key {
        egui::Key::F => Some(ViewerLocalHotkey::ToggleFullscreen),
        egui::Key::H => Some(ViewerLocalHotkey::ToggleHud),
        egui::Key::Num0 => Some(ViewerLocalHotkey::ResetZoom),
        _ => None,
    }
}

/// Compute the top-edge collapsed micro-handle rectangle inside `canvas_rect` at horizontal
/// ratio `x_ratio` in `[0.0, 1.0]`.
pub fn fullscreen_handle_rect(canvas_rect: Rect, x_ratio: f32) -> Rect {
    let w = FULLSCREEN_HANDLE_WIDTH.min((canvas_rect.width() - 16.0).max(24.0));
    let h = FULLSCREEN_HANDLE_HEIGHT;
    let min_x = canvas_rect.min.x + 8.0;
    let max_x = (canvas_rect.max.x - 8.0 - w).max(min_x);
    let desired_left = canvas_rect.min.x + x_ratio.clamp(0.0, 1.0) * canvas_rect.width() - w * 0.5;
    let left = desired_left.clamp(min_x, max_x);
    let top = canvas_rect.min.y + 1.0;
    Rect::from_min_size(Pos2::new(left, top), Vec2::new(w, h))
}

/// Returns `true` when remote pointer events should be suppressed because the pointer is
/// interacting with the visible fullscreen HUD / micro-handle (or an open popup menu).
pub fn should_suppress_remote_pointer(
    pointer_pos: Option<Pos2>,
    hud_rect: Option<Rect>,
    popup_open: bool,
    active_drag_buttons: u8,
) -> bool {
    if active_drag_buttons != 0 {
        return false;
    }
    popup_open
        || hud_rect
            .zip(pointer_pos)
            .is_some_and(|(r, p)| r.contains(p))
}

/// Remote viewer scaling behavior inside the viewer canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewportScaleMode {
    /// Preserve exact aspect ratio centered on black letterbox/pillarbox bars.
    Fit,
    /// Fill the entire canvas while preserving aspect ratio (center-cropped, pannable).
    Fill,
}

/// Shared geometry and coordinate transform for the remote viewer surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportTransform {
    pub canvas_rect: Rect,
    pub video_size: Vec2,
    /// Normalized `[left, top, right, bottom]` active content region inside the encoded frame.
    pub content_rect: [f32; 4],
    pub rotation_deg: u16,
    pub scale_mode: ViewportScaleMode,
    pub zoom: f32,
    pub pan: Vec2,
}

impl ViewportTransform {
    pub fn sanitized_content_rect(&self) -> [f32; 4] {
        let [l, t, r, b] = self.content_rect;
        if !l.is_finite() || !t.is_finite() || !r.is_finite() || !b.is_finite() {
            return FULL_CONTENT_RECT;
        }
        let left = l.clamp(0.0, 0.99);
        let top = t.clamp(0.0, 0.99);
        let right = r.clamp(left + 0.01, 1.0);
        let bottom = b.clamp(top + 0.01, 1.0);
        [left, top, right, bottom]
    }

    pub fn normalized_rotation(&self) -> u16 {
        (((self.rotation_deg % 360) + 45) / 90 % 4) * 90
    }

    pub fn effective_video_size(&self) -> Vec2 {
        let [l, t, r, b] = self.sanitized_content_rect();
        Vec2::new(self.video_size.x * (r - l), self.video_size.y * (b - t))
    }

    pub fn oriented_size(&self) -> Vec2 {
        let eff = self.effective_video_size();
        let rot = self.normalized_rotation();
        if rot == 90 || rot == 270 {
            Vec2::new(eff.y, eff.x)
        } else {
            eff
        }
    }

    pub fn rendered_size(&self) -> Vec2 {
        let oriented = self.oriented_size();
        if oriented.x <= 0.0
            || oriented.y <= 0.0
            || self.canvas_rect.width() <= 0.0
            || self.canvas_rect.height() <= 0.0
        {
            return self.canvas_rect.size();
        }
        let sx = self.canvas_rect.width() / oriented.x;
        let sy = self.canvas_rect.height() / oriented.y;
        let base_scale = match self.scale_mode {
            ViewportScaleMode::Fit => sx.min(sy),
            ViewportScaleMode::Fill => sx.max(sy),
        };
        oriented * base_scale * self.zoom.clamp(1.0, 4.0)
    }

    /// Maximum horizontal and vertical pan offset (in logical points) along each axis.
    pub fn max_pan(&self) -> Vec2 {
        let rsize = self.rendered_size();
        Vec2::new(
            ((rsize.x - self.canvas_rect.width()) * 0.5).max(0.0),
            ((rsize.y - self.canvas_rect.height()) * 0.5).max(0.0),
        )
    }

    /// Returns true whenever the rendered quad overflows the canvas on either axis
    /// (whether due to `zoom > 1.0` OR `ViewportScaleMode::Fill` cropping).
    pub fn can_pan(&self) -> bool {
        let m = self.max_pan();
        m.x > 0.5 || m.y > 0.5
    }

    pub fn clamped_pan(&self) -> Vec2 {
        let max_p = self.max_pan();
        Vec2::new(
            self.pan.x.clamp(-max_p.x, max_p.x),
            self.pan.y.clamp(-max_p.y, max_p.y),
        )
    }

    pub fn rendered_rect(&self) -> Rect {
        let rsize = self.rendered_size();
        let center = self.canvas_rect.center() + self.clamped_pan();
        Rect::from_center_size(center, rsize)
    }

    /// Portion of the rendered video quad currently visible inside `canvas_rect`.
    pub fn visible_video_rect(&self) -> Rect {
        self.rendered_rect().intersect(self.canvas_rect)
    }

    /// Build a zero-copy GPU textured quad (`egui::Mesh`) cropped to `content_rect` and rotated
    /// by `rotation_deg` clockwise.
    pub fn build_mesh(&self, texture_id: egui::TextureId) -> Mesh {
        let rect = self.rendered_rect();
        let [l, t, r, b] = self.sanitized_content_rect();
        let map_uv = |u: f32, v: f32| Pos2::new(l + u * (r - l), t + v * (b - t));

        let (uv_tl, uv_tr, uv_br, uv_bl) = match self.normalized_rotation() {
            90 => (
                map_uv(0.0, 1.0),
                map_uv(0.0, 0.0),
                map_uv(1.0, 0.0),
                map_uv(1.0, 1.0),
            ),
            180 => (
                map_uv(1.0, 1.0),
                map_uv(0.0, 1.0),
                map_uv(0.0, 0.0),
                map_uv(1.0, 0.0),
            ),
            270 => (
                map_uv(1.0, 0.0),
                map_uv(1.0, 1.0),
                map_uv(0.0, 1.0),
                map_uv(0.0, 0.0),
            ),
            _ => (
                map_uv(0.0, 0.0),
                map_uv(1.0, 0.0),
                map_uv(1.0, 1.0),
                map_uv(0.0, 1.0),
            ),
        };

        let mut mesh = Mesh::with_texture(texture_id);
        mesh.vertices = vec![
            Vertex {
                pos: rect.left_top(),
                uv: uv_tl,
                color: Color32::WHITE,
            },
            Vertex {
                pos: rect.right_top(),
                uv: uv_tr,
                color: Color32::WHITE,
            },
            Vertex {
                pos: rect.right_bottom(),
                uv: uv_br,
                color: Color32::WHITE,
            },
            Vertex {
                pos: rect.left_bottom(),
                uv: uv_bl,
                color: Color32::WHITE,
            },
        ];
        mesh.indices = vec![0, 1, 2, 0, 2, 3];
        mesh
    }

    /// Pixel-exact inverse mapping from screen coordinates `pos` to normalized remote active
    /// content coordinates `(u, v)` in `[0.0, 1.0]`.
    pub fn screen_to_video_norm(&self, pos: Pos2, clamp_outside: bool) -> Option<(f32, f32)> {
        let rendered = self.rendered_rect();
        if rendered.width() <= 1.0 || rendered.height() <= 1.0 {
            return None;
        }
        let visible = self.visible_video_rect();
        if !clamp_outside && !visible.contains(pos) {
            return None;
        }

        let rx = ((pos.x - rendered.min.x) / rendered.width()).clamp(0.0, 1.0);
        let ry = ((pos.y - rendered.min.y) / rendered.height()).clamp(0.0, 1.0);

        let (u, v) = match self.normalized_rotation() {
            90 => (ry, 1.0 - rx),
            180 => (1.0 - rx, 1.0 - ry),
            270 => (1.0 - ry, rx),
            _ => (rx, ry),
        };
        Some((u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)))
    }

    /// Compute `(new_zoom, new_pan)` when scaling to `target_zoom` while keeping the visual
    /// content under `anchor_screen_pos` stationary in screen coordinates.
    pub fn zoom_around_point(&self, anchor_screen_pos: Pos2, target_zoom: f32) -> (f32, Vec2) {
        let old_zoom = self.zoom.clamp(1.0, 4.0);
        let new_zoom = if target_zoom.is_finite() {
            target_zoom.clamp(1.0, 4.0)
        } else {
            old_zoom
        };
        if (new_zoom - old_zoom).abs() < 1e-5 {
            return (old_zoom, self.clamped_pan());
        }
        let ratio = new_zoom / old_zoom;
        let old_pan = self.clamped_pan();
        let anchor_offset = anchor_screen_pos - self.canvas_rect.center();
        let raw_pan = anchor_offset - (anchor_offset - old_pan) * ratio;
        let next = ViewportTransform {
            zoom: new_zoom,
            pan: raw_pan,
            ..*self
        };
        (new_zoom, next.clamped_pan())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn viewport_transform_fit_and_fill_black_bar_ignore_and_drag_clamp() {
        let canvas = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(1600.0, 900.0));
        let fit = ViewportTransform {
            canvas_rect: canvas,
            video_size: Vec2::new(900.0, 1600.0),
            content_rect: FULL_CONTENT_RECT,
            rotation_deg: 0,
            scale_mode: ViewportScaleMode::Fit,
            zoom: 1.0,
            pan: Vec2::ZERO,
        };
        assert!(!fit.can_pan());
        let rendered = fit.rendered_rect();
        assert!(approx(rendered.height(), 900.0));
        assert!(approx(rendered.width(), 506.25));
        assert!(approx(rendered.center().x, 800.0));

        assert_eq!(
            fit.screen_to_video_norm(Pos2::new(100.0, 450.0), false),
            None
        );

        let (u, v) = fit
            .screen_to_video_norm(Pos2::new(100.0, 450.0), true)
            .expect("clamped drag must return Some");
        assert!(approx(u, 0.0));
        assert!(approx(v, 0.5));

        let fill = ViewportTransform {
            scale_mode: ViewportScaleMode::Fill,
            ..fit
        };
        assert!(
            fill.can_pan(),
            "Fill mode overflowing vertically must allow panning at zoom=1.0"
        );
        assert!(approx(fill.rendered_rect().width(), 1600.0));
        assert!(fill.rendered_rect().height() > 900.0);
        assert_eq!(fill.visible_video_rect(), canvas);
        assert!(fill
            .screen_to_video_norm(Pos2::new(100.0, 450.0), false)
            .is_some());

        // Panning all the way down brings top edge (v = 0.0) into reach at canvas top (y = 0)
        let fill_top = ViewportTransform {
            pan: Vec2::new(0.0, 99999.0),
            ..fill
        };
        let (_, v_top) = fill_top
            .screen_to_video_norm(Pos2::new(800.0, 0.0), false)
            .expect("top edge reachable after panning");
        assert!(approx(v_top, 0.0));

        // Panning all the way up brings bottom edge (v = 1.0) into reach at canvas bottom (y = 900)
        let fill_bottom = ViewportTransform {
            pan: Vec2::new(0.0, -99999.0),
            ..fill
        };
        let (_, v_bot) = fill_bottom
            .screen_to_video_norm(Pos2::new(800.0, 900.0), false)
            .expect("bottom edge reachable after panning");
        assert!(approx(v_bot, 1.0));
    }

    #[test]
    fn viewport_transform_all_rotations_match_mesh_uvs_and_inverse_pointer() {
        let canvas = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(1000.0, 1000.0));

        for rot in [0u16, 90, 180, 270] {
            let tf = ViewportTransform {
                canvas_rect: canvas,
                video_size: Vec2::new(1600.0, 800.0),
                content_rect: FULL_CONTENT_RECT,
                rotation_deg: rot,
                scale_mode: ViewportScaleMode::Fit,
                zoom: 1.0,
                pan: Vec2::ZERO,
            };
            let mesh = tf.build_mesh(egui::TextureId::Managed(0));
            assert_eq!(mesh.vertices.len(), 4);
            assert_eq!(mesh.indices, vec![0, 1, 2, 0, 2, 3]);

            for vtx in &mesh.vertices {
                let (u, v) = tf
                    .screen_to_video_norm(vtx.pos, true)
                    .expect("corner maps to valid UV");
                assert!(
                    approx(u, vtx.uv.x) && approx(v, vtx.uv.y),
                    "rot={rot}: pos={:?} mapped to ({u}, {v}) != expected uv ({}, {})",
                    vtx.pos,
                    vtx.uv.x,
                    vtx.uv.y
                );
            }

            let r = tf.rendered_rect();
            let p = Pos2::new(r.min.x + 0.25 * r.width(), r.min.y + 0.75 * r.height());
            let (u, v) = tf.screen_to_video_norm(p, false).unwrap();
            let expected = match rot {
                0 => (0.25, 0.75),
                90 => (0.75, 0.75),
                180 => (0.75, 0.25),
                270 => (0.25, 0.25),
                _ => unreachable!(),
            };
            assert!(
                approx(u, expected.0) && approx(v, expected.1),
                "rot={rot}: interior ({u}, {v}) != expected {expected:?}"
            );
        }
    }

    #[test]
    fn viewport_transform_content_rect_crops_uvs_and_keeps_active_coords_normalized() {
        let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 1000.0));
        let tf = ViewportTransform {
            canvas_rect: canvas,
            video_size: Vec2::new(1000.0, 1000.0),
            content_rect: [0.1, 0.2, 0.9, 0.8], // 800 x 600 effective content (4:3)
            rotation_deg: 0,
            scale_mode: ViewportScaleMode::Fit,
            zoom: 1.0,
            pan: Vec2::ZERO,
        };
        let rendered = tf.rendered_rect();
        assert!(approx(rendered.width(), 1000.0));
        assert!(approx(rendered.height(), 750.0));

        let mesh = tf.build_mesh(egui::TextureId::Managed(0));
        assert!(approx(mesh.vertices[0].uv.x, 0.1));
        assert!(approx(mesh.vertices[0].uv.y, 0.2));
        assert!(approx(mesh.vertices[2].uv.x, 0.9));
        assert!(approx(mesh.vertices[2].uv.y, 0.8));

        let (u0, v0) = tf.screen_to_video_norm(rendered.left_top(), true).unwrap();
        let (u1, v1) = tf
            .screen_to_video_norm(rendered.right_bottom(), true)
            .unwrap();
        assert!(approx(u0, 0.0) && approx(v0, 0.0));
        assert!(approx(u1, 1.0) && approx(v1, 1.0));
    }

    #[test]
    fn viewport_transform_zoom_and_pan_clamping() {
        let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
        let tf = ViewportTransform {
            canvas_rect: canvas,
            video_size: Vec2::new(1600.0, 800.0),
            content_rect: FULL_CONTENT_RECT,
            rotation_deg: 0,
            scale_mode: ViewportScaleMode::Fit,
            zoom: 2.0,
            pan: Vec2::new(9999.0, -9999.0),
        };
        assert!(tf.can_pan());
        let clamped = tf.clamped_pan();
        assert!(approx(clamped.x, 400.0));
        assert!(approx(clamped.y, -200.0));

        let (u, v) = tf.screen_to_video_norm(Pos2::new(0.0, 0.0), false).unwrap();
        assert!(approx(u, 0.0));
        assert!(approx(v, 0.5));
    }

    #[test]
    fn viewport_zoom_around_point_keeps_anchor_stationary_across_rotations() {
        let canvas = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(1000.0, 1000.0));
        let anchor = Pos2::new(820.0, 310.0);

        for rot in [0u16, 90, 180, 270] {
            let tf0 = ViewportTransform {
                canvas_rect: canvas,
                video_size: Vec2::new(1000.0, 1000.0),
                content_rect: FULL_CONTENT_RECT,
                rotation_deg: rot,
                scale_mode: ViewportScaleMode::Fit,
                zoom: 1.0,
                pan: Vec2::ZERO,
            };
            let before = tf0.screen_to_video_norm(anchor, false).unwrap();

            let (z1, p1) = tf0.zoom_around_point(anchor, 2.0);
            assert!(approx(z1, 2.0));
            let tf1 = ViewportTransform {
                zoom: z1,
                pan: p1,
                ..tf0
            };
            let after = tf1.screen_to_video_norm(anchor, false).unwrap();
            assert!(
                approx(before.0, after.0) && approx(before.1, after.1),
                "rot={rot}: anchor drifted from {before:?} to {after:?}"
            );

            // Zooming back to 1.0x re-centers cleanly to pan=ZERO
            let (z2, p2) = tf1.zoom_around_point(anchor, 1.0);
            assert!(approx(z2, 1.0));
            assert!(approx(p2.x, 0.0) && approx(p2.y, 0.0));
        }
    }

    #[test]
    fn fullscreen_handle_and_hotkey_matching_never_hijack_f11_or_canvas_edges() {
        let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0));
        let handle = fullscreen_handle_rect(canvas, 0.5);
        assert!(approx(handle.width(), FULLSCREEN_HANDLE_WIDTH));
        assert!(approx(handle.height(), FULLSCREEN_HANDLE_HEIGHT));
        assert!(approx(handle.center().x, 960.0));

        // Top-left, top-right, and bottom-center pixels must remain clickable (not suppressed)
        assert!(!should_suppress_remote_pointer(
            Some(Pos2::new(0.0, 0.0)),
            Some(handle),
            false,
            0
        ));
        assert!(!should_suppress_remote_pointer(
            Some(Pos2::new(1919.0, 0.0)),
            Some(handle),
            false,
            0
        ));
        assert!(!should_suppress_remote_pointer(
            Some(Pos2::new(960.0, 1079.0)),
            Some(handle),
            false,
            0
        ));
        // Inside handle IS suppressed when not dragging
        assert!(should_suppress_remote_pointer(
            Some(handle.center()),
            Some(handle),
            false,
            0
        ));
        // Active remote drag passing over handle is NOT suppressed (prevents stuck mouse buttons)
        assert!(!should_suppress_remote_pointer(
            Some(handle.center()),
            Some(handle),
            false,
            1
        ));

        // Hotkey matcher: bare F11 is NEVER intercepted
        assert_eq!(
            match_viewer_local_hotkey(egui::Key::F11, egui::Modifiers::NONE),
            None
        );
        let cas = egui::Modifiers {
            ctrl: true,
            alt: true,
            shift: true,
            ..egui::Modifiers::NONE
        };
        assert_eq!(match_viewer_local_hotkey(egui::Key::F11, cas), None);
        assert_eq!(
            match_viewer_local_hotkey(egui::Key::F, cas),
            Some(ViewerLocalHotkey::ToggleFullscreen)
        );
        assert_eq!(
            match_viewer_local_hotkey(egui::Key::H, cas),
            Some(ViewerLocalHotkey::ToggleHud)
        );
        assert_eq!(
            match_viewer_local_hotkey(egui::Key::Num0, cas),
            Some(ViewerLocalHotkey::ResetZoom)
        );
        assert_eq!(
            match_viewer_local_hotkey(egui::Key::F, egui::Modifiers::CTRL),
            None
        );
    }
}
