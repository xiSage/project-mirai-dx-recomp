//! Reads the launcher preview from ExeFS. Supports only the static CGFX subset used by this
//! title; loading code or RomFS is not required.
use super::{read, u16_at, u32_at, u64_at, Error, ExeFs};
use std::path::Path;

mod render;
use render::{Mesh, Scene, Texture, Vertex};

pub struct Preview {
    /// SMDH large icon, 48×48 RGBA; empty when there is no icon.
    pub icon: Vec<u8>,
    scene: Option<Scene>,
}

impl Preview {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let mut exe = ExeFs::open(path)?;
        let mut load = |name, limit| {
            let (at, size) = exe.entry(name)?;
            if size > limit {
                return None;
            }
            read(&mut exe.file, at, size as usize).ok()
        };
        let icon = load("icon", 0x4000)
            .and_then(|data| icon(&data))
            .unwrap_or_default();
        let scene = load("banner", 0x200000).and_then(|data| banner(&data));
        Ok(Self { icon, scene })
    }

    /// Draws transparent RGBA directly at the target size, limited to the 5:3 top-screen ratio
    /// within rounding tolerance.
    pub fn frame(&self, seconds: f32, size: [usize; 2]) -> Option<Vec<u8>> {
        let [w, h] = size;
        if !seconds.is_finite()
            || !(1..=1600).contains(&w)
            || !(1..=960).contains(&h)
            || (w * 3).abs_diff(h * 5) > 4
        {
            return None;
        }
        self.scene.as_ref()?.draw(seconds, size)
    }
}

fn icon(data: &[u8]) -> Option<Vec<u8>> {
    if !data.starts_with(b"SMDH") {
        return None;
    }
    let image = data.get(0x24c0..0x36c0)?;
    let mut rgba = Vec::with_capacity(48 * 48 * 4);
    let spread = |v: usize| (v & 1) | ((v & 2) << 1) | ((v & 4) << 2);
    for y in 0..48 {
        for x in 0..48 {
            let tile = y / 8 * 6 + x / 8;
            let px = u16_at(image, 2 * (tile * 64 + spread(x) + 2 * spread(y)));
            let expand = |v: u16| ((v << 3) | (v >> 2)) as u8;
            let g = (px >> 5) & 63;
            rgba.extend([
                expand(px >> 11),
                ((g << 2) | (g >> 4)) as u8,
                expand(px & 31),
                255,
            ]);
        }
    }
    Some(rgba)
}

// https://docs.mikage.app/CBMD/: graphics blocks use forward LZ11, unlike .code.
fn lz11(input: &[u8]) -> Option<Vec<u8>> {
    let header = u32_at(input.get(..4)?, 0);
    let size = (header >> 8) as usize;
    if header as u8 != 0x11 || !(1..=0x80000).contains(&size) {
        return None;
    }
    let mut stream = input[4..].iter().map(|&v| v as usize);
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let flags = stream.next()?;
        for bit in (0..8).rev() {
            if out.len() == size {
                break;
            }
            let mut a = stream.next()?;
            if flags & (1 << bit) == 0 {
                out.push(a as u8);
                continue;
            }
            let bias = match a >> 4 {
                0 => {
                    a = a * 256 + stream.next()?;
                    17
                }
                1 => {
                    a = (a & 15) * 65536 + stream.next()? * 256 + stream.next()?;
                    273
                }
                _ => 1,
            };
            let count = (a >> 4) + bias;
            let distance = (a & 15) * 256 + stream.next()? + 1;
            if distance > out.len() || count > size - out.len() {
                return None;
            }
            for _ in 0..count {
                out.push(out[out.len() - distance]);
            }
        }
    }
    Some(out)
}

fn banner(data: &[u8]) -> Option<Scene> {
    if !data.starts_with(b"CBMD") {
        return None;
    }
    let block = |field| {
        let at = u32_at(data.get(..0x88)?, field) as usize;
        let bytes = lz11(data.get(at..)?)?;
        bytes.starts_with(b"CGFX").then_some(Gfx(bytes))
    };
    let common = block(8)?;
    let mut textures = common.textures()?;
    // Title-specific textures override the common placeholders when present.
    if let Some(local) = block(0x2c).and_then(|g| g.textures()) {
        for (name, image) in local {
            if let Some((_, slot)) = textures.iter_mut().find(|(n, _)| *n == name) {
                *slot = image;
            }
        }
    }
    let model = common.dict(0x20, 0)?;
    common.tag(model + 4, b"CMDL")?;
    if common.word(model + 0xb4)? != 4 {
        return None;
    }
    let mut meshes = Vec::new();
    for i in 0..4 {
        let mesh = common.item(model + 0xb8, i)?;
        let shape = common.item(model + 0xc8, common.word(mesh + 24)?)?;
        let material = common.dict(model + 0xc0, common.word(mesh + 28)?)?;
        let mapper = common.ptr(material + 0x274)?;
        let reference = common.ptr(mapper + 8)?;
        let name = common.name(reference + 24)?;
        let texture = textures.iter().position(|(n, _)| n == name)?;
        meshes.push(common.mesh(shape, common.ptr(model + 0xe0)?, texture)?);
    }
    Scene::new(meshes, textures.into_iter().map(|(_, t)| t).collect())
}

struct Gfx(Vec<u8>);
impl Gfx {
    fn tag(&self, at: usize, tag: &[u8]) -> Option<()> {
        self.0.get(at..)?.starts_with(tag).then_some(())
    }
    fn word(&self, at: usize) -> Option<usize> {
        Some(u32_at(self.0.get(at..at + 4)?, 0) as usize)
    }
    fn float(&self, at: usize) -> Option<f32> {
        let v = f32::from_bits(self.word(at)? as u32);
        (v.abs() < 1e4).then_some(v)
    }
    // CGFX offsets are relative to the field that stores them.
    fn ptr(&self, at: usize) -> Option<usize> {
        let delta = self.word(at)? as i32;
        let target = at.checked_add_signed(delta as isize)?;
        (delta != 0 && target < self.0.len()).then_some(target)
    }
    fn item(&self, at: usize, i: usize) -> Option<usize> {
        if i >= 64 {
            return None;
        }
        self.ptr(self.ptr(at)? + 4 * i)
    }
    fn dict(&self, at: usize, i: usize) -> Option<usize> {
        let dict = self.ptr(at)?;
        self.tag(dict, b"DICT")?;
        if i >= 64 || i >= self.word(dict + 8)? {
            return None;
        }
        self.ptr(dict + 40 + 16 * i)
    }
    fn name(&self, at: usize) -> Option<&[u8]> {
        let bytes = self.0.get(self.ptr(at)?..)?;
        bytes.get(..bytes.iter().position(|&v| v == 0)?)
    }
    fn textures(&self) -> Option<Vec<(Vec<u8>, Texture)>> {
        let mut textures = Vec::new();
        let count = self.word(0x24)?;
        if count > 4 {
            return None;
        }
        for i in 0..count {
            let tex = self.dict(0x28, i)?;
            self.tag(tex + 4, b"TXOB")?;
            let w = self.word(tex + 28)?;
            let h = self.word(tex + 24)?;
            if !matches!(w, 128 | 256 | 512) || !matches!(h, 128 | 256) {
                return None;
            }
            let block = match self.word(tex + 52)? {
                12 => 8,
                13 => 16,
                _ => return None,
            };
            let image = self.ptr(tex + 56)?;
            let at = self.ptr(image + 12)?;
            let bytes = self.0.get(at..at + w * h / 16 * block)?;
            let mut pixels = vec![[0; 4]; w * h];
            for (i, chunk) in bytes.chunks_exact(block).enumerate() {
                let x = i / 4 % (w / 8) * 8 + (i % 2) * 4;
                let y = i / 4 / (w / 8) * 8 + (i / 2 % 2) * 4;
                let rgb = u64_at(chunk, block - 8);
                let alpha = if block == 16 {
                    u64_at(chunk, 0)
                } else {
                    u64::MAX
                };
                for j in 0..16 {
                    pixels[(y + j % 4) * w + x + j / 4] = etc(rgb, alpha, j);
                }
            }
            textures.push((self.name(tex + 12)?.to_vec(), Texture { w, h, pixels }));
        }
        Some(textures)
    }
    fn mesh(&self, shape: usize, skeleton: usize, texture: usize) -> Option<Mesh> {
        self.tag(shape + 4, b"SOBJ")?;
        let sub = self.item(shape + 48, 0)?;
        let bone_id = self.word(self.ptr(sub + 4)?)?;
        let mut bone = self.dict(skeleton + 28, bone_id)?;
        // Rigid binding: apply the local 3×4 matrices in child-to-parent order.
        let mut transforms = Vec::new();
        let mut pivot = None;
        loop {
            if transforms.len() >= 8 {
                return None;
            }
            let mut m = [0.; 12];
            for (j, v) in m.iter_mut().enumerate() {
                *v = self.float(bone + 68 + 4 * j)?;
            }
            // group1 is the shared parent bone; its world origin is the rotation pivot.
            if self.name(bone)? == b"group1" {
                pivot = Some([0.; 3]);
            }
            if let Some(p) = &mut pivot {
                *p = transform(&m, *p);
            }
            transforms.push(m);
            if self.word(bone + 16)? == 0 {
                break;
            }
            bone = self.ptr(bone + 16)?;
        }
        let vb = self.item(shape + 60, 0)?;
        let pos = self.item(vb + 44, 0)?;
        let uv = self.item(vb + 44, 1)?;
        if self.word(vb + 36)? != 10
            || self.word(pos + 36)? != 0x1402
            || self.word(uv + 36)? != 0x1402
        {
            return None;
        }
        let scale = self.float(pos + 44)?;
        let uv_scale = self.float(uv + 44)?;
        let start = self.ptr(vb + 24)?;
        let bytes = self.0.get(start..start.checked_add(self.word(vb + 20)?)?)?;
        let origin = [
            self.float(shape + 32)?,
            self.float(shape + 36)?,
            self.float(shape + 40)?,
        ];
        let mut vertices = Vec::new();
        for data in bytes.as_chunks::<10>().0 {
            let short = |i| u16_at(data, i) as i16 as f32;
            let mut xyz = std::array::from_fn(|i| origin[i] + short(i * 2) * scale);
            for m in &transforms {
                xyz = transform(m, xyz);
            }
            if xyz.iter().any(|v| !v.is_finite() || v.abs() > 32.) {
                return None;
            }
            vertices.push(Vertex {
                xyz,
                u: short(6) * uv_scale,
                v: short(8) * uv_scale,
            });
        }
        let face = self.item(sub + 16, 0)?;
        let indices = self.item(face + 4, 0)?;
        let start = self.ptr(indices + 12)?;
        let bytes = self
            .0
            .get(start..start.checked_add(self.word(indices + 8)?)?)?;
        let step = match self.word(indices)? {
            0x1401 => 1,
            0x1403 => 2,
            _ => return None,
        };
        if bytes.is_empty() || bytes.len() > 65536 || !bytes.len().is_multiple_of(3 * step) {
            return None;
        }
        let mut triangles = Vec::new();
        for data in bytes.chunks_exact(step * 3) {
            let tri = std::array::from_fn(|j| {
                if step == 1 {
                    data[j] as usize
                } else {
                    u16_at(data, j * 2) as usize
                }
            });
            if tri.iter().any(|&i| i >= vertices.len()) {
                return None;
            }
            triangles.push(tri);
        }
        Some(Mesh {
            vertices,
            triangles,
            texture,
            pivot: pivot.map(|[x, _, z]| [x, z]),
        })
    }
}

fn transform(m: &[f32; 12], [x, y, z]: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| m[4 * i] * x + m[4 * i + 1] * y + m[4 * i + 2] * z + m[4 * i + 3])
}

// ETC1's two colour-select bit planes and optional A4 plane are laid out column-major.
fn etc(rgb: u64, alpha: u64, j: usize) -> [u8; 4] {
    const DELTA: [[i32; 2]; 8] = [
        [2, 8],
        [5, 17],
        [9, 29],
        [13, 42],
        [18, 60],
        [24, 80],
        [33, 106],
        [47, 183],
    ];
    let second = if rgb >> 32 & 1 == 0 {
        j >= 8
    } else {
        j % 4 >= 2
    };
    let table = (rgb >> if second { 34 } else { 37 }) as usize & 7;
    let delta =
        DELTA[table][(rgb >> j) as usize & 1] * if rgb >> (j + 16) & 1 != 0 { -1 } else { 1 };
    let channel = |shift: usize| {
        let b = (rgb >> shift) as u8;
        let base = if rgb >> 33 & 1 == 0 {
            i32::from(if second { b & 15 } else { b >> 4 }) * 17
        } else {
            let diff = if second {
                ((b << 5) as i8 >> 5) as i32
            } else {
                0
            };
            let v = (i32::from(b >> 3) + diff).clamp(0, 31);
            (v << 3) | (v >> 2)
        };
        (base + delta).clamp(0, 255) as u8
    };
    [
        channel(56),
        channel(48),
        channel(40),
        ((alpha >> (4 * j)) as u8 & 15) * 17,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_uses_morton_order_and_rgb565() {
        let mut data = vec![0; 0x36c0];
        data[..4].copy_from_slice(b"SMDH");
        data[0x24c4..0x24c6].copy_from_slice(&0xf800u16.to_le_bytes());
        data[0x2540..0x2542].copy_from_slice(&0x07ffu16.to_le_bytes());
        let pixels = icon(&data).unwrap();
        assert_eq!(pixels.len(), 48 * 48 * 4);
        assert_eq!(pixels[192..196], [255, 0, 0, 255]);
        assert_eq!(pixels[32..36], [0, 255, 255, 255]);
        assert!(icon(&data[..0x36bf]).is_none());
    }

    #[test]
    fn lz11_checks_runs_and_supports_overlap() {
        assert_eq!(lz11(&[0x11, 5, 0, 0, 0x40, 42, 0x30, 0]).unwrap(), [42; 5]);
        assert!(lz11(&[0x11, 4, 0, 0, 0x40, 42, 0x30, 0]).is_none());
        assert!(lz11(&[0x11, 5, 0, 0, 0x40, 42, 0x30, 1]).is_none());
        assert!(lz11(&[0x11, 5, 0, 0, 0x40, 42, 0x30]).is_none());
    }

    #[test]
    fn unsupported_art_does_not_prevent_loading() {
        let path = crate::tests::rom("preview", &[1, 2, 3, 4], &[]);
        let preview = Preview::open(&path).unwrap();
        assert!(preview.icon.is_empty());
        assert!(preview.frame(0., [400, 240]).is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "set MIRAI_TEST_ROM to a decrypted Japanese Project Mirai DX dump"]
    fn local_banner() {
        let path = std::env::var_os("MIRAI_TEST_ROM").unwrap();
        let p = Preview::open(Path::new(&path)).unwrap();
        assert_eq!(p.icon.len(), 48 * 48 * 4);
        let front = p.frame(0., [400, 240]).unwrap();
        assert_eq!(front.len(), 400 * 240 * 4);
        assert!(
            front
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0)
                .count()
                > 10000
        );
        assert_ne!(front, p.frame(2., [400, 240]).unwrap());
        assert_eq!(front, p.frame(8., [400, 240]).unwrap());
        assert!(p.frame(f32::NAN, [400, 240]).is_none());
        assert!(p.frame(0., [usize::MAX, 960]).is_none());
        assert!(p.frame(0., [0, 0]).is_none());
        let hd = p.frame(0., [1600, 960]).unwrap();
        assert_eq!(hd.len(), 1600 * 960 * 4);
        for i in 1..8 {
            let image = p.frame(i as f32, [1600, 960]).unwrap();
            // The lower band is static backdrop artwork, so a full turn should not change those pixels.
            let split = 1600 * 4 * 640;
            assert!(hd[split..] == image[split..]);
            assert!(hd[..split] != image[..split]);
        }
        assert_eq!(front, p.frame(0., [400, 240]).unwrap());
    }
}
