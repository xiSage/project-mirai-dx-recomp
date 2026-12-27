//! CPU fallback for the host UI. The caller supplies the background each frame.

use host_ui::{OverlayFrame, Texture, Vertex};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Painter {
    textures: HashMap<u64, Texture>,
}

impl Painter {
    pub(super) fn paint(&mut self, frame: &OverlayFrame, rgba: &mut [u8], width: u32, height: u32) {
        for update in &frame.textures {
            let [w, h] = update.size;
            if w == 0 || h == 0 || u64::from(w) * u64::from(h) != (update.rgba.len() / 4) as u64 {
                continue;
            }
            let Some([x, y]) = update.offset else {
                self.textures.insert(update.id, update.clone());
                continue;
            };
            let Some(tex) = self.textures.get_mut(&update.id) else {
                continue;
            };
            if x.checked_add(w).is_none_or(|end| end > tex.size[0])
                || y.checked_add(h).is_none_or(|end| end > tex.size[1])
            {
                continue;
            }
            tex.linear = update.linear;
            for (row, bytes) in update.rgba.chunks_exact(w as usize * 4).enumerate() {
                let start = ((y as usize + row) * tex.size[0] as usize + x as usize) * 4;
                tex.rgba[start..start + bytes.len()].copy_from_slice(bytes);
            }
        }
        for mesh in &frame.meshes {
            let Some(tex) = self.textures.get(&mesh.texture) else {
                continue;
            };
            let [l, t, r, b] = mesh.clip;
            let clip = [l, t, r.min(width), b.min(height)];
            for indices in mesh.indices.as_chunks::<3>().0 {
                let vertices = [0, 1, 2].map(|i| mesh.vertices[indices[i] as usize]);
                triangle(rgba, width, clip, tex, vertices);
            }
        }
        for id in &frame.free {
            self.textures.remove(id);
        }
    }
}

fn sample(tex: &Texture, [u, v]: [f32; 2]) -> [f32; 4] {
    let [w, h] = tex.size;
    let pixel = |x: u32, y: u32| {
        let i = (y.min(h - 1) as usize * w as usize + x.min(w - 1) as usize) * 4;
        [0, 1, 2, 3].map(|c| tex.rgba[i + c] as f32)
    };
    let (x, y) = (u * w as f32, v * h as f32);
    if !tex.linear {
        return pixel(x as u32, y as u32);
    }
    let (x, y) = ((x - 0.5).max(0.0), (y - 0.5).max(0.0));
    let row = |j| {
        let a = pixel(x as u32, j);
        let b = pixel(x as u32 + 1, j);
        [0, 1, 2, 3].map(|c| a[c] + (b[c] - a[c]) * x.fract())
    };
    let a = row(y as u32);
    let b = row(y as u32 + 1);
    [0, 1, 2, 3].map(|c| a[c] + (b[c] - a[c]) * y.fract())
}

fn triangle(
    rgba: &mut [u8],
    width: u32,
    clip: [u32; 4],
    tex: &Texture,
    [a, mut b, mut c]: [Vertex; 3],
) {
    let [ax, ay] = a.position;
    let [bx, by] = b.position;
    let [cx, cy] = c.position;
    let area = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    if area == 0.0 {
        return;
    }
    if area < 0.0 {
        std::mem::swap(&mut b, &mut c);
    }
    // Opposite edges have opposite coefficients. Include only top/left edges
    // so translucent triangles sharing an edge blend exactly once.
    let edges = [(b, c), (c, a), (a, b)].map(|(p, q)| {
        let [x, y] = p.position;
        let [s, t] = q.position;
        (y - t, s - x, x * t - y * s, y > t || (y == t && s > x))
    });
    let [l, t, r, bottom] = clip;
    let xs = l.max(ax.min(bx).min(cx) as u32)..r.min(ax.max(bx).max(cx).ceil() as u32);
    let ys = t.max(ay.min(by).min(cy) as u32)..bottom.min(ay.max(by).max(cy).ceil() as u32);
    let solid = (a.uv == b.uv && b.uv == c.uv).then(|| sample(tex, a.uv));
    for y in ys {
        for x in xs.clone() {
            let weights = edges.map(|(dx, dy, d, inclusive)| {
                let e = dx * (x as f32 + 0.5) + dy * (y as f32 + 0.5) + d;
                if e == 0.0 && !inclusive {
                    -1.0
                } else {
                    e
                }
            });
            if weights.iter().any(|&e| e < 0.0) {
                continue;
            }
            let [wa, wb, wc] = weights.map(|e| e / area.abs());
            let pixel = solid.unwrap_or_else(|| {
                sample(
                    tex,
                    [0, 1].map(|i| wa * a.uv[i] + wb * b.uv[i] + wc * c.uv[i]),
                )
            });
            let src = [0, 1, 2, 3].map(|i| {
                pixel[i]
                    * (wa * a.color[i] as f32 + wb * b.color[i] as f32 + wc * c.color[i] as f32)
                    / 255.0
            });
            let start = (y as usize * width as usize + x as usize) * 4;
            for (dst, value) in rgba[start..start + 4].iter_mut().zip(src) {
                *dst = (value + *dst as f32 * (1.0 - src[3] / 255.0) + 0.5) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use host_ui::Mesh;

    #[test]
    fn patch_then_clip_and_blend_shared_diagonal_once_before_free() {
        let mut painter = Painter::default();
        let mut frame = OverlayFrame::default();
        frame.textures.push(Texture {
            id: 1,
            offset: None,
            size: [2, 2],
            rgba: vec![0; 16],
            linear: false,
        });
        painter.paint(&frame, &mut [], 0, 0);
        frame.textures[0] = Texture {
            id: 1,
            offset: Some([1, 1]),
            size: [1, 1],
            rgba: vec![128, 0, 0, 128],
            linear: false,
        };
        frame.meshes.push(Mesh {
            texture: 1,
            clip: [1, 0, 20, 2],
            vertices: [[0., 0.], [3., 0.], [3., 3.], [0., 3.]]
                .map(|position| Vertex {
                    position,
                    uv: [0.75, 0.75],
                    color: [255; 4],
                })
                .to_vec(),
            indices: vec![0, 1, 2, 0, 3, 2],
        });
        frame.free.push(1);
        let blue = [0, 0, 255, 255];
        let mixed = [128, 0, 127, 255];
        let mut pixels = blue.repeat(6);
        painter.paint(&frame, &mut pixels, 2, 3);
        assert_eq!(pixels, [blue, mixed, blue, mixed, blue, blue].concat());
        assert!(painter.textures.is_empty());
    }

    #[test]
    fn linear_sampling_clamps_at_texel_centres() {
        let tex = Texture {
            id: 1,
            offset: None,
            size: [2, 2],
            rgba: [[0; 4], [32; 4], [64; 4], [128; 4]].concat(),
            linear: true,
        };
        assert_eq!(sample(&tex, [0., 0.]), [0.; 4]);
        assert_eq!(sample(&tex, [0.5, 0.5]), [56.; 4]);
        assert_eq!(sample(&tex, [1., 1.]), [128.; 4]);
    }
}
