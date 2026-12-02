//! GPU renderer: every background, glyph, cursor and UI element is an
//! instanced quad drawn in a single wgpu draw call, sampling a glyph atlas.

use std::collections::HashMap;

use anyhow::Result;
use bytemuck::{Pod, Zeroable};

use crate::config::{Config, CursorShape};
use crate::findbar;
use crate::font::{self, FontOptions, Fonts, Raster};
use crate::layout::Rect;
use crate::term::{self, Cell, Color, Pos, Terminal};
use crate::theme::{self, Rgb, Theme};

const ATLAS_SIZE: u32 = 2048;
/// Point size of interface text (tab titles).
const UI_PT: f32 = 12.5;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Inst {
    pos: [f32; 2],
    size: [f32; 2],
    uv: [f32; 4],
    color: [f32; 4],
    /// x = 1 for colour glyphs (emoji), which are not tinted.
    kind: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    screen: [f32; 2],
    srgb: f32,
    _pad: f32,
}

#[derive(Clone, Copy)]
struct Glyph {
    uv: [f32; 4],
    size: [f32; 2],
    /// Offset of the bitmap's left edge from the cell origin.
    left: f32,
    /// Distance from the baseline up to the bitmap's top edge.
    top: f32,
    color: bool,
}

impl Inst {
    /// Move the quad up the screen by `pixels`.
    pub fn move_up(&mut self, pixels: f32) {
        self.pos[1] -= pixels;
    }
}

pub struct PaneView<'a> {
    pub term: &'a Terminal,
    pub rect: Rect,
    pub focused: bool,
    pub blink_on: bool,
    pub selection: Option<(Pos, Pos)>,
    /// Search matches to highlight (sorted), and the current one.
    pub matches: &'a [(Pos, Pos)],
    pub current_match: Option<(Pos, Pos)>,
    /// A link the pointer is over, underlined: its cells and its target.
    pub link: Option<&'a term::Link>,
    pub dim: bool,
    /// The pane's badge, already filled in.
    pub badge: Option<&'a str>,
    /// Copy mode, while it is on: where its cursor is, and what to say in
    /// the pane's corner.
    pub copy: Option<(Pos, &'a str)>,
    /// What is typed goes to this pane along with others (broadcast input).
    pub broadcast: bool,
    /// Show when each line was written, down the pane's right edge.
    pub timestamps: bool,
    /// Instant replay, while it is on: how far through the recording the
    /// frame showing is (0 to 1), and what to say about it.
    pub replay: Option<(f32, &'a str)>,
    /// The pane is maximized, hiding this many others of its tab.
    pub maximized: Option<usize>,
    /// Annotated text (first and last cell of each), and the note the
    /// pointer is over.
    pub notes: &'a [(Pos, Pos)],
    pub note: Option<&'a str>,
    /// A coprocess runs on this pane.
    pub coprocess: bool,
}

const SHADER: &str = r#"
struct Uniforms { screen: vec2<f32>, srgb: f32, pad: f32 };
@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var atlas_sampler: sampler;

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) kind: vec2<f32>,
};

@vertex
fn vs(
    @builtin(vertex_index) vi: u32,
    @location(0) pos: vec2<f32>,
    @location(1) size: vec2<f32>,
    @location(2) uv: vec4<f32>,
    @location(3) color: vec4<f32>,
    @location(4) kind: vec2<f32>,
) -> VertexOut {
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let p = pos + corner * size;
    var out: VertexOut;
    out.pos = vec4<f32>(p.x / u.screen.x * 2.0 - 1.0, 1.0 - p.y / u.screen.y * 2.0, 0.0, 1.0);
    out.uv = mix(uv.xy, uv.zw, corner);
    out.color = color;
    out.kind = kind;
    return out;
}

@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> {
    let texel = textureSample(atlas, atlas_sampler, in.uv);
    // Monochrome glyphs are tinted with the instance colour; colour glyphs
    // (emoji) keep the atlas colour.
    var rgb = mix(in.color.rgb, texel.rgb, in.kind.x);
    if (u.srgb > 0.5) {
        rgb = pow(rgb, vec3<f32>(2.2));
    }
    // Premultiplied alpha, so the window can be translucent.
    let a = in.color.a * texel.a;
    return vec4<f32>(rgb * a, a);
}
"#;

/// Everything that decides which glyphs a profile needs and how big its
/// cells are.
#[derive(Clone, PartialEq, Debug)]
struct FaceKey {
    font: Option<String>,
    options: FontOptions,
    pt: f32,
    h_spacing: f32,
    v_spacing: f32,
    builtin_powerline: bool,
}

impl FaceKey {
    fn new(config: &Config, zoom: f32) -> FaceKey {
        FaceKey {
            font: config.font.clone(),
            options: font_options(config),
            pt: (config.font_size + zoom).clamp(6.0, 72.0),
            h_spacing: config.h_spacing,
            v_spacing: config.v_spacing,
            builtin_powerline: config.builtin_powerline,
        }
    }
}

/// A loaded font set with its cell metrics and the glyphs rasterized so far.
struct Face {
    key: FaceKey,
    fonts: Fonts,
    glyph_dx: f32,
    cache: HashMap<(u32, u8), Option<Glyph>>,
    ui_advances: HashMap<char, f32>,
    shapes: Shapes,
    clusters: Clusters,
    cell_w: f32,
    cell_h: f32,
    baseline: f32,
}

impl Face {
    fn new(key: &FaceKey, scale: f32) -> Result<Face> {
        let fonts = Fonts::new(key.font.as_deref(), key.pt * scale, UI_PT * scale, key.options)?;
        let m = fonts.metrics();
        let cell_w = (m.cell_w * key.h_spacing).round().max(1.0);
        let cell_h = (m.cell_h * key.v_spacing).round().max(1.0);
        Ok(Face {
            key: key.clone(),
            fonts,
            // Extra (or missing) space is split evenly around the glyphs.
            glyph_dx: ((cell_w - m.cell_w) / 2.0).round(),
            cache: HashMap::new(),
            ui_advances: HashMap::new(),
            shapes: Shapes::default(),
            clusters: Clusters::default(),
            cell_w,
            cell_h,
            baseline: m.baseline + ((cell_h - m.cell_h) / 2.0).round(),
        })
    }
}

/// Shaped runs of text per style (regular, bold, italic, bold italic):
/// the glyph starting at each character, or `None` when the run needs no
/// shaping.
type Shapes = [HashMap<String, Option<Vec<Option<u16>>>>; 4];

/// Rasterized grapheme clusters (characters with combining marks, emoji
/// sequences) per style.
type Clusters = [HashMap<String, Option<Glyph>>; 4];

/// Glyph-cache key for a glyph id, as opposed to a character.
const GLYPH_ID: u32 = 1 << 31;

/// Characters that programming ligatures are made of. Runs of two or more
/// of them are shaped; everything else is drawn one character at a time.
fn joins(c: char) -> bool {
    c.is_ascii_punctuation()
}

/// How a cell is drawn once its row has been checked for ligatures.
#[derive(Clone, Copy, PartialEq)]
enum Shaped {
    /// Its own character, as usual.
    Plain,
    /// A glyph from a shaped run (often spanning its neighbours).
    Glyph(u16),
    /// Nothing: a neighbouring ligature covers it.
    Covered,
}

/// How many unused font sets to keep loaded.
const PARKED_FACES: usize = 8;

pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    /// For giving inline images their own textures.
    bind_layout: wgpu::BindGroupLayout,
    image_sampler: wgpu::Sampler,
    /// Textures of the inline images drawn lately, by image id, with the
    /// frame each was last used in.
    textures: HashMap<u64, (wgpu::BindGroup, std::time::Instant)>,
    /// When the picture on screen next changes: the earliest moment a
    /// visible animation is due its next frame. Set while drawing.
    pub next_frame: Option<std::time::Instant>,
    /// Added to the clock animations play by (for rendering a chosen
    /// moment of one).
    pub clock_offset: std::time::Duration,
    /// Ranges of this frame's quads that sample an image's texture instead
    /// of the glyph atlas: (first, end, image id), in order.
    image_runs: Vec<(usize, usize, u64)>,
    /// Badge labels: their ink's size at 100 px, and their pictures at the
    /// sizes in use.
    badge_sizes: HashMap<String, Option<(f32, f32)>>,
    badges: HashMap<(String, u32), Option<std::sync::Arc<crate::images::Image>>>,
    frame: u64,
    uniforms: wgpu::Buffer,
    instances: wgpu::Buffer,
    instance_cap: usize,
    atlas_tex: wgpu::Texture,
    srgb: bool,

    /// The settings being drawn with: those of the profile last passed to
    /// [`Gpu::use_config`]. Panes in one window may use different ones.
    pub config: Config,
    /// The font set in use, and others kept ready for other profiles. All of
    /// them rasterize into the one atlas.
    face: FaceKey,
    fonts: Fonts,
    /// Horizontal glyph shift that centres text when cells are widened.
    glyph_dx: f32,
    cache: HashMap<(u32, u8), Option<Glyph>>,
    ui_advances: HashMap<char, f32>,
    shapes: Shapes,
    clusters: Clusters,
    parked: Vec<Face>,
    /// Fonts that failed to load; the default font stands in for them.
    broken: Vec<FaceKey>,
    pen: (u32, u32),
    shelf_h: u32,

    pub scale: f32,
    /// Points added to every profile's font size (Cmd+plus and Cmd+minus).
    pub zoom: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    baseline: f32,
    /// Padding between a pane's edge and its grid, in pixels.
    pub pad: f32,
}

impl Gpu {
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        format: wgpu::TextureFormat,
        config: &Config,
        scale: f32,
    ) -> Result<Gpu> {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("quad"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });

        let atlas_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph atlas"),
            size: wgpu::Extent3d { width: ATLAS_SIZE, height: ATLAS_SIZE, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let atlas_view = atlas_tex.create_view(&Default::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        // Pictures are scaled, so they are sampled smoothly.
        let image_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("image sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bind layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bind group"),
            layout: &bind_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pipeline layout"),
            bind_group_layouts: &[&bind_layout],
            push_constant_ranges: &[],
        });
        let attrs = wgpu::vertex_attr_array![
            0 => Float32x2, 1 => Float32x2, 2 => Float32x4, 3 => Float32x4, 4 => Float32x2
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("quads"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Inst>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attrs,
                }],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });

        let instance_cap = 16 * 1024;
        let instances = create_instance_buffer(&device, instance_cap);

        let face = Face::new(&FaceKey::new(config, 0.0), scale)?;
        let mut gpu = Gpu {
            device,
            queue,
            pipeline,
            bind_group,
            bind_layout,
            image_sampler,
            textures: HashMap::new(),
            next_frame: None,
            clock_offset: std::time::Duration::ZERO,
            image_runs: Vec::new(),
            badge_sizes: HashMap::new(),
            badges: HashMap::new(),
            frame: 0,
            uniforms,
            instances,
            instance_cap,
            atlas_tex,
            srgb: format.is_srgb(),
            config: config.clone(),
            face: face.key,
            fonts: face.fonts,
            glyph_dx: face.glyph_dx,
            cache: HashMap::new(),
            ui_advances: HashMap::new(),
            shapes: Shapes::default(),
            clusters: Clusters::default(),
            parked: Vec::new(),
            broken: Vec::new(),
            pen: (0, 0),
            shelf_h: 0,
            scale,
            zoom: 0.0,
            cell_w: face.cell_w,
            cell_h: face.cell_h,
            baseline: face.baseline,
            pad: (config.padding * scale).round(),
        };
        gpu.reset_atlas();
        Ok(gpu)
    }

    /// Draw (and measure) with these settings from now on. Switching between
    /// profiles is cheap: each one's fonts and glyphs stay loaded.
    pub fn use_config(&mut self, config: &Config) {
        let key = FaceKey::new(config, self.zoom);
        if key != self.face {
            let parked = self.parked.iter().position(|f| f.key == key);
            let face = match parked {
                Some(i) => Some(self.parked.remove(i)),
                None => self.load_face(&key),
            };
            if let Some(face) = face {
                let old = self.swap_face(face);
                self.parked.push(old);
                if self.parked.len() > PARKED_FACES {
                    self.parked.remove(0);
                }
            }
        }
        if self.config != *config {
            self.config = config.clone();
        }
        self.pad = (config.padding * self.scale).round();
    }

    /// Load the fonts for `key`, falling back to the default font (once,
    /// with a message) if they cannot be loaded.
    fn load_face(&mut self, key: &FaceKey) -> Option<Face> {
        if !self.broken.contains(key) {
            match Face::new(key, self.scale) {
                Ok(face) => return Some(face),
                Err(e) => {
                    eprintln!("zero: {e:#}");
                    self.broken.push(key.clone());
                }
            }
        }
        let mut face = Face::new(&FaceKey { font: None, ..key.clone() }, self.scale).ok()?;
        face.key = key.clone();
        Some(face)
    }

    fn swap_face(&mut self, face: Face) -> Face {
        Face {
            key: std::mem::replace(&mut self.face, face.key),
            fonts: std::mem::replace(&mut self.fonts, face.fonts),
            glyph_dx: std::mem::replace(&mut self.glyph_dx, face.glyph_dx),
            cache: std::mem::replace(&mut self.cache, face.cache),
            ui_advances: std::mem::replace(&mut self.ui_advances, face.ui_advances),
            shapes: std::mem::replace(&mut self.shapes, face.shapes),
            clusters: std::mem::replace(&mut self.clusters, face.clusters),
            cell_w: std::mem::replace(&mut self.cell_w, face.cell_w),
            cell_h: std::mem::replace(&mut self.cell_h, face.cell_h),
            baseline: std::mem::replace(&mut self.baseline, face.baseline),
        }
    }

    /// Change the zoom and/or display scale: every font set is reloaded at
    /// its new size.
    pub fn resize_fonts(&mut self, zoom: f32, scale: f32) {
        self.zoom = zoom;
        self.scale = scale;
        self.parked.clear();
        let key = FaceKey::new(&self.config, zoom);
        if let Some(face) = self.load_face(&key) {
            self.swap_face(face);
        }
        self.pad = (self.config.padding * scale).round();
        self.reset_atlas();
    }

    /// The font size in use, in points.
    pub fn font_pt(&self) -> f32 {
        self.face.pt
    }

    fn reset_atlas(&mut self) {
        self.cache.clear();
        self.clusters.iter_mut().for_each(HashMap::clear);
        for face in &mut self.parked {
            face.cache.clear();
            face.clusters.iter_mut().for_each(HashMap::clear);
        }
        // A solid white block at the origin backs every untextured quad.
        self.upload(0, 0, 4, 4, &[255u8; 64]);
        self.pen = (5, 0);
        self.shelf_h = 4;
    }

    fn upload(&self, x: u32, y: u32, w: u32, h: u32, data: &[u8]) {
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.atlas_tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: None },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    fn glyph(&mut self, c: char, style: u8) -> Option<Glyph> {
        if let Some(g) = self.cache.get(&(c as u32, style)) {
            return *g;
        }
        let g = self.rasterize(c, style);
        self.cache.insert((c as u32, style), g);
        g
    }

    /// The image of a whole grapheme cluster.
    fn cluster_glyph(&mut self, text: &str, style: u8) -> Option<Glyph> {
        let slot = style as usize & 3;
        if let Some(g) = self.clusters[slot].get(text) {
            return *g;
        }
        let g = self.fonts.rasterize_cluster(text, style).and_then(|raster| self.pack(raster, self.glyph_dx));
        self.clusters[slot].insert(text.to_string(), g);
        g
    }

    /// Draw a cell's character, or its whole cluster if it holds one.
    fn cell_quad(&mut self, out: &mut Vec<Inst>, t: &Terminal, cell: &Cell, x: f32, y: f32, color: [f32; 4]) {
        let Some(text) = t.cluster(cell) else {
            return self.glyph_quad(out, cell.c, style_of(cell), x, y, color);
        };
        if let Some(g) = self.cluster_glyph(text, style_of(cell)) {
            out.push(Inst {
                pos: [x + g.left, y + self.baseline - g.top],
                size: g.size,
                uv: g.uv,
                color,
                kind: [g.color as u8 as f32, 0.0],
            });
        }
    }

    /// A glyph by id, from a shaped run.
    fn shaped_glyph(&mut self, id: u16, style: u8) -> Option<Glyph> {
        let key = (GLYPH_ID | id as u32, style);
        if let Some(g) = self.cache.get(&key) {
            return *g;
        }
        let g = self.fonts.rasterize_glyph(id, style).and_then(|raster| self.pack(raster, self.glyph_dx));
        self.cache.insert(key, g);
        g
    }

    /// Decide how each cell of a row is drawn: runs of joining characters in
    /// one style are shaped, and where the font answers with ligatures the
    /// cells take those glyphs. `skip` is a column to leave alone (the
    /// cursor's, so the character under it stays readable).
    fn shape_row(&mut self, cells: &[Cell], skip: Option<usize>, out: &mut Vec<Shaped>) {
        out.clear();
        out.resize(cells.len(), Shaped::Plain);
        if !self.config.ligatures {
            return;
        }
        let joining = |x: usize| {
            let cell = &cells[x];
            joins(cell.c) && cell.cluster == 0 && cell.flags & (term::WIDE | term::WIDE_CONT) == 0 && Some(x) != skip
        };
        let mut text = String::new();
        let mut x = 0;
        while x < cells.len() {
            if !joining(x) {
                x += 1;
                continue;
            }
            let style = style_of(&cells[x]);
            let start = x;
            while x < cells.len() && joining(x) && style_of(&cells[x]) == style {
                x += 1;
            }
            // Very long runs are rules and borders, not operators.
            if !(2..=48).contains(&(x - start)) {
                continue;
            }
            text.clear();
            text.extend(cells[start..x].iter().map(|c| c.c));
            let shapes = &mut self.shapes[style as usize & 3];
            if !shapes.contains_key(text.as_str()) {
                let shaped = self.fonts.shape(&text, style);
                shapes.insert(text.clone(), shaped);
            }
            if let Some(Some(glyphs)) = shapes.get(text.as_str()) {
                for (slot, glyph) in out[start..x].iter_mut().zip(glyphs) {
                    *slot = glyph.map_or(Shaped::Covered, Shaped::Glyph);
                }
            }
        }
    }

    fn rasterize(&mut self, c: char, style: u8) -> Option<Glyph> {
        let line = self.scale.round().max(1.0);
        let builtin = if self.config.builtin_powerline && style & font::UI == 0 {
            powerline(c, self.cell_w, self.cell_h, self.baseline, line)
        } else {
            None
        };
        let builtin_glyph = builtin.is_some();
        let raster = match builtin {
            Some(r) => r,
            None => self.fonts.rasterize(c, style)?,
        };
        let dx = if builtin_glyph || style & font::UI != 0 { 0.0 } else { self.glyph_dx };
        self.pack(raster, dx)
    }

    /// Put a rasterized glyph into the atlas. `dx` shifts it horizontally.
    fn pack(&mut self, raster: Raster, dx: f32) -> Option<Glyph> {
        let (w, h) = (raster.w, raster.h);
        if w == 0 || h == 0 || w + 1 > ATLAS_SIZE || h + 1 > ATLAS_SIZE {
            return None;
        }
        if self.pen.0 + w + 1 > ATLAS_SIZE {
            self.pen = (0, self.pen.1 + self.shelf_h + 1);
            self.shelf_h = 0;
        }
        if self.pen.1 + h + 1 > ATLAS_SIZE {
            // Atlas full: start over. Quads already queued this frame may
            // show stale glyphs for one frame.
            self.reset_atlas();
        }
        let (x, y) = self.pen;
        self.upload(x, y, w, h, &raster.rgba);
        self.pen.0 += w + 1;
        self.shelf_h = self.shelf_h.max(h);

        let s = ATLAS_SIZE as f32;
        Some(Glyph {
            uv: [x as f32 / s, y as f32 / s, (x + w) as f32 / s, (y + h) as f32 / s],
            size: [w as f32, h as f32],
            left: raster.left + dx,
            top: raster.top,
            color: raster.color,
        })
    }

    // ---- quad builders ----------------------------------------------------

    pub fn rect(&self, out: &mut Vec<Inst>, r: Rect, color: [f32; 4]) {
        let white = 2.0 / ATLAS_SIZE as f32;
        out.push(Inst { pos: [r.x, r.y], size: [r.w, r.h], uv: [white; 4], color, kind: [0.0; 2] });
    }

    fn glyph_quad(&mut self, out: &mut Vec<Inst>, c: char, style: u8, x: f32, y: f32, color: [f32; 4]) {
        if let Some(g) = self.glyph(c, style) {
            out.push(Inst {
                pos: [x + g.left, y + self.baseline - g.top],
                size: g.size,
                uv: g.uv,
                color,
                kind: [g.color as u8 as f32, 0.0],
            });
        }
    }

    fn ui_advance(&mut self, c: char) -> f32 {
        if let Some(a) = self.ui_advances.get(&c) {
            return *a;
        }
        let a = self.fonts.ui_advance(c);
        self.ui_advances.insert(c, a);
        a
    }

    /// Width of `text` in the interface font.
    pub fn ui_text_width(&mut self, text: &str) -> f32 {
        text.chars().map(|c| self.ui_advance(c)).sum()
    }

    /// Draw one line of interface text starting at `x`, vertically centred
    /// on `center_y`, truncated with an ellipsis to fit `max_w`. Returns the
    /// width drawn.
    pub fn ui_text(
        &mut self,
        out: &mut Vec<Inst>,
        text: &str,
        x: f32,
        center_y: f32,
        max_w: f32,
        color: [f32; 4],
    ) -> f32 {
        let (ascent, descent) = self.fonts.ui_metrics();
        let baseline = (center_y + (ascent - descent) / 2.0).round();
        let ellipsis = self.ui_advance('…');
        let fits = self.ui_text_width(text) <= max_w;
        let mut pen = 0.0;
        for c in text.chars() {
            let advance = self.ui_advance(c);
            if !fits && pen + advance + ellipsis > max_w {
                if pen + ellipsis <= max_w {
                    self.ui_glyph(out, '…', x + pen, baseline, color);
                    pen += ellipsis;
                }
                break;
            }
            self.ui_glyph(out, c, x + pen, baseline, color);
            pen += advance;
        }
        pen
    }

    fn ui_glyph(&mut self, out: &mut Vec<Inst>, c: char, x: f32, baseline: f32, color: [f32; 4]) {
        if c == ' ' {
            return;
        }
        if let Some(g) = self.glyph(c, font::UI) {
            out.push(Inst {
                pos: [x.round() + g.left, baseline - g.top],
                size: g.size,
                uv: g.uv,
                color,
                kind: [g.color as u8 as f32, 0.0],
            });
        }
    }

    /// Grid dimensions that fit inside a pane rectangle.
    pub fn grid_size(&self, r: Rect) -> (usize, usize) {
        let cols = ((r.w - 2.0 * self.pad) / self.cell_w).floor().max(2.0) as usize;
        let rows = ((r.h - 2.0 * self.pad) / self.cell_h).floor().max(1.0) as usize;
        (cols, rows)
    }

    /// Top-left pixel of a pane's grid.
    pub fn grid_origin(&self, r: Rect) -> (f32, f32) {
        ((r.x + self.pad).round(), (r.y + self.pad).round())
    }

    pub fn pane(&mut self, out: &mut Vec<Inst>, v: &PaneView) {
        let t = v.term;
        let theme = self.config.theme.clone();
        let (cw, ch) = (self.cell_w, self.cell_h);
        let (ox, oy) = self.grid_origin(v.rect);
        let top = t.top_id();
        let selected = |id: i64, x: usize| match v.selection {
            Some((a, b)) => (id, x) >= a && (id, x) <= b,
            None => false,
        };
        let line_px = self.scale.round().max(1.0);
        // The pane's own background; below full opacity the desktop
        // (optionally blurred) shows through it.
        self.rect(out, v.rect, theme::rgba(theme.bg, self.config.opacity.clamp(0.0, 1.0)));
        // The badge lies on the background, under everything else.
        if let Some(text) = v.badge {
            self.badge(out, v.rect, text);
        }
        // Per-cell search highlight for the row being drawn: 1 = a match,
        // 2 = the current match.
        let mut marks: Vec<u8> = Vec::new();
        let mut shaped: Vec<Shaped> = Vec::new();
        let cursor_row = (t.display_offset == 0 && t.cursor_visible).then_some(t.y);

        for r in 0..t.rows {
            let id = top + r as i64;
            let Some(row) = t.line(id) else { continue };
            let y = oy + r as f32 * ch;
            let n = row.cells.len().min(t.cols);

            marks.clear();
            marks.resize(n, 0);
            let from = v.matches.partition_point(|m| m.1 < (id, 0));
            for m in v.matches[from..].iter().take_while(|m| m.0 .0 <= id) {
                let a = if m.0 .0 == id { m.0 .1 } else { 0 };
                let b = if m.1 .0 == id { (m.1 .1 + 1).min(n) } else { n };
                let kind = if v.current_match == Some(*m) { 2 } else { 1 };
                marks[a.min(b)..b].fill(kind);
            }
            let colors = |cell: &Cell, x: usize| match marks[x] {
                0 => cell_colors(&theme, cell, selected(id, x)),
                1 => (findbar::MATCH_FG, Some(findbar::MATCH_BG)),
                _ => (findbar::MATCH_FG, Some(findbar::CURRENT_BG)),
            };

            // Backgrounds, merged into horizontal runs.
            let mut run: Option<(usize, Rgb)> = None;
            for x in 0..=n {
                let bg = if x < n { colors(&row.cells[x], x).1 } else { None };
                if let Some((start, color)) = run {
                    if bg != Some(color) {
                        let rect = Rect {
                            x: ox + start as f32 * cw,
                            y,
                            w: (x - start) as f32 * cw,
                            h: ch,
                        };
                        self.rect(out, rect, theme::rgba(color, 1.0));
                        run = bg.map(|c| (x, c));
                    }
                } else if let Some(c) = bg {
                    run = Some((x, c));
                }
            }

            // Glyphs and decorations.
            self.shape_row(&row.cells[..n], (cursor_row == Some(r)).then_some(t.x), &mut shaped);
            for x in 0..n {
                let cell = &row.cells[x];
                if cell.flags & term::WIDE_CONT != 0 {
                    continue;
                }
                let fg = theme::rgba(colors(cell, x).0, 1.0);
                let cx = ox + x as f32 * cw;
                match shaped[x] {
                    Shaped::Plain if cell.c != ' ' => self.cell_quad(out, t, cell, cx, y, fg),
                    Shaped::Glyph(id) => {
                        if let Some(g) = self.shaped_glyph(id, style_of(cell)) {
                            out.push(Inst {
                                pos: [cx + g.left, y + self.baseline - g.top],
                                size: g.size,
                                uv: g.uv,
                                color: fg,
                                kind: [g.color as u8 as f32, 0.0],
                            });
                        }
                    }
                    _ => {}
                }
                let w = if cell.flags & term::WIDE != 0 { 2.0 * cw } else { cw };
                let linked = v.link.is_some_and(|l| (id, x) >= l.start && (id, x) <= l.end);
                if v.notes.iter().any(|(a, b)| (id, x) >= *a && (id, x) <= *b) {
                    // Annotated: a thick yellow line under the text.
                    let h = (2.0 * line_px).max(2.0);
                    let note = theme::rgba(theme.ansi[3], 0.9);
                    self.rect(out, Rect { x: cx, y: y + ch - h, w, h }, note);
                }
                if cell.flags & term::UNDERLINE != 0 || linked {
                    let uy = (y + self.baseline + 2.0 * line_px).min(y + ch - line_px);
                    self.rect(out, Rect { x: cx, y: uy, w, h: line_px }, fg);
                }
                if cell.flags & term::STRIKE != 0 {
                    let sy = (y + self.baseline - self.cell_h * 0.24).round();
                    self.rect(out, Rect { x: cx, y: sy, w, h: line_px }, fg);
                }
            }
        }

        if !t.placements.is_empty() {
            self.images(out, t, (ox, oy), top);
        }

        // Shell integration: a mark in the margin beside each prompt, blue
        // once its command succeeded, red if it failed, yellow while it runs.
        if self.config.show_marks && !t.alt {
            let w = (self.pad * 0.5).max(2.0 * self.scale).round();
            let h = (ch * 0.56).round();
            let from = t.marks.partition_point(|m| m.prompt < top);
            for mark in t.marks[from..].iter().take_while(|m| m.prompt < top + t.rows as i64) {
                let color = match (mark.exit, mark.end, mark.output) {
                    (Some(0), _, _) | (None, Some(_), _) => theme.ansi[4],
                    (Some(_), _, _) => theme.ansi[1],
                    (None, None, Some(_)) => theme.ansi[3],
                    (None, None, None) => theme::mix(theme.ansi[4], theme.bg, 0.5),
                };
                let y = oy + (mark.prompt - top) as f32 * ch + ((ch - h) / 2.0).round();
                let x = (v.rect.x + ((self.pad - w) / 2.0).max(0.0)).round();
                self.rect(out, Rect { x, y, w, h }, theme::rgba(color, 1.0));
            }
        }

        // Cursor.
        if t.display_offset == 0 && t.cursor_visible {
            let cell = t
                .line(t.total_pushed + t.y as i64)
                .and_then(|r| r.cells.get(t.x))
                .copied()
                .unwrap_or_default();
            let w = if cell.flags & term::WIDE != 0 { 2.0 * cw } else { cw };
            let r = Rect { x: ox + t.x as f32 * cw, y: oy + t.y as f32 * ch, w, h: ch };
            let color = theme::rgba(theme.cursor, 1.0);
            if !v.focused || v.copy.is_some() {
                // Hollow box while the pane is not focused, or the keyboard
                // is moving copy mode's cursor instead.
                self.rect(out, Rect { h: line_px, ..r }, color);
                self.rect(out, Rect { y: r.y + r.h - line_px, h: line_px, ..r }, color);
                self.rect(out, Rect { w: line_px, ..r }, color);
                self.rect(out, Rect { x: r.x + r.w - line_px, w: line_px, ..r }, color);
            } else if v.blink_on {
                let thick = (2.0 * self.scale).round().max(1.0);
                // DECSCUSR 0 means "the user's default shape".
                let shape = match (t.cursor_shape, self.config.cursor_shape) {
                    (0, CursorShape::Underline) => 3,
                    (0, CursorShape::Bar) => 5,
                    (shape, _) => shape,
                };
                match shape {
                    3 | 4 => self.rect(out, Rect { y: r.y + r.h - thick, h: thick, ..r }, color),
                    5 | 6 => self.rect(out, Rect { w: thick, ..r }, color),
                    _ => {
                        self.rect(out, r, color);
                        if cell.c != ' ' {
                            let ink = theme::rgba(theme.cursor_text.unwrap_or(theme.bg), 1.0);
                            self.cell_quad(out, t, &cell, r.x, r.y, ink);
                        }
                    }
                }
            }
        }

        // A maximized pane says so, and how many are behind it, in its
        // bottom-right corner.
        if let Some(hidden) = v.maximized {
            let s = self.scale;
            let label = format!("MAXIMIZED \u{b7} {hidden} hidden");
            let (pad, h) = ((8.0 * s).round(), (22.0 * s).round());
            let w = self.ui_text_width(&label) + 1.0;
            if v.rect.w > w + 4.0 * pad && v.rect.h > 3.0 * h {
                let tag = Rect { x: v.rect.x + v.rect.w - w - 2.0 * pad, y: v.rect.y + v.rect.h - h, w: w + 2.0 * pad, h };
                self.rect(out, tag, theme::rgba(theme.accent(), 1.0));
                self.ui_text(out, &label, tag.x + pad, tag.y + h / 2.0, w, theme::rgba(theme.bg, 1.0));
            }
        }

        // Instant replay: a bar along the pane's top (the newest lines, at
        // the bottom, are what is being looked at), with a track under it
        // filled up to the frame that is showing.
        if let Some((position, label)) = v.replay {
            let s = self.scale;
            let (pad, h) = ((8.0 * s).round(), (24.0 * s).round());
            let thick = (3.0 * s).round().max(1.0);
            if v.rect.h > 3.0 * h {
                let bar = Rect { x: v.rect.x, y: v.rect.y, w: v.rect.w, h };
                let tint = theme.ansi[5];
                self.rect(out, bar, theme::rgba(theme::mix(theme.tab_bar(), tint, 0.35), 1.0));
                self.rect(out, Rect { y: bar.y + h, h: thick, ..bar }, theme::rgba(theme.divider(), 1.0));
                self.rect(out, Rect { y: bar.y + h, h: thick, w: (bar.w * position.clamp(0.0, 1.0)).round(), ..bar }, theme::rgba(tint, 1.0));
                let ink = theme::rgba(theme.fg, 1.0);
                let hint = "\u{2190} \u{2192} Step    \u{21e7} \u{d7}10    esc Back to Now";
                let hint_w = self.ui_text_width(hint);
                let center = bar.y + h / 2.0;
                let drawn = self.ui_text(out, label, bar.x + pad, center, bar.w - 2.0 * pad, ink);
                if drawn + hint_w + 4.0 * pad < bar.w {
                    self.ui_text(out, hint, bar.x + bar.w - pad - hint_w, center, hint_w + 1.0, theme::rgba(theme.tab_inactive_fg(), 1.0));
                }
            }
        }

        // Timestamps: when each line was last written, at the right edge,
        // said once for a run of lines written at the same moment.
        if v.timestamps {
            let now = crate::clock::now();
            let ink = theme::rgba(theme.tab_inactive_fg(), 1.0);
            let back = theme::rgba(theme.tab_bar(), 0.92);
            let (mut last, mut label) = (0u32, String::new());
            let mut shown = String::new();
            for r in 0..t.rows {
                let Some(stamp) = t.line(t.top_id() + r as i64).map(|row| row.stamp).filter(|s| *s != 0) else { continue };
                if stamp != last {
                    (last, label) = (stamp, crate::clock::label(stamp as u64, now, true));
                }
                let n = label.chars().count();
                if label.is_empty() || label == shown || n + 2 > t.cols {
                    continue;
                }
                let (x, y) = (ox + (t.cols - n) as f32 * cw, oy + r as f32 * ch);
                let lead = (cw / 2.0).round();
                self.rect(out, Rect { x: x - lead, y, w: n as f32 * cw + lead, h: ch }, back);
                for (i, c) in label.chars().enumerate() {
                    let cell = term::Cell { c, ..term::Cell::default() };
                    self.cell_quad(out, t, &cell, x + i as f32 * cw, y, ink);
                }
                shown.clone_from(&label);
            }
        }

        // Broadcast input: a red line along the pane's top and a tag in its
        // top-right corner (copy mode's tag, when there is one, sits there
        // instead).
        if v.broadcast {
            let s = self.scale;
            let red = theme::rgba(theme.ansi[1], 1.0);
            let thick = (2.0 * s).round().max(1.0);
            self.rect(out, Rect { h: thick, ..v.rect }, red);
            let label = "BROADCAST";
            let (pad, h) = ((8.0 * s).round(), (22.0 * s).round());
            let w = self.ui_text_width(label) + 1.0;
            if v.copy.is_none() && v.rect.w > w + 4.0 * pad && v.rect.h > 2.0 * h {
                let tag = Rect { x: v.rect.x + v.rect.w - w - 2.0 * pad, y: v.rect.y, w: w + 2.0 * pad, h };
                self.rect(out, tag, red);
                self.ui_text(out, label, tag.x + pad, tag.y + h / 2.0, w, theme::rgba(theme.bg, 1.0));
            }
        }

        if v.coprocess {
            // A tag in the top-right corner, left of a broadcast one.
            let s = self.scale;
            let color = theme::rgba(theme.ansi[5], 1.0);
            let label = "COPROCESS";
            let (pad, h) = ((8.0 * s).round(), (22.0 * s).round());
            let w = self.ui_text_width(label) + 1.0;
            let right = if v.broadcast { self.ui_text_width("BROADCAST") + 1.0 + 2.0 * pad + line_px * 4.0 } else { 0.0 };
            if v.copy.is_none() && v.rect.w > w + right + 4.0 * pad && v.rect.h > 2.0 * h {
                let tag = Rect { x: v.rect.x + v.rect.w - right - w - 2.0 * pad, y: v.rect.y, w: w + 2.0 * pad, h };
                self.rect(out, tag, color);
                self.ui_text(out, label, tag.x + pad, tag.y + h / 2.0, w, theme::rgba(theme.bg, 1.0));
            }
        }

        // Copy mode: its cursor, a block that does not blink, and a tag in
        // the pane's top-right corner.
        if let Some(((line, col), label)) = v.copy {
            let row = line - t.top_id();
            if (0..t.rows as i64).contains(&row) && col < t.cols {
                let cell = t.line(line).and_then(|r| r.cells.get(col)).copied().unwrap_or_default();
                let w = if cell.flags & term::WIDE != 0 { 2.0 * cw } else { cw };
                let r = Rect { x: ox + col as f32 * cw, y: oy + row as f32 * ch, w, h: ch };
                let color = theme::rgba(theme.ansi[3], 1.0);
                if v.focused {
                    self.rect(out, r, color);
                    if cell.c != ' ' {
                        self.cell_quad(out, t, &cell, r.x, r.y, theme::rgba(theme.bg, 1.0));
                    }
                } else {
                    self.rect(out, Rect { h: line_px, ..r }, color);
                    self.rect(out, Rect { y: r.y + r.h - line_px, h: line_px, ..r }, color);
                    self.rect(out, Rect { w: line_px, ..r }, color);
                    self.rect(out, Rect { x: r.x + r.w - line_px, w: line_px, ..r }, color);
                }
            }
            let s = self.scale;
            let (pad, h) = ((8.0 * s).round(), (22.0 * s).round());
            let w = self.ui_text_width(label) + 1.0;
            if v.rect.w > w + 4.0 * pad && v.rect.h > 2.0 * h {
                // In the top corner, or the bottom one while the cursor is
                // on the top row, so it never hides what is being read.
                let y = if line == t.top_id() { v.rect.y + v.rect.h - h } else { v.rect.y };
                let tag = Rect { x: v.rect.x + v.rect.w - w - 2.0 * pad, y, w: w + 2.0 * pad, h };
                self.rect(out, tag, theme::rgba(theme.ansi[3], 1.0));
                self.ui_text(out, label, tag.x + pad, tag.y + h / 2.0, w, theme::rgba(theme.bg, 1.0));
            }
        }

        // Where the hovered link leads, or the hovered note, in the pane's
        // bottom-left corner.
        let label = match (v.link, v.note) {
            (Some(link), _) => Some(match (link.line, link.column) {
                (0, _) => link.target.clone(),
                (line, 0) => format!("{}:{line}", link.target),
                (line, column) => format!("{}:{line}:{column}", link.target),
            }),
            (None, Some(note)) => Some(format!("\u{270e} {note}")),
            (None, None) => None,
        };
        if let Some(label) = label {
            let s = self.scale;
            let (pad, h) = ((8.0 * s).round(), (22.0 * s).round());
            let room = v.rect.w - 2.0 * pad;
            let w = (self.ui_text_width(&label) + 1.0).min(room);
            if room > 0.0 && v.rect.h > 2.0 * h {
                let tag = Rect { x: v.rect.x, y: v.rect.y + v.rect.h - h, w: w + 2.0 * pad, h };
                self.rect(out, tag.grow(line_px), theme::rgba(theme.divider(), 1.0));
                self.rect(out, tag, theme::rgba(theme.tab_bar(), 1.0));
                let color = theme::rgba(theme.fg, 1.0);
                self.ui_text(out, &label, tag.x + pad, tag.y + h / 2.0, w, color);
            }
        }

        if v.dim && self.config.dim_inactive {
            self.rect(out, v.rect, theme::rgba(theme.bg, self.config.dim_amount));
        }
    }

    /// Draw a pane's badge: `text` as large as fits the top right corner,
    /// in the profile's badge colour.
    fn badge(&mut self, out: &mut Vec<Inst>, rect: Rect, text: &str) {
        use crate::badge::{MAX_HEIGHT, MAX_WIDTH};
        let opacity = self.config.badge_opacity.clamp(0.0, 1.0);
        if text.is_empty() || opacity == 0.0 {
            return;
        }
        let margin = (10.0 * self.scale).round();
        let (max_w, max_h) = (rect.w * MAX_WIDTH - margin, rect.h * MAX_HEIGHT);
        if self.badge_sizes.len() > 64 {
            self.badge_sizes.clear();
        }
        let natural = match self.badge_sizes.get(text) {
            Some(size) => *size,
            None => {
                let size = self.fonts.label_size(text, 100.0);
                self.badge_sizes.insert(text.to_string(), size);
                size
            }
        };
        let Some((w, h)) = natural else { return };
        // The largest size that fits, in steps so that resizing a window
        // does not make a new picture every frame.
        let px = (100.0 * (max_w / w).min(max_h / h)).min(120.0 * self.scale);
        let px = (px / 4.0).floor() * 4.0;
        if px < 8.0 {
            return;
        }
        let key = (text.to_string(), px as u32);
        if !self.badges.contains_key(&key) {
            if self.badges.len() >= 16 {
                self.badges.clear();
            }
            let image = self.fonts.rasterize_label(text, px);
            let image = image.map(|r| std::sync::Arc::new(crate::images::from_rgba(r.w, r.h, r.rgba)));
            self.badges.insert(key.clone(), image);
        }
        let Some(image) = self.badges[&key].clone() else { return };
        let (w, h) = (image.width as f32, image.height as f32);
        let start = out.len();
        out.push(Inst {
            pos: [(rect.x + rect.w - margin - w).round().max(rect.x), (rect.y + margin).round()],
            size: [w.min(rect.w), h.min(rect.h)],
            uv: [0.0, 0.0, (rect.w / w).min(1.0), (rect.h / h).min(1.0)],
            // The picture is white; this gives it the badge's colour.
            color: theme::rgba(self.config.badge_color, opacity),
            kind: [0.0; 2],
        });
        self.image_texture(&image);
        self.image_runs.push((start, out.len(), image.id));
    }

    /// Make sure an image has a texture on the GPU, and note its use.
    fn image_texture(&mut self, image: &crate::images::Image) {
        if let Some((_, used)) = self.textures.get_mut(&image.id) {
            *used = std::time::Instant::now();
            return;
        }
        let size = wgpu::Extent3d { width: image.width, height: image.height, depth_or_array_layers: 1 };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("inline image"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &image.rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * image.width), rows_per_image: None },
            size,
        );
        let view = texture.create_view(&Default::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("inline image"),
            layout: &self.bind_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.image_sampler) },
            ],
        });
        self.textures.insert(image.id, (bind_group, std::time::Instant::now()));
    }

    /// Draw the inline images of a pane: each over the cells of its block
    /// that it still covers. `top` is the first visible line.
    fn images(&mut self, out: &mut Vec<Inst>, t: &Terminal, origin: (f32, f32), top: i64) {
        let (cw, ch) = (self.cell_w, self.cell_h);
        for p in &t.placements {
            let (first, last) = (p.line.max(top), (p.line + p.rows as i64).min(top + t.rows as i64));
            if first >= last || p.image.width > 8192 || p.image.height > 8192 {
                continue;
            }
            // The picture's size on screen, from its block's top-left corner.
            let (w, h) = ((p.extent.0 * cw).max(1.0), (p.extent.1 * ch).max(1.0));

            let start = out.len();
            for id in first..last {
                let Some(row) = t.line(id) else { continue };
                let (y0, y1) = ((id - p.line) as f32 * ch, ((id - p.line + 1) as f32 * ch).min(h));
                let end = (p.col + p.cols).min(row.cells.len()).min(t.cols);
                let covered = |x: usize| x < end && row.cells[x].flags & term::IMAGE != 0;
                let mut x = p.col;
                while x < end && y1 > y0 {
                    if !covered(x) {
                        x += 1;
                        continue;
                    }
                    let run = x;
                    while covered(x) {
                        x += 1;
                    }
                    let (x0, x1) = ((run - p.col) as f32 * cw, ((x - p.col) as f32 * cw).min(w));
                    if x1 <= x0 {
                        continue;
                    }
                    out.push(Inst {
                        pos: [origin.0 + p.col as f32 * cw + x0, origin.1 + (p.line - top) as f32 * ch + y0],
                        size: [x1 - x0, y1 - y0],
                        uv: [x0 / w, y0 / h, x1 / w, y1 / h],
                        color: [1.0; 4],
                        kind: [1.0, 0.0],
                    });
                }
            }
            if out.len() > start {
                // A moving picture shows whichever frame is due now.
                let image = match &p.animation {
                    Some((animation, started)) => {
                        let now = std::time::Instant::now();
                        let (frame, wait) = animation.frame_at(now.duration_since(*started) + self.clock_offset);
                        let due = now + wait;
                        self.next_frame = Some(self.next_frame.map_or(due, |at| at.min(due)));
                        frame.clone()
                    }
                    None => p.image.clone(),
                };
                self.image_texture(&image);
                self.image_runs.push((start, out.len(), image.id));
            }
        }
    }

    /// Draw text being composed with an input method (not yet sent to the
    /// program) at the cursor of the pane in `rect`: underlined, with a bar
    /// at `caret` (a byte offset into `text`).
    pub fn preedit(&mut self, out: &mut Vec<Inst>, rect: Rect, t: &Terminal, text: &str, caret: Option<usize>) {
        use unicode_width::UnicodeWidthChar;
        let theme = self.config.theme.clone();
        let (cw, ch) = (self.cell_w, self.cell_h);
        let (ox, oy) = self.grid_origin(rect);
        let line = self.scale.round().max(1.0);
        let width = |c: char| c.width().unwrap_or(0);
        let total: usize = text.chars().map(width).sum();
        // Start at the cursor, moving left if the text would not fit.
        let start = t.x.min(t.cols.saturating_sub(total));
        let x0 = ox + start as f32 * cw;
        let y = oy + t.y as f32 * ch;
        let shown = total.min(t.cols - start) as f32 * cw;
        let fg = theme::rgba(theme.fg, 1.0);
        self.rect(out, Rect { x: x0, y, w: shown, h: ch }, theme::rgba(theme::mix(theme.bg, theme.fg, 0.14), 1.0));

        let mut cell = 0;
        let mut caret_cell = None;
        for (offset, c) in text.char_indices() {
            if caret == Some(offset) {
                caret_cell = Some(cell);
            }
            let w = width(c);
            if w == 0 || start + cell + w > t.cols {
                continue;
            }
            if c != ' ' {
                self.glyph_quad(out, c, 0, x0 + cell as f32 * cw, y, fg);
            }
            cell += w;
        }
        let under = (y + self.baseline + 2.0 * line).min(y + ch - 2.0 * line);
        self.rect(out, Rect { x: x0, y: under, w: shown, h: 2.0 * line }, fg);
        let caret_x = x0 + caret_cell.unwrap_or(cell) as f32 * cw;
        self.rect(out, Rect { x: caret_x, y, w: (2.0 * self.scale).round().max(1.0), h: ch }, theme::rgba(theme.cursor, 1.0));
    }

    /// An AI suggestion: the rest of the command line, faint, from the
    /// cursor to the end of its row.
    pub fn ghost(&mut self, out: &mut Vec<Inst>, rect: Rect, t: &Terminal, text: &str) {
        use unicode_width::UnicodeWidthChar;
        let theme = self.config.theme.clone();
        let (cw, ch) = (self.cell_w, self.cell_h);
        let (ox, oy) = self.grid_origin(rect);
        let y = oy + t.y as f32 * ch;
        let color = theme::rgba(theme::mix(theme.bg, theme.fg, 0.45), 1.0);
        let mut col = t.x;
        for c in text.chars() {
            let w = c.width().unwrap_or(0);
            if w == 0 {
                continue;
            }
            if col + w > t.cols {
                break;
            }
            if c != ' ' {
                self.glyph_quad(out, c, 0, ox + col as f32 * cw, y, color);
            }
            col += w;
        }
    }

    /// Submit one frame.
    pub fn draw(&mut self, view: &wgpu::TextureView, width: u32, height: u32, insts: &[Inst]) {
        let u = Uniforms {
            screen: [width as f32, height as f32],
            srgb: self.srgb as u8 as f32,
            _pad: 0.0,
        };
        self.queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&u));
        if insts.len() > self.instance_cap {
            self.instance_cap = insts.len().next_power_of_two();
            self.instances = create_instance_buffer(&self.device, self.instance_cap);
        }
        self.queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(insts));

        // Every pane paints its own background, so start fully transparent.
        let clear = wgpu::Color::TRANSPARENT;

        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("frame"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, self.instances.slice(..));
            // Quads are drawn in order; those of an inline image use that
            // image's texture, everything in between the glyph atlas.
            let mut at = 0;
            for (first, end, image) in &self.image_runs {
                let Some((texture, _)) = self.textures.get(image) else { continue };
                if *first > at {
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.draw(0..4, at as u32..*first as u32);
                }
                pass.set_bind_group(0, texture, &[]);
                pass.draw(0..4, *first as u32..*end as u32);
                at = *end;
            }
            if insts.len() > at {
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.draw(0..4, at as u32..insts.len() as u32);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        // Textures of images that have not been on screen for a while are
        // freed; the picture itself stays with its terminal.
        self.image_runs.clear();
        self.frame += 1;
        self.textures.retain(|_, (_, used)| used.elapsed() < std::time::Duration::from_secs(20));
    }
}

fn create_instance_buffer(device: &wgpu::Device, cap: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("instances"),
        size: (cap * std::mem::size_of::<Inst>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn style_of(cell: &Cell) -> u8 {
    (cell.flags & term::BOLD != 0) as u8 | ((cell.flags & term::ITALIC != 0) as u8) << 1
}

fn font_options(config: &Config) -> FontOptions {
    FontOptions {
        bold: config.bold_font,
        italic: config.italic_font,
        antialias: config.antialias,
        smoothing: config.font_smoothing,
    }
}

/// Final (foreground, background) for a cell; `None` background = default.
fn cell_colors(theme: &Theme, cell: &Cell, selected: bool) -> (Rgb, Option<Rgb>) {
    let bold = cell.flags & term::BOLD != 0;
    let mut fg = match cell.fg {
        Color::Default if bold => theme.bold.unwrap_or(theme.fg),
        Color::Indexed(i @ 0..=7) if bold && theme.brighten_bold => theme.indexed(i + 8),
        other => theme.resolve(other).unwrap_or(theme.fg),
    };
    let mut bg = theme.resolve(cell.bg);
    if cell.flags & term::INVERSE != 0 {
        let old_fg = fg;
        fg = bg.unwrap_or(theme.bg);
        bg = Some(old_fg);
    }
    if cell.flags & term::DIM != 0 {
        fg = theme::mix(fg, bg.unwrap_or(theme.bg), 0.45);
    }
    if selected {
        bg = Some(theme.selection);
        fg = theme.selection_text.unwrap_or(fg);
    }
    fg = theme.with_contrast(fg, bg.unwrap_or(theme.bg));
    if cell.flags & term::HIDDEN != 0 {
        fg = bg.unwrap_or(theme.bg);
    }
    (fg, bg)
}

/// Powerline separators are drawn procedurally at exactly one cell, so
/// prompt segments join without the seams or gaps font glyphs leave.
fn powerline(c: char, cw: f32, ch: f32, baseline: f32, line: f32) -> Option<Raster> {
    if !('\u{e0b0}'..='\u{e0b3}').contains(&c) {
        return None;
    }
    let (w, h) = (cw as u32, ch as u32);
    let (fw, fh) = (cw, ch);
    // Distance from a point to the chevron's two strokes.
    let chevron = |x: f32, y: f32| -> f32 {
        let seg = |ax: f32, ay: f32, bx: f32, by: f32| {
            let (dx, dy) = (bx - ax, by - ay);
            let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
            ((x - ax - t * dx).powi(2) + (y - ay - t * dy).powi(2)).sqrt()
        };
        seg(0.0, 0.0, fw, fh / 2.0).min(seg(fw, fh / 2.0, 0.0, fh))
    };
    const N: u32 = 4; // supersampling grid
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for py in 0..h {
        for px in 0..w {
            let mut hits = 0;
            for sy in 0..N {
                for sx in 0..N {
                    let mut x = px as f32 + (sx as f32 + 0.5) / N as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / N as f32;
                    // The left-pointing forms mirror the right-pointing ones.
                    if c == '\u{e0b2}' || c == '\u{e0b3}' {
                        x = fw - x;
                    }
                    let inside = match c {
                        '\u{e0b0}' | '\u{e0b2}' => x <= fw * (1.0 - (2.0 * y / fh - 1.0).abs()),
                        _ => chevron(x, y) <= line * 0.6,
                    };
                    hits += inside as u32;
                }
            }
            rgba.extend_from_slice(&[255, 255, 255, (hits * 255 / (N * N)) as u8]);
        }
    }
    Some(Raster { w, h, left: 0.0, top: baseline, rgba, color: false })
}
