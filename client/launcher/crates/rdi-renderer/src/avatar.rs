//! U4e2: the skin preview's player (Compose `PlayerModel` with `autoRotate`, `animateWalk` and
//! the outer layer). 2026-11-27: also the room page's members, one figure each, standing still in a
//! three-quarter view and turning while the pointer is on them. Every figure renders into its own
//! offscreen RGBA texture that Slint shows as an image. A moving figure alternates two output
//! textures, so every new frame is a different image to Slint. 2026-11-28: the camera orbits the
//! player (Compose `PlayerModelRenderer`), so the light stays on the player's front and a drag can
//! look from above or below.
use crate::{
    scene::{
        self,
        player::{Appearance, Skin},
        player_geometry as geometry,
    },
};
use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use wgpu::util::DeviceExt;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const SOURCE: &str = include_str!("avatar.wgsl");
/// One turn every eight seconds and a slow walk, close to the Compose preview.
const TURN_RADIANS_PER_SECOND: f32 = std::f32::consts::TAU / 8.;
const WALK_RADIANS_PER_SECOND: f32 = 5.5;
const LEG_SWING: f32 = 0.55;
const ARM_SWING: f32 = 0.45;
/// A still member looks a little to the side, like the player in the inventory.
pub const STILL_TURN: f32 = 0.45;
/// How long a member takes to turn back to the still pose once the pointer leaves.
pub const SETTLE_SECONDS: f64 = 0.3;
/// A drag, per physical pixel, as Compose's `PlayerModelRenderSession.drag`.
const DRAG_TURN_PER_PIXEL: f32 = 0.65 * std::f32::consts::PI / 180.;
const DRAG_PITCH_PER_PIXEL: f32 = 0.35 * std::f32::consts::PI / 180.;
/// How far a drag looks from above or below.
pub const MAX_PITCH: f32 = 80. * std::f32::consts::PI / 180.;
/// The camera at `turn` and `pitch` 0, and the point it orbits.
const EYE: Vec3 = Vec3::new(0., 20., 78.);
const TARGET: Vec3 = Vec3::new(0., 16., 0.);

/// Where the camera stands, in radians: `turn` around the player (0 in front of the face, growing
/// moves round to the player's right side) and `pitch` above the usual height (negative below); and how far
/// the arms and legs swing (-1 to 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub turn: f32,
    pub pitch: f32,
    pub swing: f32,
}

impl Pose {
    /// A member standing still.
    pub const STILL: Pose = Pose { turn: STILL_TURN, pitch: 0., swing: 0. };

    /// Turning and walking, `seconds` after starting at `turn` with the limbs together.
    pub fn walking(turn: f32, seconds: f64) -> Self {
        Self::walking_from(Pose { turn, pitch: 0., swing: 0. }, seconds)
    }

    /// Turning and walking on from `from`, `seconds` later, at the same height.
    pub fn walking_from(from: Pose, seconds: f64) -> Self {
        let t = seconds as f32;
        let phase = from.swing.clamp(-1., 1.).asin();
        Self {
            turn: from.turn + t * TURN_RADIANS_PER_SECOND,
            pitch: from.pitch,
            swing: (phase + t * WALK_RADIANS_PER_SECOND).sin(),
        }
    }

    /// `self` with the camera dragged by (`dx`, `dy`) physical pixels: the player turns with the
    /// pointer, as if held; dragging down looks from below.
    pub fn dragged(self, dx: f32, dy: f32) -> Self {
        Self {
            turn: self.turn + dx * DRAG_TURN_PER_PIXEL,
            pitch: (self.pitch - dy * DRAG_PITCH_PER_PIXEL).clamp(-MAX_PITCH, MAX_PITCH),
            swing: self.swing,
        }
    }

    /// From `from` back to the still pose, the short way round, `seconds` after the pointer left;
    /// the still pose from `SETTLE_SECONDS` on.
    pub fn settling(from: Pose, seconds: f64) -> Self {
        let progress = (seconds / SETTLE_SECONDS).clamp(0., 1.) as f32;
        let ease = 1. - (1. - progress).powi(3);
        let tau = std::f32::consts::TAU;
        let delta = (STILL_TURN - from.turn + tau / 2.).rem_euclid(tau) - tau / 2.;
        if progress >= 1. {
            return Self::STILL;
        }
        Self { turn: from.turn + delta * ease, pitch: from.pitch * (1. - ease), swing: from.swing * (1. - ease) }
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    vp: [[f32; 4]; 4],
    model: [[f32; 4]; 4],
    bones: [[[f32; 4]; 4]; 7],
    traits: [f32; 4],
}

fn pivot(position: Vec3, pitch: f32) -> Mat4 {
    Mat4::from_translation(position) * Mat4::from_rotation_x(pitch) * Mat4::from_translation(-position)
}

/// The camera on its orbit around the player for `pose`.
fn eye(pose: Pose) -> Vec3 {
    let offset = EYE - TARGET;
    let radius = offset.length();
    let limit = 85f32.to_radians();
    let elevation = (offset.y.atan2(offset.z) + pose.pitch).clamp(-limit, limit);
    TARGET + radius * Vec3::new(-pose.turn.sin() * elevation.cos(), elevation.sin(), pose.turn.cos() * elevation.cos())
}

/// The player in `pose`: seen from the orbiting camera, limbs swinging opposite each other.
fn params(pose: Pose, slim: bool, cape: bool, aspect: f32) -> Params {
    let swing = pose.swing;
    let arm = if slim { 5.5 } else { 6. };
    let bones = [
        Mat4::IDENTITY,
        Mat4::IDENTITY,
        pivot(Vec3::new(-arm, 22., 0.), swing * ARM_SWING),
        pivot(Vec3::new(arm, 22., 0.), -swing * ARM_SWING),
        pivot(Vec3::new(-1.9, 12., 0.), -swing * LEG_SWING),
        pivot(Vec3::new(1.9, 12., 0.), swing * LEG_SWING),
        pivot(Vec3::new(0., 24., -2.1), 0.12 + swing.abs() * 0.18),
    ];
    let model = Mat4::IDENTITY;
    let view = glam::camera::rh::view::look_at_mat4(eye(pose), TARGET, Vec3::Y);
    let projection = glam::camera::rh::proj::directx::perspective(30f32.to_radians(), aspect, 1., 200.);
    Params {
        vp: (projection * view).to_cols_array_2d(),
        model: model.to_cols_array_2d(),
        bones: bones.map(|m| m.to_cols_array_2d()),
        traits: [cape as u8 as f32, 0., 0., 0.],
    }
}

struct Target {
    output: wgpu::Texture,
    view: wgpu::TextureView,
}

/// One player: its mesh, textures and parameters, and its output textures.
struct Figure {
    uniforms: wgpu::Buffer,
    vertices: wgpu::Buffer,
    count: u32,
    group: wgpu::BindGroup,
    slim: bool,
    cape: bool,
    size: (u32, u32),
    targets: Vec<Target>,
    next: usize,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    figures: HashMap<String, Figure>,
    /// Depth buffers by size; every pass clears and discards it, so figures share them.
    depths: HashMap<(u32, u32), wgpu::TextureView>,
}

impl Renderer {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Result<Self> {
        scene::checked(&device.clone(), || Self::create(device, queue))
    }

    fn create(device: wgpu::Device, queue: wgpu::Queue) -> Result<Self> {
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("avatar"),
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
                texture_entry(1),
                texture_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("avatar"),
            source: wgpu::ShaderSource::Wgsl(SOURCE.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("avatar"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let attributes = wgpu::vertex_attr_array![0=>Float32x3,1=>Float32x2,2=>Float32x3,3=>Float32,4=>Float32,5=>Float32];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("avatar"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<geometry::Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &attributes,
                })],
            },
            // The cape and the outer layer are seen from both sides.
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor::default());
        Ok(Self { device, queue, pipeline, layout, sampler, figures: HashMap::new(), depths: HashMap::new() })
    }

    fn texture(&self, label: &str, image: &image::RgbaImage) -> wgpu::Texture {
        let (width, height) = image.dimensions();
        self.device.create_texture_with_data(
            &self.queue,
            &wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            image.as_raw(),
        )
    }

    /// Uploads the player `key` (a new one, or a new skin and cape for it); both must be
    /// normalized (`player::normalize`).
    pub fn set_figure(&mut self, key: &str, appearance: &Appearance) -> Result<()> {
        let Appearance { skin: Skin { pixels, slim }, cape } = appearance;
        let (width, height) = pixels.dimensions();
        ensure!(width == 64 && (height == 32 || height == 64), "Avatar skin must be normalized");
        let skin = self.texture("avatar skin", pixels);
        let has_cape = cape.is_some();
        let blank = image::RgbaImage::new(64, 32);
        let cape = self.texture("avatar cape", cape.as_ref().unwrap_or(&blank));
        let mesh = geometry::mesh(*slim, height == 32, true, has_cape);
        let vertices = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("avatar mesh"),
            contents: bytemuck::cast_slice(&mesh),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let uniforms = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("avatar params"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("avatar"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&skin.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&cape.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        // The output textures stay: Slint may still show the last frame until the next one.
        let (size, targets, next) = match self.figures.remove(key) {
            Some(old) => (old.size, old.targets, old.next),
            None => ((0, 0), Vec::new(), 0),
        };
        let figure = Figure { uniforms, vertices, count: mesh.len() as u32, group, slim: *slim, cape: has_cape, size, targets, next };
        self.figures.insert(key.to_owned(), figure);
        Ok(())
    }

    pub fn has_figure(&self, key: &str) -> bool {
        self.figures.contains_key(key)
    }

    /// Drops the player `key` and its textures.
    pub fn remove_figure(&mut self, key: &str) {
        self.figures.remove(key);
        let used: Vec<(u32, u32)> = self.figures.values().map(|f| f.size).collect();
        self.depths.retain(|size, _| used.contains(size));
    }

    fn make_texture(&self, label: &str, (width, height): (u32, u32), format: wgpu::TextureFormat, usage: wgpu::TextureUsages) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    }

    /// Draws the player `key` in `pose` and returns the texture to show; `None` for a key without
    /// a player. A figure drawn once has one output texture; the second comes with the next frame.
    pub fn render(&mut self, key: &str, pose: Pose, width: u32, height: u32) -> Result<Option<wgpu::Texture>> {
        let size = (width.clamp(16, 2048), height.clamp(16, 2048));
        if !self.figures.contains_key(key) {
            return Ok(None);
        }
        if !self.depths.contains_key(&size) {
            let depth = self.make_texture("avatar depth", size, wgpu::TextureFormat::Depth32Float, wgpu::TextureUsages::RENDER_ATTACHMENT);
            self.depths.insert(size, depth.create_view(&Default::default()));
        }
        let needs_target = {
            let figure = self.figures.get_mut(key).context("avatar figure")?;
            if figure.size != size {
                figure.size = size;
                figure.targets.clear();
                figure.next = 0;
            }
            figure.next >= figure.targets.len()
        };
        if needs_target {
            let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC;
            let output = self.make_texture("avatar output", size, FORMAT, usage);
            let view = output.create_view(&Default::default());
            self.figures.get_mut(key).context("avatar figure")?.targets.push(Target { output, view });
        }
        let used: Vec<(u32, u32)> = self.figures.values().map(|f| f.size).collect();
        self.depths.retain(|size, _| used.contains(size));
        let figure = self.figures.get_mut(key).context("avatar figure")?;
        let params = params(pose, figure.slim, figure.cape, size.0 as f32 / size.1 as f32);
        self.queue.write_buffer(&figure.uniforms, 0, bytemuck::bytes_of(&params));
        let target = &figure.targets[figure.next];
        figure.next = (figure.next + 1) % 2;
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("avatar") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("avatar"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depths[&size],
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &figure.group, &[]);
            pass.set_vertex_buffer(0, figure.vertices.slice(..));
            pass.draw(0..figure.count, 0..1);
        }
        self.queue.submit([encoder.finish()]);
        Ok(Some(target.output.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_validates() {
        let module = naga::front::wgsl::parse_str(SOURCE).unwrap();
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
            .validate(&module)
            .unwrap();
    }

    fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::from_env().unwrap_or_default(),
            flags: wgpu::InstanceFlags::from_build_config().with_env(),
            backend_options: wgpu::BackendOptions::from_env_or_default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            eprintln!("no GPU adapter; skipped");
            return None;
        };
        Some(pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).expect("device"))
    }

    /// Reads a frame back as an image.
    fn read(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> image::RgbaImage {
        let (width, height) = (texture.width(), texture.height());
        let row = 4 * width;
        let aligned = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(aligned) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(aligned), rows_per_image: Some(height) },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let data = buffer.slice(..).get_mapped_range().expect("mapped").to_vec();
        image::RgbaImage::from_fn(width, height, |x, y| {
            let i = (y * aligned + x * 4) as usize;
            image::Rgba([data[i], data[i + 1], data[i + 2], data[i + 3]])
        })
    }

    /// Renders Steve with a cape offscreen and reads it back: the middle column holds the player,
    /// the corners stay transparent. Skipped without a GPU adapter; `AVATAR_CAPTURE_PATH` saves
    /// the frame as a PNG.
    #[test]
    fn draws_a_player_on_a_transparent_background() {
        let Some((device, queue)) = device() else { return };
        let mut renderer = Renderer::new(device.clone(), queue.clone()).expect("renderer");
        assert!(renderer.render("preview", Pose::walking(0., 0.), 60, 90).unwrap().is_none(), "nothing before an appearance");
        let mut steve = Appearance::steve().unwrap();
        steve.cape = Some(image::RgbaImage::from_pixel(64, 32, image::Rgba([200, 30, 30, 255])));
        renderer.set_figure("preview", &steve).unwrap();
        let (width, height) = (300u32, 450u32);
        let texture = renderer.render("preview", Pose::walking(0., 1.3), width, height).unwrap().expect("frame");
        let second = renderer.render("preview", Pose::walking(0., 1.4), width, height).unwrap().expect("frame");
        assert_ne!(texture, second, "frames alternate between two textures");
        let image = read(&device, &queue, &texture);
        assert_eq!(image.get_pixel(2, 2)[3], 0, "transparent corner");
        assert_eq!(image.get_pixel(width - 3, height - 3)[3], 0, "transparent corner");
        let opaque = (0..height).filter(|y| image.get_pixel(width / 2, *y)[3] > 200).count();
        assert!(opaque as u32 > height / 2, "the player fills the middle column: {opaque} rows");
        if let Ok(path) = std::env::var("AVATAR_CAPTURE_PATH") {
            image.save(path).unwrap();
        }
    }

    /// Room members: each figure keeps its own player, a still figure needs one texture, and a
    /// removed figure draws nothing. `AVATAR_MEMBERS_CAPTURE_PATH` saves the two still figures.
    #[test]
    fn figures_are_separate_players() {
        let Some((device, queue)) = device() else { return };
        let mut renderer = Renderer::new(device.clone(), queue.clone()).expect("renderer");
        let steve = Appearance::steve().unwrap();
        let red = Appearance { skin: Skin { pixels: image::RgbaImage::from_pixel(64, 64, image::Rgba([220, 20, 20, 255])), slim: true }, cape: None };
        renderer.set_figure("a", &steve).unwrap();
        renderer.set_figure("b", &red).unwrap();
        let (width, height) = (240u32, 360u32);
        let a = renderer.render("a", Pose::STILL, width, height).unwrap().expect("a");
        let b = renderer.render("b", Pose::STILL, width, height).unwrap().expect("b");
        assert_ne!(a, b);
        let (a, b) = (read(&device, &queue, &a), read(&device, &queue, &b));
        let red_pixels = |image: &image::RgbaImage| image.pixels().filter(|p| p[3] > 200 && p[0] > 120 && p[1] < 40 && p[2] < 40).count();
        assert!(red_pixels(&b) > 1000, "b is the red player");
        assert!(red_pixels(&a) < 50, "a is still Steve");
        assert!(renderer.has_figure("a"));
        renderer.remove_figure("a");
        assert!(!renderer.has_figure("a"));
        assert!(renderer.render("a", Pose::STILL, width, height).unwrap().is_none());
        if let Ok(path) = std::env::var("AVATAR_MEMBERS_CAPTURE_PATH") {
            let mut both = image::RgbaImage::from_pixel(width * 2, height, image::Rgba([236, 238, 232, 255]));
            image::imageops::overlay(&mut both, &a, 0, 0);
            image::imageops::overlay(&mut both, &b, i64::from(width), 0);
            both.save(path).unwrap();
        }
    }

    #[test]
    fn hovering_turns_from_the_still_pose_and_settles_back() {
        let start = Pose::walking(STILL_TURN, 0.);
        assert_eq!(start, Pose::STILL, "turning starts where the still figure stands");
        let moving = Pose::walking(STILL_TURN, 2.);
        assert!((moving.turn - STILL_TURN - std::f32::consts::FRAC_PI_2).abs() < 1e-4, "a quarter turn in two seconds");
        assert_eq!(Pose::settling(moving, 0.), moving, "settling starts where the pointer left");
        assert_eq!(Pose::settling(moving, SETTLE_SECONDS), Pose::STILL);
        let halfway = Pose::settling(moving, SETTLE_SECONDS / 2.);
        assert!(halfway.turn < moving.turn && halfway.turn > STILL_TURN, "the short way back: {halfway:?}");
        assert!(halfway.swing.abs() < moving.swing.abs() || moving.swing == 0.);
        // After most of a turn the short way back goes on forward.
        let around = Pose { turn: STILL_TURN + 5.5, pitch: 0., swing: 0. };
        assert!(Pose::settling(around, SETTLE_SECONDS / 2.).turn > around.turn);
    }

    #[test]
    fn legacy_skins_hide_an_opaque_hat_layer() {
        use crate::scene::player::notch_transparency;
        let mut filled = image::RgbaImage::from_pixel(64, 32, image::Rgba([0, 0, 0, 255]));
        notch_transparency(&mut filled);
        assert_eq!(filled.get_pixel(40, 8)[3], 0, "an opaque hat is hidden");
        assert_eq!(filled.get_pixel(8, 8)[3], 255, "the face stays");
        let mut drawn = image::RgbaImage::from_pixel(64, 32, image::Rgba([0, 0, 0, 255]));
        drawn.get_pixel_mut(33, 1)[3] = 0;
        notch_transparency(&mut drawn);
        assert_eq!(drawn.get_pixel(40, 8)[3], 255, "a hat with transparency is kept");
        let mut modern = image::RgbaImage::from_pixel(64, 64, image::Rgba([0, 0, 0, 255]));
        notch_transparency(&mut modern);
        assert_eq!(modern.get_pixel(40, 8)[3], 255, "only legacy skins");
    }

    #[test]
    fn params_match_the_shader_layout_and_swing_limbs() {
        assert_eq!(std::mem::size_of::<Params>(), 64 * 9 + 16);
        let a = params(Pose::walking(0., 0.3), false, true, 2. / 3.);
        // Arms and legs swing opposite each other; head and body stay still.
        assert_eq!(a.bones[0], Mat4::IDENTITY.to_cols_array_2d());
        assert_ne!(a.bones[2], a.bones[3]);
        assert_ne!(a.bones[4], a.bones[5]);
        assert_eq!(a.traits[0], 1.);
        assert_eq!(params(Pose::walking(0., 0.3), false, false, 1.).traits[0], 0.);
        // The camera goes round over time.
        assert_ne!(params(Pose::walking(0., 0.), false, false, 1.).vp, params(Pose::walking(0., 1.), false, false, 1.).vp);
        // A still member's limbs hang straight.
        let still = params(Pose::STILL, false, false, 1.);
        assert_eq!(still.bones[2], Mat4::IDENTITY.to_cols_array_2d());
    }

    /// Orbiting the camera by `turn` shows the same picture as turning the player the other way
    /// in front of the old fixed camera, so the framing did not change.
    #[test]
    fn the_orbit_frames_the_player_as_the_fixed_camera_did() {
        let projection = glam::camera::rh::proj::directx::perspective(30f32.to_radians(), 2. / 3., 1., 200.);
        let fixed = projection * glam::camera::rh::view::look_at_mat4(EYE, TARGET, Vec3::Y);
        assert!(eye(Pose { turn: 0., pitch: 0., swing: 0. }).abs_diff_eq(EYE, 1e-4));
        for turn in [0., STILL_TURN, 2.1, -1.3] {
            let pose = Pose { turn, pitch: 0., swing: 0. };
            let orbit = Mat4::from_cols_array_2d(&params(pose, false, false, 2. / 3.).vp);
            assert!(orbit.abs_diff_eq(fixed * Mat4::from_rotation_y(turn), 1e-3), "turn {turn}");
        }
        // Looking from above raises the camera, from below lowers it, at the same distance.
        let above = eye(Pose { turn: 0., pitch: 0.5, swing: 0. });
        let below = eye(Pose { turn: 0., pitch: -0.5, swing: 0. });
        assert!(above.y > EYE.y && below.y < TARGET.y);
        assert!(((above - TARGET).length() - (EYE - TARGET).length()).abs() < 1e-3);
    }

    #[test]
    fn dragging_turns_and_tilts_within_limits() {
        let dragged = Pose::STILL.dragged(100., 0.);
        assert!((dragged.turn - STILL_TURN - 65f32.to_radians()).abs() < 1e-4, "0.65° per pixel");
        assert_eq!(dragged.pitch, 0.);
        let up = Pose::STILL.dragged(0., -100.);
        assert!((up.pitch - 35f32.to_radians()).abs() < 1e-4, "dragging up looks from above");
        assert_eq!(Pose::STILL.dragged(0., -10_000.).pitch, MAX_PITCH);
        assert_eq!(Pose::STILL.dragged(0., 10_000.).pitch, -MAX_PITCH);
        // Settling brings the camera back to the usual height.
        assert_eq!(Pose::settling(up, SETTLE_SECONDS), Pose::STILL);
        assert!(Pose::settling(up, SETTLE_SECONDS / 2.).pitch < up.pitch);
        // Walking on after a drag keeps the height and the stride.
        let mid = Pose { turn: 1., pitch: 0.3, swing: 0.6 };
        let on = Pose::walking_from(mid, 0.);
        assert!((on.swing - 0.6).abs() < 1e-5 && on.pitch == 0.3 && on.turn == 1.);
    }
}
