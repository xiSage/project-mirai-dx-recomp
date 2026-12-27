//! The neutral frame the interface hands to the host: everything is in physical pixels, and
//! triangles are already in premultiplied sRGB, so the host only has to copy it across.

/// The first texture id the interface hands out.
///
/// egui allocates a texture per font atlas and may allocate more; the host's own texture ids
/// start here so they cannot collide with a renderer's own fixed ids.
pub const DEFAULT_TEXTURE_ID: u64 = 0x484F_5354;

/// Everything to draw for one frame, in physical pixels of the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayFrame {
    /// textures to create or patch, applied before the meshes are drawn
    pub textures: Vec<Texture>,
    /// triangles in painter order
    pub meshes: Vec<Mesh>,
    /// textures that were freed this frame
    pub free: Vec<u64>,
}

impl OverlayFrame {
    /// whether there is nothing to upload and nothing to draw
    pub fn is_empty(&self) -> bool {
        self.textures.is_empty() && self.meshes.is_empty() && self.free.is_empty()
    }
}

/// An RGBA8 texture, or a patch of one.
#[derive(Clone, Debug, PartialEq)]
pub struct Texture {
    /// the host-side texture id
    pub id: u64,
    /// where this patch goes in the texture; `None` means the whole texture is replaced
    pub offset: Option<[u32; 2]>,
    /// the patched size in texels, not the size of the whole texture
    pub size: [u32; 2],
    /// premultiplied sRGB RGBA, `size[0] * size[1] * 4` bytes, rows top to bottom
    pub rgba: Vec<u8>,
    /// whether it is sampled with a linear filter or the nearest texel
    pub linear: bool,
}

/// One draw call: triangles sharing a texture and a scissor rectangle.
#[derive(Clone, Debug, PartialEq)]
pub struct Mesh {
    /// the id of the texture these triangles sample
    pub texture: u64,
    /// `[left, top, right, bottom]`, physical pixels from the window's top left
    pub clip: [u32; 4],
    /// triangle vertices in physical pixels
    pub vertices: Vec<Vertex>,
    /// triangles, three indices each
    pub indices: Vec<u32>,
}

/// A vertex with its colour already premultiplied.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vertex {
    /// physical pixels from the window's top left
    pub position: [f32; 2],
    /// 0..1, top left to bottom right of the texture
    pub uv: [f32; 2],
    /// premultiplied sRGB
    pub color: [u8; 4],
}
