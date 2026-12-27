use std::f32::consts::TAU;
use std::sync::Mutex;

pub(super) struct Texture {
    pub w: usize,
    pub h: usize,
    pub pixels: Vec<[u8; 4]>,
}
pub(super) struct Vertex {
    pub xyz: [f32; 3],
    pub u: f32,
    pub v: f32,
}
pub(super) struct Mesh {
    pub vertices: Vec<Vertex>,
    pub triangles: Vec<[usize; 3]>,
    pub texture: usize,
    pub pivot: Option<[f32; 2]>,
}
pub(super) struct Scene {
    meshes: Vec<Mesh>,
    textures: Vec<Texture>,
    backdrop: Mutex<Option<Frame>>,
}

#[derive(Clone)]
struct Frame {
    size: [usize; 2],
    pixels: Vec<u8>,
    depth: Vec<f32>,
}

#[derive(Clone, Copy)]
struct Point {
    x: f32,
    y: f32,
    z: f32,
    u: f32,
    v: f32,
}

impl Texture {
    fn sample(&self, u: f32, v: f32) -> [u8; 4] {
        let x = (u * self.w as f32 - 0.5).clamp(0., (self.w - 1) as f32);
        let y = ((1. - v) * self.h as f32 - 0.5).clamp(0., (self.h - 1) as f32);
        let (s, t) = (x.fract(), y.fract());
        let (x, y) = (x as usize, y as usize);
        let (right, bottom) = ((x + 1).min(self.w - 1), (y + 1).min(self.h - 1));
        let pixel = |x: usize, y: usize| self.pixels[y * self.w + x];
        let [a, b, c, d] = [
            pixel(x, y),
            pixel(right, y),
            pixel(x, bottom),
            pixel(right, bottom),
        ];
        std::array::from_fn(|j| {
            let top = a[j] as f32 * (1. - s) + b[j] as f32 * s;
            let bottom = c[j] as f32 * (1. - s) + d[j] as f32 * s;
            (top * (1. - t) + bottom * t + 0.5) as u8
        })
    }
}

impl Scene {
    pub fn new(meshes: Vec<Mesh>, textures: Vec<Texture>) -> Option<Self> {
        let [_, a, b, _] = meshes.as_slice() else {
            return None;
        };
        if meshes[0].pivot.is_some() || meshes[3].pivot.is_some() || a.pivot != b.pivot {
            return None;
        }
        let [cx, cz] = a.pivot?;
        // The full orbit must stay in front of the camera so a bad bone cannot cause
        // perspective division by zero.
        if !cx.is_finite()
            || !cz.is_finite()
            || cx.abs() > 32.
            || cz.abs() > 32.
            || a.vertices
                .iter()
                .chain(&b.vertices)
                .any(|v| (v.xyz[0] - cx).hypot(v.xyz[2] - cz) + cz > 36.)
        {
            return None;
        }
        Some(Self {
            meshes,
            textures,
            backdrop: Mutex::new(None),
        })
    }
    pub fn draw(&self, seconds: f32, size: [usize; 2]) -> Option<Vec<u8>> {
        // The static backdrop is redrawn only when the size changes. Keep depth so the character
        // and base overlap correctly.
        let mut frame = {
            let mut cache = self.backdrop.lock().ok()?;
            if cache.as_ref().is_none_or(|f| f.size != size) {
                let n = size[0] * size[1];
                let mut base = Frame {
                    size,
                    pixels: vec![0; n * 4],
                    depth: vec![f32::NEG_INFINITY; n],
                };
                self.render(&mut base, None)?;
                *cache = Some(base);
            }
            cache.as_ref()?.clone()
        };
        // Viewed from +Y counterclockwise: +Z turns toward +X, so the front first faces the
        // right side of the frame.
        self.render(
            &mut frame,
            Some((seconds.rem_euclid(8.) * TAU / 8.).sin_cos()),
        )?;
        Some(frame.pixels)
    }

    fn render(&self, frame: &mut Frame, turn: Option<(f32, f32)>) -> Option<()> {
        let [width, height] = frame.size;
        let scale = width as f32 / 400.;
        let pixels = &mut frame.pixels;
        let depth = &mut frame.depth;
        let mut budget = width * height * 20;
        for mesh in self
            .meshes
            .iter()
            .filter(|mesh| mesh.pivot.is_some() == turn.is_some())
        {
            let texture = &self.textures[mesh.texture];
            let points: Vec<_> = mesh
                .vertices
                .iter()
                .map(|v| {
                    let [x, y, z] = v.xyz;
                    let (x, z) = match (turn, mesh.pivot) {
                        (Some((sin, cos)), Some([cx, cz])) => (
                            cx + cos * (x - cx) + sin * (z - cz),
                            cz - sin * (x - cx) + cos * (z - cz),
                        ),
                        _ => (x, z),
                    };
                    let inv = 1. / (38. - z);
                    Point {
                        x: (200. + x * 428. * inv) * scale,
                        y: (126. - y * 428. * inv) * scale,
                        z: inv,
                        u: v.u * inv,
                        v: v.v * inv,
                    }
                })
                .collect();
            for tri in &mesh.triangles {
                let [a, b, c] = tri.map(|i| points[i]);
                let area = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
                if area.abs() < 0.0001 {
                    continue;
                }
                let x0 = a.x.min(b.x).min(c.x) as usize;
                let x1 = (a.x.max(b.x).max(c.x).ceil() as usize).min(width);
                let y0 = a.y.min(b.y).min(c.y) as usize;
                let y1 = (a.y.max(b.y).max(c.y).ceil() as usize).min(height);
                // Cap overdraw caused by corrupt indices.
                let cost = x1.saturating_sub(x0) * y1.saturating_sub(y0);
                budget = budget.checked_sub(cost)?;
                for y in y0..y1 {
                    for x in x0..x1 {
                        let dx = x as f32 + 0.5 - a.x;
                        let dy = y as f32 + 0.5 - a.y;
                        let q = (dx * (c.y - a.y) - dy * (c.x - a.x)) / area;
                        let r = (dy * (b.x - a.x) - dx * (b.y - a.y)) / area;
                        let p = 1. - q - r;
                        if p < 0. || q < 0. || r < 0. {
                            continue;
                        }
                        let i = y * width + x;
                        let z = p * a.z + q * b.z + r * c.z;
                        if z <= depth[i] {
                            continue;
                        }
                        let u = (p * a.u + q * b.u + r * c.u) / z;
                        let v = (p * a.v + q * b.v + r * c.v) / z;
                        let color = texture.sample(u, v);
                        if color[3] == 0 {
                            continue;
                        }
                        depth[i] = z;
                        let dst = &mut pixels[4 * i..4 * i + 4];
                        if color[3] == 255 || dst[3] == 0 {
                            dst.copy_from_slice(&color);
                            continue;
                        }
                        let src = color[3] as u32 * 255;
                        let bg = dst[3] as u32 * (255 - color[3] as u32);
                        for j in 0..3 {
                            dst[j] =
                                ((color[j] as u32 * src + dst[j] as u32 * bg) / (src + bg)) as u8;
                        }
                        dst[3] = ((src + bg) / 255) as u8;
                    }
                }
            }
        }
        Some(())
    }
}
