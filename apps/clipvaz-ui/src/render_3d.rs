//! Pure-Rust software flat-shaded 3D turntable rasterizer (`RMP-09`).
//! Renders unit-normalized `.stl` / `.obj` / `.glb` meshes directly into a premultiplied
//! `BGRA8` buffer with Z-buffering, backface culling, and 2-light studio shading.
//! Zero GPU/WebView2 dependencies and 0 MB idle RAM (dropped on hover exit).

use std::fs;
use std::path::Path;

use clipvaz_core::file_list::{FilePreviewCategory, classify_file_path, is_unc_network_path};
use clipvaz_core::mesh3d::{MAX_3D_FILE_BYTES, Mesh3D, parse_mesh_by_ext};

/// Active on-demand 3D turntable preview state.
pub(crate) struct Preview3D {
    pub(crate) clip_id: u64,
    pub(crate) mesh: Mesh3D,
    pub(crate) yaw: f32,
    pub(crate) pitch: f32,
    pub(crate) zoom: f32,
    pub(crate) auto_rotate: bool,
    pub(crate) dragging: bool,
    pub(crate) drag_origin: (i32, i32),
    pub(crate) drag_last: (i32, i32),
    pub(crate) drag_moved: bool,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bgra_premul: Vec<u8>,
    zbuf: Vec<f32>,
}

impl Preview3D {
    /// Loads a local non-UNC `.stl`/`.obj`/`.glb` file and renders its initial turntable frame.
    pub(crate) fn load_from_file(
        clip_id: u64,
        path: &str,
        width: u32,
        height: u32,
        dark: bool,
        accent_rgb: u32,
    ) -> Option<Self> {
        if is_unc_network_path(path)
            || classify_file_path(path) == FilePreviewCategory::SensitiveBlocked
        {
            return None;
        }
        let meta = fs::metadata(Path::new(path)).ok()?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_3D_FILE_BYTES {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let mesh = parse_mesh_by_ext(path, &bytes)?;
        let mut preview = Self::from_mesh(clip_id, mesh, width, height);
        preview.render_frame(dark, accent_rgb);
        Some(preview)
    }

    pub(crate) fn from_mesh(clip_id: u64, mesh: Mesh3D, width: u32, height: u32) -> Self {
        let w = width.clamp(64, 480);
        let h = height.clamp(64, 360);
        let px_count = (w as usize) * (h as usize);
        Self {
            clip_id,
            mesh,
            yaw: 0.55,
            pitch: 0.32,
            zoom: 1.0,
            auto_rotate: true,
            dragging: false,
            drag_origin: (0, 0),
            drag_last: (0, 0),
            drag_moved: false,
            width: w,
            height: h,
            bgra_premul: vec![0u8; px_count * 4],
            zbuf: vec![f32::INFINITY; px_count],
        }
    }

    /// Manually orbits camera yaw/pitch, clamps pitch against gimbal flip, and pauses auto-turntable.
    pub(crate) fn orbit_by(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw = (self.yaw + dyaw) % std::f32::consts::TAU;
        self.pitch = (self.pitch + dpitch).clamp(-1.45, 1.45);
        self.auto_rotate = false;
    }

    /// Adjusts camera zoom clamped within `[0.5, 3.0]`.
    pub(crate) fn zoom_by(&mut self, delta: f32) {
        self.zoom = (self.zoom + delta).clamp(0.5, 3.0);
    }

    /// Compact format and complexity label (e.g. `"OBJ · 8v · 12t"`).
    pub(crate) fn caption(&self) -> String {
        format!(
            "{} · {}v · {}t",
            self.mesh.format.label(),
            self.mesh.vertices.len(),
            self.mesh.triangles.len()
        )
    }

    /// Advances turntable rotation when `auto_rotate` is enabled and renders a flat-shaded frame.
    pub(crate) fn step_and_render(&mut self, dark: bool, accent_rgb: u32) {
        if !self.auto_rotate {
            return;
        }
        self.yaw = (self.yaw + 0.045) % std::f32::consts::TAU;
        self.render_frame(dark, accent_rgb);
    }

    /// Renders `self.mesh` into `self.bgra_premul` with Z-buffer and 2-light studio shading.
    pub(crate) fn render_frame(&mut self, dark: bool, accent_rgb: u32) {
        let w = self.width as usize;
        let h = self.height as usize;
        self.zbuf.fill(f32::INFINITY);

        // Subtle vertical studio backdrop gradient.
        let (bg_top, bg_bot) = if dark {
            ([12u8, 14u8, 20u8], [18u8, 22u8, 30u8])
        } else {
            ([236u8, 239u8, 246u8], [224u8, 229u8, 239u8])
        };
        for y in 0..h {
            let t = y as f32 / (h.max(1) as f32);
            let r = (bg_top[0] as f32 * (1.0 - t) + bg_bot[0] as f32 * t) as u8;
            let g = (bg_top[1] as f32 * (1.0 - t) + bg_bot[1] as f32 * t) as u8;
            let b = (bg_top[2] as f32 * (1.0 - t) + bg_bot[2] as f32 * t) as u8;
            let row = y * w * 4;
            for x in 0..w {
                let off = row + x * 4;
                self.bgra_premul[off] = b;
                self.bgra_premul[off + 1] = g;
                self.bgra_premul[off + 2] = r;
                self.bgra_premul[off + 3] = 255;
            }
        }

        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let scale = (w.min(h) as f32) * 0.92 * self.zoom.clamp(0.5, 3.0);
        let cx = w as f32 * 0.5;
        let cy_scr = h as f32 * 0.5;
        let cam_z = 2.65f32;

        // Project all vertices once.
        let mut proj: Vec<[f32; 3]> = Vec::with_capacity(self.mesh.vertices.len());
        let mut view_pos: Vec<[f32; 3]> = Vec::with_capacity(self.mesh.vertices.len());
        for &[vx, vy, vz] in &self.mesh.vertices {
            // Rotate around Y (turntable yaw), then X (camera pitch).
            let rx = vx * cy + vz * sy;
            let rz1 = -vx * sy + vz * cy;
            let ry = vy * cp - rz1 * sp;
            let rz = vy * sp + rz1 * cp;
            view_pos.push([rx, ry, rz]);
            let inv_z = 1.0 / (cam_z - rz).max(0.25);
            proj.push([
                cx + rx * scale * inv_z,
                cy_scr - ry * scale * inv_z,
                cam_z - rz,
            ]);
        }

        let acc_r = ((accent_rgb >> 16) & 0xff) as f32;
        let acc_g = ((accent_rgb >> 8) & 0xff) as f32;
        let acc_b = (accent_rgb & 0xff) as f32;
        let (base_r, base_g, base_b) = if dark {
            (196.0f32, 206.0f32, 224.0f32)
        } else {
            (88.0f32, 98.0f32, 118.0f32)
        };

        // Key light (top-right-front) + Rim light (bottom-left).
        let key_dir = normalize3([0.55, 0.72, 0.65]);
        let rim_dir = normalize3([-0.70, -0.30, 0.40]);

        for &[i0, i1, i2] in &self.mesh.triangles {
            let (Some(&a), Some(&b), Some(&c)) = (
                view_pos.get(i0 as usize),
                view_pos.get(i1 as usize),
                view_pos.get(i2 as usize),
            ) else {
                continue;
            };
            let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let n = normalize3([
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ]);
            // Two-sided normal so non-manifold STLs/OBJs never appear inside-out.
            let n_face = if n[2] < 0.0 { [-n[0], -n[1], -n[2]] } else { n };
            let diff = dot3(n_face, key_dir).max(0.0);
            let rim = dot3(n_face, rim_dir).max(0.0) * 0.32;
            let amb = if dark { 0.22 } else { 0.30 };
            let lit = (amb + diff * 0.78).min(1.0);
            let cr = (base_r * lit + acc_r * rim).clamp(0.0, 255.0) as u8;
            let cg = (base_g * lit + acc_g * rim).clamp(0.0, 255.0) as u8;
            let cb = (base_b * lit + acc_b * rim).clamp(0.0, 255.0) as u8;

            let p0 = proj[i0 as usize];
            let p1 = proj[i1 as usize];
            let p2 = proj[i2 as usize];
            let area = edge_fn(p0, p1, p2[0], p2[1]);
            if area.abs() < 1e-4 {
                continue;
            }
            let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
            let max_x = p0[0].max(p1[0]).max(p2[0]).ceil().min((w - 1) as f32) as usize;
            let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
            let max_y = p0[1].max(p1[1]).max(p2[1]).ceil().min((h - 1) as f32) as usize;
            if min_x > max_x || min_y > max_y {
                continue;
            }
            let inv_area = 1.0 / area;
            for py in min_y..=max_y {
                let fy = py as f32 + 0.5;
                let row_idx = py * w;
                for px in min_x..=max_x {
                    let fx = px as f32 + 0.5;
                    let w0 = edge_fn(p1, p2, fx, fy) * inv_area;
                    let w1 = edge_fn(p2, p0, fx, fy) * inv_area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                        let z = w0 * p0[2] + w1 * p1[2] + w2 * p2[2];
                        let idx = row_idx + px;
                        if z < self.zbuf[idx] {
                            self.zbuf[idx] = z;
                            let off = idx * 4;
                            self.bgra_premul[off] = cb;
                            self.bgra_premul[off + 1] = cg;
                            self.bgra_premul[off + 2] = cr;
                            self.bgra_premul[off + 3] = 255;
                        }
                    }
                }
            }
        }
    }
}

#[inline]
fn edge_fn(a: [f32; 3], b: [f32; 3], px: f32, py: f32) -> f32 {
    (px - a[0]) * (b[1] - a[1]) - (py - a[1]) * (b[0] - a[0])
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-8 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipvaz_core::mesh3d::Model3DFormat;

    #[test]
    fn renders_unit_cube_into_bgra_buffer_with_shaded_pixels() {
        let cube = Mesh3D {
            format: Model3DFormat::Obj,
            vertices: vec![
                [-0.6, -0.6, -0.6],
                [0.6, -0.6, -0.6],
                [0.6, 0.6, -0.6],
                [-0.6, 0.6, -0.6],
                [-0.6, -0.6, 0.6],
                [0.6, -0.6, 0.6],
                [0.6, 0.6, 0.6],
                [-0.6, 0.6, 0.6],
            ],
            triangles: vec![
                [0, 1, 2],
                [0, 2, 3],
                [4, 6, 5],
                [4, 7, 6],
                [0, 4, 5],
                [0, 5, 1],
                [2, 6, 7],
                [2, 7, 3],
            ],
        };
        let mut p3d = Preview3D::from_mesh(1, cube, 128, 128);
        p3d.render_frame(true, 0x6ea8fe);
        // Verify at least 500 pixels were lit above the dark backdrop.
        let lit_pixels = p3d
            .bgra_premul
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] > 40 || px[1] > 40 || px[2] > 40)
            .count();
        assert!(
            lit_pixels > 500,
            "expected shaded cube pixels, got {lit_pixels}"
        );
        p3d.step_and_render(false, 0x2563eb);
        assert!(p3d.yaw > 0.55);
        assert_eq!(p3d.caption(), "OBJ · 8v · 8t");
        p3d.orbit_by(0.4, 5.0);
        assert!((p3d.pitch - 1.45).abs() < 1e-4);
        assert!(!p3d.auto_rotate);
        let paused_yaw = p3d.yaw;
        p3d.step_and_render(false, 0x2563eb);
        assert!((p3d.yaw - paused_yaw).abs() < 1e-6);
        p3d.zoom_by(10.0);
        assert!((p3d.zoom - 3.0).abs() < 1e-4);
        p3d.zoom_by(-10.0);
        assert!((p3d.zoom - 0.5).abs() < 1e-4);
    }
}
