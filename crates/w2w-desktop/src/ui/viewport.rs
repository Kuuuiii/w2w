//! Pure geometry & coordinate transform for the remote viewer surface:
//! Fit/Fill scaling, clockwise 0°/90°/180°/270° GPU UV rotation, zoom/pan clamping,
//! and pixel-exact inverse pointer mapping.

use eframe::egui::{self, Color32, Pos2, Rect, Vec2};
use eframe::epaint::{Mesh, Vertex};

/// Remote viewer scaling behavior inside the viewer canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewportScaleMode {
    /// Preserve exact aspect ratio centered on black letterbox/pillarbox bars.
    Fit,
    /// Fill the entire canvas while preserving aspect ratio (center-cropped).
    Fill,
}

/// Shared geometry and coordinate transform for the remote viewer surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportTransform {
    pub canvas_rect: Rect,
    pub video_size: Vec2,
    pub rotation_deg: u16,
    pub scale_mode: ViewportScaleMode,
    pub zoom: f32,
    pub pan: Vec2,
}

impl ViewportTransform {
    pub fn normalized_rotation(&self) -> u16 {
        (((self.rotation_deg % 360) + 45) / 90 % 4) * 90
    }

    pub fn oriented_size(&self) -> Vec2 {
        let rot = self.normalized_rotation();
        if rot == 90 || rot == 270 {
            Vec2::new(self.video_size.y, self.video_size.x)
        } else {
            self.video_size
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

    pub fn clamped_pan(&self) -> Vec2 {
        let rsize = self.rendered_size();
        let max_x = ((rsize.x - self.canvas_rect.width()) * 0.5).max(0.0);
        let max_y = ((rsize.y - self.canvas_rect.height()) * 0.5).max(0.0);
        Vec2::new(
            self.pan.x.clamp(-max_x, max_x),
            self.pan.y.clamp(-max_y, max_y),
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

    /// Build a zero-copy GPU textured quad (`egui::Mesh`) rotated by `rotation_deg` clockwise.
    pub fn build_mesh(&self, texture_id: egui::TextureId) -> Mesh {
        let rect = self.rendered_rect();
        let (uv_tl, uv_tr, uv_br, uv_bl) = match self.normalized_rotation() {
            90 => (
                Pos2::new(0.0, 1.0),
                Pos2::new(0.0, 0.0),
                Pos2::new(1.0, 0.0),
                Pos2::new(1.0, 1.0),
            ),
            180 => (
                Pos2::new(1.0, 1.0),
                Pos2::new(0.0, 1.0),
                Pos2::new(0.0, 0.0),
                Pos2::new(1.0, 0.0),
            ),
            270 => (
                Pos2::new(1.0, 0.0),
                Pos2::new(1.0, 1.0),
                Pos2::new(0.0, 1.0),
                Pos2::new(0.0, 0.0),
            ),
            _ => (
                Pos2::new(0.0, 0.0),
                Pos2::new(1.0, 0.0),
                Pos2::new(1.0, 1.0),
                Pos2::new(0.0, 1.0),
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

    /// Pixel-exact inverse mapping from screen coordinates `pos` to normalized remote video
    /// coordinates `(u, v)` in `[0.0, 1.0]`.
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
            rotation_deg: 0,
            scale_mode: ViewportScaleMode::Fit,
            zoom: 1.0,
            pan: Vec2::ZERO,
        };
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
        assert!(approx(fill.rendered_rect().width(), 1600.0));
        assert!(fill.rendered_rect().height() > 900.0);
        assert_eq!(fill.visible_video_rect(), canvas);
        assert!(fill
            .screen_to_video_norm(Pos2::new(100.0, 450.0), false)
            .is_some());
    }

    #[test]
    fn viewport_transform_all_rotations_match_mesh_uvs_and_inverse_pointer() {
        let canvas = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(1000.0, 1000.0));

        for rot in [0u16, 90, 180, 270] {
            let tf = ViewportTransform {
                canvas_rect: canvas,
                video_size: Vec2::new(1600.0, 800.0),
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
    fn viewport_transform_zoom_and_pan_clamping() {
        let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
        let tf = ViewportTransform {
            canvas_rect: canvas,
            video_size: Vec2::new(1600.0, 800.0),
            rotation_deg: 0,
            scale_mode: ViewportScaleMode::Fit,
            zoom: 2.0,
            pan: Vec2::new(9999.0, -9999.0),
        };
        let clamped = tf.clamped_pan();
        assert!(approx(clamped.x, 400.0));
        assert!(approx(clamped.y, -200.0));

        let (u, v) = tf.screen_to_video_norm(Pos2::new(0.0, 0.0), false).unwrap();
        assert!(approx(u, 0.0));
        assert!(approx(v, 0.5));
    }
}
