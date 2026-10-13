//! Draws scRGB half-float images through an egui-wgpu paint callback, so values above 1.0 reach
//! an HDR (`Rgba16Float`, extended linear sRGB) surface as they are. Adapted from LightCraft's
//! `lightcraft-hdr-display`: takes ready-made half floats and draws a UV sub-rectangle (zoom/pan).

use std::sync::Arc;

use egui_wgpu::{CallbackResources, CallbackTrait, RenderState, ScreenDescriptor, wgpu};

use crate::decode::HdrImage;

const SHADER: &str = r"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
// x: display headroom (0 = unknown: no roll-off); y: 1 = SDR target (fit HDR into 0..1);
// z: 1 = encode sRGB (an 8-bit non-sRGB target); uv: the texture rectangle shown (min, max)
struct Params { misc: vec4<f32>, uv: vec4<f32> };
@group(0) @binding(2) var<uniform> params: Params;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

// two triangles over the viewport (egui-wgpu sets it to the callback's rectangle)
@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(-1.0, 1.0),
        vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
    );
    let xy = corners[i];
    let t = vec2<f32>((xy.x + 1.0) * 0.5, (1.0 - xy.y) * 0.5);
    var out: VOut;
    out.pos = vec4<f32>(xy, 0.0, 1.0);
    out.uv = mix(params.uv.xy, params.uv.zw, t);
    return out;
}

fn roll_off(c: vec3<f32>, h: f32) -> vec3<f32> {
    let m = max(c.r, max(c.g, c.b));
    let knee = 0.8 * h;
    if (h >= 1.0 && m > knee) {
        let room = h - knee;
        let mapped = knee + room * (1.0 - exp(-(m - knee) / room));
        return c * (mapped / m);
    }
    return c;
}

fn srgb_encode(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let c = max(textureSample(tex, samp, in.uv).rgb, vec3<f32>(0.0));
    if (params.misc.y > 0.5) {
        let sdr = min(roll_off(c, 1.0), vec3<f32>(1.0));
        return vec4<f32>(select(sdr, srgb_encode(sdr), params.misc.z > 0.5), 1.0);
    }
    return vec4<f32>(roll_off(c, params.misc.x), 1.0);
}
";

/// Pipeline and current texture, kept in egui-wgpu's callback resources.
struct Resources {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    linear: wgpu::Sampler,
    nearest: wgpu::Sampler,
    params: wgpu::Buffer,
    current: Option<Current>,
}

struct Current {
    key: u64,
    bind_linear: wgpu::BindGroup,
    bind_nearest: wgpu::BindGroup,
}

impl Resources {
    fn new(device: &wgpu::Device, target: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("hdrview"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty, count: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hdrview"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(1, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                entry(2, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
            ],
        });
        let pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("hdrview"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hdrview"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: target, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = |filter| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("hdrview"),
                mag_filter: filter,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            })
        };
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hdrview"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { pipeline, layout, linear: sampler(wgpu::FilterMode::Linear), nearest: sampler(wgpu::FilterMode::Nearest), params, current: None }
    }

    /// Upload `img` unless it is already the current texture.
    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, key: u64, img: &HdrImage) {
        if self.current.as_ref().is_some_and(|c| c.key == key) {
            return;
        }
        let max = device.limits().max_texture_dimension_2d;
        let (w, h) = (img.width, img.height);
        if w == 0 || h == 0 || w > max || h > max || img.rgba.len() < (w * h * 4) as usize {
            return;
        }
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hdrview"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            texture.as_image_copy(),
            bytemuck::cast_slice(&img.rgba),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 8), rows_per_image: Some(h) },
            size,
        );
        let view = texture.create_view(&Default::default());
        let bind = |sampler: &wgpu::Sampler| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("hdrview"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                    wgpu::BindGroupEntry { binding: 2, resource: self.params.as_entire_binding() },
                ],
            })
        };
        let (bind_linear, bind_nearest) = (bind(&self.linear), bind(&self.nearest));
        self.current = Some(Current { key, bind_linear, bind_nearest });
    }
}

struct Callback {
    key: u64,
    image: Arc<HdrImage>,
    /// Texture rectangle shown: min x, min y, max x, max y (0..1).
    uv: [f32; 4],
    headroom: f32,
    sdr: bool,
    encode_srgb: bool,
    /// Magnified past 1:1: sample nearest so pixels stay crisp.
    nearest: bool,
}

impl CallbackTrait for Callback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(r) = resources.get_mut::<Resources>() {
            r.upload(device, queue, self.key, &self.image);
            let h = if self.headroom.is_finite() { self.headroom.max(0.0) } else { 0.0 };
            let flag = |b: bool| if b { 1.0f32 } else { 0.0 };
            let params = [h, flag(self.sdr), flag(self.encode_srgb), 0.0, self.uv[0], self.uv[1], self.uv[2], self.uv[3]];
            queue.write_buffer(&r.params, 0, bytemuck::cast_slice(&params));
        }
        Vec::new()
    }

    fn paint(&self, _info: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, resources: &CallbackResources) {
        let Some(r) = resources.get::<Resources>() else { return };
        let Some(c) = &r.current else { return };
        if c.key != self.key {
            return; // (couldn't upload this one)
        }
        pass.set_pipeline(&r.pipeline);
        pass.set_bind_group(0, if self.nearest { &c.bind_nearest } else { &c.bind_linear }, &[]);
        pass.draw(0..6, 0..1);
    }
}

/// One image draw: which texture, which part of it, how.
pub struct Draw<'a> {
    /// Unique per decoded image: the texture is uploaded once per key.
    pub key: u64,
    pub image: &'a Arc<HdrImage>,
    /// Texture rectangle shown: min x, min y, max x, max y (0..1).
    pub uv: [f32; 4],
    /// Display headroom for the highlight roll-off (0 = unknown).
    pub headroom: f32,
    /// Sample nearest (magnified past 2:1).
    pub nearest: bool,
}

/// The window's image presenter.
pub struct Presenter {
    /// The surface is HDR (`Rgba16Float` scRGB): values above 1.0 are shown brighter than white.
    pub hdr: bool,
    pub max_side: u32,
    /// SDR surface without an sRGB format: the shader encodes.
    encode_srgb: bool,
}

impl Presenter {
    /// Set up the pipeline for the window's surface format. `None` without wgpu.
    pub fn new(render_state: Option<&RenderState>) -> Option<Presenter> {
        let rs = render_state?;
        let format = rs.target_format;
        rs.renderer.write().callback_resources.insert(Resources::new(&rs.device, format));
        let hdr = format == wgpu::TextureFormat::Rgba16Float;
        log::info!(
            "surface {format:?} on {:?}: {}",
            rs.adapter.get_info().backend,
            if hdr { "HDR (scRGB)" } else { "SDR" }
        );
        Some(Presenter { hdr, max_side: rs.device.limits().max_texture_dimension_2d, encode_srgb: !hdr && !format.is_srgb() })
    }

    /// Draw `d` into `rect`.
    pub fn paint(&self, painter: &egui::Painter, rect: egui::Rect, d: Draw<'_>) {
        let cb = Callback {
            key: d.key,
            image: d.image.clone(),
            uv: d.uv,
            headroom: if self.hdr { d.headroom } else { 0.0 },
            sdr: !self.hdr,
            encode_srgb: self.encode_srgb,
            nearest: d.nearest,
        };
        painter.add(egui_wgpu::Callback::new_paint_callback(rect, cb));
    }
}
