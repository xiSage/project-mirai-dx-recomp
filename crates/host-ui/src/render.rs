//! egui's output to the neutral frame: physical pixels, scissor rectangles clamped to the window,
//! textures assigned host-side ids and freed ones reported.

use std::collections::HashMap;

use egui::epaint::{ImageDelta, Primitive};
use egui::{ClippedPrimitive, ImageData, TextureId, TexturesDelta};

use crate::frame::{Mesh, Texture, Vertex, DEFAULT_TEXTURE_ID};

/// egui texture ids to the host's own ids.
pub(crate) struct TextureMap {
    ids: HashMap<TextureId, u64>,
    next: u64,
}

impl TextureMap {
    pub(crate) fn new() -> TextureMap {
        TextureMap {
            ids: HashMap::new(),
            next: DEFAULT_TEXTURE_ID,
        }
    }

    /// the host id for an egui texture, assigning a fresh one the first time it is seen
    fn host_id(&mut self, id: TextureId) -> u64 {
        if let Some(&host) = self.ids.get(&id) {
            return host;
        }
        let host = self.next;
        self.next += 1;
        self.ids.insert(id, host);
        host
    }

    /// turn this frame's texture delta into textures, and the freed ids into host ids
    pub(crate) fn apply(&mut self, mut delta: TexturesDelta) -> (Vec<Texture>, Vec<u64>) {
        let set = std::mem::take(&mut delta.set);
        let free = std::mem::take(&mut delta.free);
        let mut set: Vec<_> = set.into_iter().collect();
        // a HashMap's order is random; sort so the ids a frame hands out are stable
        set.sort_by_key(|(id, _)| sort_key(*id));
        let mut textures = Vec::new();
        for (egui_id, deltas) in set {
            let host_id = self.host_id(egui_id);
            for delta in deltas {
                if let Some(texture) = texture(host_id, delta) {
                    textures.push(texture);
                }
            }
        }
        let mut free: Vec<_> = free.into_iter().collect();
        free.sort_by_key(|id| sort_key(*id));
        let free = free
            .into_iter()
            .filter_map(|id| self.ids.remove(&id))
            .collect();
        (textures, free)
    }

    /// the host id an egui mesh's texture was assigned
    pub(crate) fn get(&self, id: TextureId) -> Option<u64> {
        self.ids.get(&id).copied()
    }
}

/// egui hands textures out in allocation order; sort managed ones before user ones.
fn sort_key(id: TextureId) -> (u8, u64) {
    match id {
        TextureId::Managed(id) => (0, id),
        TextureId::User(id) => (1, id),
    }
}

/// One egui texture delta as a neutral texture, or `None` if it is not RGBA8.
fn texture(host_id: u64, delta: ImageDelta) -> Option<Texture> {
    let ImageData::Color(image) = delta.image;
    let image = image.as_ref();
    let [width, height] = image.resolution();
    let linear = matches!(delta.options.minification, egui::TextureFilter::Linear)
        || matches!(delta.options.magnification, egui::TextureFilter::Linear);
    let mut rgba = Vec::with_capacity(width * height * 4);
    for pixel in image.pixels() {
        rgba.extend_from_slice(&pixel.to_array());
    }
    Some(Texture {
        id: host_id,
        offset: delta.pos.map(|[x, y]| [x as u32, y as u32]),
        size: [width as u32, height as u32],
        rgba,
        linear,
    })
}

/// egui's tessellated primitives as neutral meshes, scaled from logical points to physical pixels.
pub(crate) fn meshes(
    primitives: Vec<ClippedPrimitive>,
    ppp: f32,
    size_px: [u32; 2],
    textures: &TextureMap,
) -> Vec<Mesh> {
    let mut meshes = Vec::new();
    for primitive in primitives {
        let Primitive::Mesh(mesh) = primitive.primitive else {
            // a paint callback or a clear rect; the interface draws neither
            continue;
        };
        if mesh.vertices.is_empty() || mesh.indices.is_empty() {
            continue;
        }
        let Some(texture) = textures.get(mesh.texture_id) else {
            continue;
        };
        let Some(clip) = clip_rect(primitive.clip_rect, ppp, size_px) else {
            continue;
        };
        meshes.push(Mesh {
            texture,
            clip,
            vertices: mesh
                .vertices
                .iter()
                .map(|vertex| Vertex {
                    position: [vertex.pos.x * ppp, vertex.pos.y * ppp],
                    uv: [vertex.uv.x, vertex.uv.y],
                    color: vertex.color.to_array(),
                })
                .collect(),
            indices: mesh.indices,
        });
    }
    meshes
}

/// A scissor rectangle in physical pixels, clamped to the window, or `None` if it is empty.
pub(crate) fn clip_rect(rect: egui::Rect, ppp: f32, size_px: [u32; 2]) -> Option<[u32; 4]> {
    let width = size_px[0] as f32;
    let height = size_px[1] as f32;
    let left = (rect.min.x * ppp).floor().clamp(0.0, width);
    let top = (rect.min.y * ppp).floor().clamp(0.0, height);
    let right = (rect.max.x * ppp).ceil().clamp(0.0, width);
    let bottom = (rect.max.y * ppp).ceil().clamp(0.0, height);
    if right <= left || bottom <= top {
        return None;
    }
    Some([left as u32, top as u32, right as u32, bottom as u32])
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use egui::epaint::ImageDelta;
    use egui::{Color32, ColorImage, Mesh as EguiMesh, Pos2, TextureOptions};

    fn vertex(position: [f32; 2], uv: [f32; 2], color: [u8; 4]) -> egui::epaint::Vertex {
        egui::epaint::Vertex {
            pos: Pos2::new(position[0], position[1]),
            uv: Pos2::new(uv[0], uv[1]),
            color: Color32::from_rgba_premultiplied(color[0], color[1], color[2], color[3]),
        }
    }

    #[test]
    fn vertices_scale_to_physical_pixels_and_keep_uv_and_colour() {
        let mut textures = TextureMap::new();
        let (created, _) = textures.apply(deltas(vec![(
            TextureId::Managed(0),
            whole_delta(
                [2, 2],
                &[
                    10, 20, 30, 40, 50, 60, 70, 80, 90, 0, 10, 20, 30, 40, 50, 60,
                ],
            ),
        )]));
        assert_eq!(created.len(), 1);
        let egui_mesh = EguiMesh {
            texture_id: TextureId::Managed(0),
            vertices: vec![
                vertex([10.0, 20.0], [0.5, 0.25], [40, 30, 20, 40]),
                vertex([30.0, 20.0], [1.0, 0.0], [1, 2, 3, 4]),
                vertex([30.0, 40.0], [0.0, 1.0], [5, 6, 7, 8]),
            ],
            indices: vec![0, 1, 2],
        };
        let primitives = vec![ClippedPrimitive {
            clip_rect: egui::Rect::from_min_max(Pos2::new(5.0, 6.0), Pos2::new(150.0, 120.0)),
            primitive: Primitive::Mesh(egui_mesh),
        }];
        let meshes = meshes(primitives, 2.0, [200, 200], &textures);
        assert_eq!(meshes.len(), 1);
        let mesh = &meshes[0];
        assert_eq!(mesh.texture, DEFAULT_TEXTURE_ID);
        // 5,6 .. 150,120 points at 2x, clamped to the 200x200 window
        assert_eq!(mesh.clip, [10, 12, 200, 200]);
        assert_eq!(mesh.indices, [0, 1, 2]);
        assert_eq!(mesh.vertices[0].position, [20.0, 40.0]);
        assert_eq!(mesh.vertices[0].uv, [0.5, 0.25]);
        assert_eq!(mesh.vertices[0].color, [40, 30, 20, 40]);
    }

    #[test]
    fn an_empty_clip_rectangle_drops_the_mesh() {
        let textures = TextureMap::new();
        let egui_mesh = EguiMesh {
            vertices: vec![vertex([0.0, 0.0], [0.0, 0.0], [0, 0, 0, 0])],
            indices: vec![0],
            ..Default::default()
        };
        let primitives = vec![ClippedPrimitive {
            clip_rect: egui::Rect::from_min_max(Pos2::new(10.0, 10.0), Pos2::new(5.0, 5.0)),
            primitive: Primitive::Mesh(egui_mesh),
        }];
        assert!(meshes(primitives, 1.0, [100, 100], &textures).is_empty());
    }

    #[test]
    fn texture_patch_keeps_its_offset_and_size() {
        let mut textures = TextureMap::new();
        let (created, _) = textures.apply(deltas(vec![(
            TextureId::Managed(7),
            ImageDelta {
                image: ImageData::Color(Arc::new(ColorImage::from_rgba_premultiplied(
                    [2, 1],
                    &[1, 2, 3, 4, 5, 6, 7, 8],
                ))),
                options: TextureOptions::LINEAR,
                pos: Some([3, 4]),
            },
        )]));
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].id, DEFAULT_TEXTURE_ID);
        assert_eq!(created[0].offset, Some([3, 4]));
        assert_eq!(created[0].size, [2, 1]);
        assert_eq!(created[0].rgba, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(created[0].linear);
    }

    #[test]
    fn freed_textures_are_reported_and_ids_are_not_reused() {
        let mut textures = TextureMap::new();
        textures.apply(deltas(vec![
            (TextureId::Managed(0), whole_delta([1, 1], &[0, 0, 0, 0])),
            (TextureId::Managed(1), whole_delta([1, 1], &[0, 0, 0, 0])),
        ]));
        let (created, _) = textures.apply(TexturesDelta {
            set: Default::default(),
            free: [TextureId::Managed(0)].into_iter().collect(),
        });
        assert!(created.is_empty());
        let mut textures = TextureMap::new();
        textures.apply(deltas(vec![(
            TextureId::Managed(0),
            whole_delta([1, 1], &[0, 0, 0, 0]),
        )]));
        let (_, freed) = textures.apply(TexturesDelta {
            set: Default::default(),
            free: [TextureId::Managed(0)].into_iter().collect(),
        });
        assert_eq!(freed, [DEFAULT_TEXTURE_ID]);
        // a new texture gets the next id, never the freed one
        let (created, _) = textures.apply(deltas(vec![(
            TextureId::Managed(2),
            whole_delta([1, 1], &[0, 0, 0, 0]),
        )]));
        assert_eq!(created[0].id, DEFAULT_TEXTURE_ID + 1);
    }

    fn whole_delta(size: [usize; 2], rgba: &[u8]) -> ImageDelta {
        ImageDelta {
            image: ImageData::Color(Arc::new(ColorImage::from_rgba_premultiplied(size, rgba))),
            options: TextureOptions::LINEAR,
            pos: None,
        }
    }

    fn deltas(entries: Vec<(TextureId, ImageDelta)>) -> TexturesDelta {
        TexturesDelta {
            set: entries
                .into_iter()
                .map(|(id, delta)| (id, std::iter::once(delta).collect()))
                .collect(),
            free: Default::default(),
        }
    }
}
