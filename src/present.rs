//! Draws scRGB half-float images through an egui-wgpu paint callback, so values above 1.0 reach
//! an HDR (`Rgba16Float`, extended linear sRGB) surface as they are. Adapted from LightCraft's
//! `lightcraft-hdr-display`: takes ready-made half floats, draws a UV sub-rectangle (zoom/pan),
//! and combines a gain map image's base and map here, at the display's current headroom.

use std::sync::Arc;

use egui_wgpu::{CallbackResources, CallbackTrait, RenderState, ScreenDescriptor, wgpu};

use crate::decode::HdrImage;
use crate::settings::{Enlarge, Shrink};

const SHADER: &str = r"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
// misc.x: display headroom (0 = unknown: no roll-off); misc.y: 1 = SDR target (fit HDR into
// 0..1); misc.z: 1 = encode sRGB (an 8-bit non-sRGB target); misc.w: quarter turns clockwise the
// image is shown rotated by; uv: the rectangle shown, in the rotated image (min, max).
// The gain map (ISO 21496-1, log2 gains): gain.x = 1 when present, gain.yz = base / alternate
// headroom (log2), gain.w = 1 for a single-channel map (R8); m0..m2: base primaries → sRGB
// rows, applied after the gain. gmin.w: how far below the headroom the roll-off starts (0: none).
// gmax.w: the filter (0: the sampler's, 2: bicubic, 3: Lanczos; also how far each reaches);
// ginv_gamma.w: texels per screen pixel. goff_base.w: 1 to show a RAW developed in HDR in SDR,
// which goff_alt.w stops were lifted for (see `ToSdr`).
struct Params {
    misc: vec4<f32>, uv: vec4<f32>,
    gmin: vec4<f32>, gmax: vec4<f32>, ginv_gamma: vec4<f32>, goff_base: vec4<f32>, goff_alt: vec4<f32>,
    gain: vec4<f32>, m0: vec4<f32>, m1: vec4<f32>, m2: vec4<f32>,
};
@group(0) @binding(2) var<uniform> params: Params;
@group(0) @binding(3) var gain_tex: texture_2d<f32>;
@group(0) @binding(4) var gain_samp: sampler;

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
    let d = mix(params.uv.xy, params.uv.zw, t);
    // the rotated picture's point d is the texture's:
    switch (u32(params.misc.w + 0.5) % 4u) {
        case 1u: { out.uv = vec2<f32>(d.y, 1.0 - d.x); }
        case 2u: { out.uv = vec2<f32>(1.0 - d.x, 1.0 - d.y); }
        case 3u: { out.uv = vec2<f32>(1.0 - d.y, d.x); }
        default: { out.uv = d; }
    }
    return out;
}

fn roll_off(c: vec3<f32>, h: f32) -> vec3<f32> {
    let m = max(c.r, max(c.g, c.b));
    let room = params.gmin.w;
    let knee = h - room;
    if (room > 0.0 && m > knee) {
        let mapped = knee + room * (1.0 - exp(-(m - knee) / room));
        return c * (mapped / m);
    }
    return c;
}

// `ToSdr::apply`: undo the lift of the highlights
fn unlift(c: vec3<f32>, lift: f32) -> vec3<f32> {
    let knee = 0.18;
    let m = max(c.r, max(c.g, c.b));
    if (m <= knee) { return c; }
    let white = log2(1.0 / knee);
    let stops = log2(m / knee);
    if (stops >= white + lift) { return c / m; }
    var t = stops / (white + lift);
    for (var i = 0; i < 5; i++) {
        t -= (white * t + lift * t * t * (3.0 - 2.0 * t) - stops) / (white + 6.0 * lift * t * (1.0 - t));
    }
    return c * (knee * exp2(white * t) / m);
}

const PI: f32 = 3.14159265;

// the filter at `x`: Catmull-Rom (reaching 2) or Lanczos (3)
fn kernel(x: f32, reach: f32) -> f32 {
    let a = abs(x);
    if (a >= reach) { return 0.0; }
    if (reach > 2.5) {
        if (a < 1e-4) { return 1.0; }
        return 3.0 * sin(PI * a) * sin(PI * a / 3.0) / (PI * PI * a * a);
    }
    if (a < 1.0) { return (1.5 * a - 2.5) * a * a + 1.0; }
    return ((-0.5 * a + 2.5) * a - 4.0) * a + 2.0;
}

// the image at `uv` through the filter (widened when shrinking, so that it covers every texel),
// kept within the nearest texels' range: no halos beside bright highlights
fn filtered(uv: vec2<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(tex));
    let reach = params.gmax.w;
    let wide = max(params.ginv_gamma.w, 1.0);
    let p = uv * vec2<f32>(size) - 0.5;
    let first = vec2<i32>(ceil(p - reach * wide));
    let last = vec2<i32>(floor(p + reach * wide));
    var sum = vec3<f32>(0.0);
    var total = 0.0;
    var lo = vec3<f32>(1e9);
    var hi = vec3<f32>(-1e9);
    for (var y = first.y; y <= last.y; y++) {
        let dy = (f32(y) - p.y) / wide;
        let wy = kernel(dy, reach);
        for (var x = first.x; x <= last.x; x++) {
            let dx = (f32(x) - p.x) / wide;
            let w = wy * kernel(dx, reach);
            let c = textureLoad(tex, clamp(vec2<i32>(x, y), vec2<i32>(0), size - 1), 0).rgb;
            sum += c * w;
            total += w;
            if (abs(dx) <= 1.0 && abs(dy) <= 1.0) {
                lo = min(lo, c);
                hi = max(hi, c);
            }
        }
    }
    return clamp(sum / total, lo, hi);
}

fn srgb_encode(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

// the gain map's weight for headroom `h` (linear): 0 = SDR base, 1 = full HDR rendition
fn gain_weight(h: f32) -> f32 {
    if (h <= 1.0) { return 0.0; }
    let span = params.gain.z - params.gain.y;
    if (abs(span) < 1e-6) { return select(0.0, 1.0, log2(h) >= params.gain.z); }
    return clamp((log2(h) - params.gain.y) / span, 0.0, 1.0);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    var c: vec3<f32>;
    if (params.gmax.w > 0.5) {
        c = filtered(in.uv);
    } else {
        c = textureSampleLevel(tex, samp, in.uv, 0.0).rgb;
    }
    if (params.gain.x > 0.5) {
        let h = select(params.misc.x, 1.0, params.misc.y > 0.5);
        let w = gain_weight(h);
        let s = textureSampleLevel(gain_tex, gain_samp, in.uv, 0.0);
        let code = clamp(select(s.rgb, s.rrr, params.gain.w > 0.5), vec3<f32>(0.0), vec3<f32>(1.0));
        let g = params.gmin.rgb + (params.gmax.rgb - params.gmin.rgb) * pow(code, params.ginv_gamma.rgb);
        let lin = max((c + params.goff_base.rgb) * exp2(g * w) - params.goff_alt.rgb, vec3<f32>(0.0));
        c = vec3<f32>(dot(params.m0.xyz, lin), dot(params.m1.xyz, lin), dot(params.m2.xyz, lin));
    }
    c = max(c, vec3<f32>(0.0));
    if (params.goff_base.w > 0.5) { c = unlift(c, params.goff_alt.w); }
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
    no_gain: wgpu::TextureView,
    current: Option<Current>,
}

/// Uniform floats (11 vec4s, see the shader's `Params`).
const PARAMS_LEN: usize = 44;

/// A sampled texture filled with `data` (tightly packed rows).
fn texture(device: &wgpu::Device, queue: &wgpu::Queue, (w, h): (u32, u32), format: wgpu::TextureFormat, data: &[u8]) -> wgpu::Texture {
    let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
    let t = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hdrview"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let bpp = format.block_copy_size(None).unwrap_or(4);
    queue.write_texture(t.as_image_copy(), data, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * bpp), rows_per_image: Some(h) }, size);
    t
}

struct Current {
    key: u64,
    /// An animation's texture and the frame it holds (rewritten in place as the frame changes).
    frames: Option<(wgpu::Texture, usize)>,
    bind_linear: wgpu::BindGroup,
    bind_nearest: wgpu::BindGroup,
}

impl Resources {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, target: wgpu::TextureFormat) -> Self {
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
                entry(
                    3,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(4, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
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
            size: PARAMS_LEN as u64 * 4,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // stands in for the gain map of images without one
        let no_gain = texture(device, queue, (1, 1), wgpu::TextureFormat::Rgba8Unorm, &[0, 0, 0, 255]);
        Self {
            pipeline,
            layout,
            linear: sampler(wgpu::FilterMode::Linear),
            nearest: sampler(wgpu::FilterMode::Nearest),
            params,
            no_gain: no_gain.create_view(&Default::default()),
            current: None,
        }
    }

    /// Upload `img` (frame `frame` of an animation) unless it is already the current texture.
    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, key: u64, img: &HdrImage, frame: usize) {
        let (w, h) = (img.width, img.height);
        let anim = img.animation.as_ref().filter(|a| a.frames.iter().all(|f| f.len() == (w * h * 4) as usize));
        let frame = anim.map_or(0, |a| frame.min(a.frames.len().saturating_sub(1)));
        if let Some(c) = self.current.as_mut().filter(|c| c.key == key) {
            if let (Some(a), Some((t, shown))) = (anim, c.frames.as_mut())
                && *shown != frame
            {
                let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
                let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) };
                queue.write_texture(t.as_image_copy(), &a.frames[frame], layout, size);
                *shown = frame;
            }
            return;
        }
        let max = device.limits().max_texture_dimension_2d;
        if w == 0 || h == 0 || w > max || h > max || img.rgba.len() < (w * h * 4) as usize {
            return;
        }
        // an animation's frames are 8-bit sRGB: the GPU decodes them to linear as it samples
        let base = match anim {
            Some(a) => texture(device, queue, (w, h), wgpu::TextureFormat::Rgba8UnormSrgb, &a.frames[frame]),
            None => texture(device, queue, (w, h), wgpu::TextureFormat::Rgba16Float, bytemuck::cast_slice(&img.rgba)),
        };
        let view = base.create_view(&Default::default());
        let gain = img
            .gain
            .as_ref()
            .filter(|g| g.width > 0 && g.height > 0 && g.width <= max && g.height <= max && g.data.len() >= (g.width * g.height * g.channels) as usize)
            .map(|g| {
                let format = if g.channels == 1 { wgpu::TextureFormat::R8Unorm } else { wgpu::TextureFormat::Rgba8Unorm };
                texture(device, queue, (g.width, g.height), format, &g.data).create_view(&Default::default())
            });
        let gain_view = gain.as_ref().unwrap_or(&self.no_gain);
        let bind = |sampler: &wgpu::Sampler| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("hdrview"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                    wgpu::BindGroupEntry { binding: 2, resource: self.params.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(gain_view) },
                    // the gain map is always smooth (bilinear), like the decoders that apply it
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.linear) },
                ],
            })
        };
        let (bind_linear, bind_nearest) = (bind(&self.linear), bind(&self.nearest));
        self.current = Some(Current { key, frames: anim.map(|_| (base, frame)), bind_linear, bind_nearest });
    }
}

struct Callback {
    key: u64,
    image: Arc<HdrImage>,
    frame: usize,
    /// Rectangle shown, in the rotated image: min x, min y, max x, max y (0..1).
    uv: [f32; 4],
    rotation: u8,
    headroom: f32,
    sdr: bool,
    encode_srgb: bool,
    sampling: Sampling,
    texels_per_px: f32,
    as_sdr: bool,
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
            r.upload(device, queue, self.key, &self.image, self.frame);
            let h = if self.headroom.is_finite() { self.headroom.max(0.0) } else { 0.0 };
            let params = params(&self.image, h, self.sdr, self.encode_srgb, self.uv, self.rotation, self.sampling, self.texels_per_px, self.as_sdr);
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
        pass.set_bind_group(0, if self.sampling == Sampling::Nearest { &c.bind_nearest } else { &c.bind_linear }, &[]);
        pass.draw(0..6, 0..1);
    }
}

/// How the image's pixels become the screen's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sampling {
    Nearest,
    Linear,
    Bicubic,
    Lanczos,
}

/// The most texels across a filter covers; shrinking by more than that takes is left to
/// [`Sampling::Linear`], so that drawing stays quick.
const MAX_TAPS: f32 = 16.0;

impl Sampling {
    /// For `texels_per_px` texels to a screen pixel; `exact`: one is exactly the other.
    pub fn new(enlarge: Enlarge, shrink: Shrink, texels_per_px: f32, exact: bool) -> Sampling {
        let sampling = match (enlarge, shrink) {
            _ if exact => Sampling::Nearest,
            (_, Shrink::Bilinear) if texels_per_px > 1.0 => Sampling::Linear,
            (_, Shrink::Bicubic) if texels_per_px > 1.0 => Sampling::Bicubic,
            (_, Shrink::Lanczos) if texels_per_px > 1.0 => Sampling::Lanczos,
            (Enlarge::Auto, _) if texels_per_px < 0.5 => Sampling::Nearest,
            (Enlarge::Pixels, _) => Sampling::Nearest,
            (Enlarge::Auto | Enlarge::Bilinear, _) => Sampling::Linear,
            (Enlarge::Bicubic, _) => Sampling::Bicubic,
            (Enlarge::Lanczos, _) => Sampling::Lanczos,
        };
        if 2.0 * sampling.reach() * texels_per_px > MAX_TAPS { Sampling::Linear } else { sampling }
    }

    /// The quick stand-in for while the image is moved or zoomed.
    pub fn moving(self) -> Sampling {
        if self.reach() > 0.0 { Sampling::Linear } else { self }
    }

    /// How many texels the shader's filter reaches (0: a sampler does it).
    fn reach(self) -> f32 {
        match self {
            Sampling::Nearest | Sampling::Linear => 0.0,
            Sampling::Bicubic => 2.0,
            Sampling::Lanczos => 3.0,
        }
    }
}

/// The shader's uniforms for one draw (layout: the shader's `Params`).
#[allow(clippy::too_many_arguments)]
fn params(
    img: &HdrImage,
    headroom: f32,
    sdr: bool,
    encode_srgb: bool,
    uv: [f32; 4],
    rotation: u8,
    sampling: Sampling,
    texels_per_px: f32,
    as_sdr: bool,
) -> [f32; PARAMS_LEN] {
    let flag = |b: bool| if b { 1.0f32 } else { 0.0 };
    let v3 = |a: [f32; 3], w: f32| [a[0], a[1], a[2], w];
    let m = img.to_srgb;
    let unlift = img.to_sdr.filter(|_| as_sdr);
    let room = if unlift.is_some() { 0.0 } else { img.roll_off_room(if sdr { 1.0 } else { headroom }) };
    let (gmin, gmax, ginv, gob, goa, gain) = match &img.gain {
        Some(g) => {
            let mt = &g.meta;
            let inv = mt.gamma.map(|v| if v > 0.0 { 1.0 / v } else { 1.0 });
            (mt.min, mt.max, inv, mt.base_offset, mt.alternate_offset, [1.0, mt.base_headroom, mt.alternate_headroom, flag(g.channels == 1)])
        }
        None => ([0.0; 3], [0.0; 3], [1.0; 3], [0.0; 3], [0.0; 3], [0.0; 4]),
    };
    let rows = [
        [headroom, flag(sdr), flag(encode_srgb), f32::from(rotation % 4)],
        uv,
        v3(gmin, room),
        v3(gmax, sampling.reach()),
        v3(ginv, texels_per_px),
        v3(gob, flag(unlift.is_some())),
        v3(goa, unlift.map_or(0.0, |u| u.lift)),
        gain,
        v3(m[0], 0.0),
        v3(m[1], 0.0),
        v3(m[2], 0.0),
    ];
    let mut out = [0f32; PARAMS_LEN];
    for (o, r) in out.as_chunks_mut::<4>().0.iter_mut().zip(rows) {
        *o = r;
    }
    out
}

/// One image draw: which texture, which part of it, how.
pub struct Draw<'a> {
    /// Unique per decoded image: the texture is uploaded once per key.
    pub key: u64,
    pub image: &'a Arc<HdrImage>,
    /// The animation frame to show (0 for a still).
    pub frame: usize,
    /// Rectangle shown, in the image as rotated: min x, min y, max x, max y (0..1).
    pub uv: [f32; 4],
    /// Quarter turns clockwise to show the image rotated by.
    pub rotation: u8,
    /// Display headroom for the highlight roll-off (0 = unknown).
    pub headroom: f32,
    pub sampling: Sampling,
    /// Texels to a screen pixel.
    pub texels_per_px: f32,
    /// Show a RAW developed in HDR in SDR (if it can be: see `HdrImage::to_sdr`).
    pub as_sdr: bool,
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
        rs.renderer.write().callback_resources.insert(Resources::new(&rs.device, &rs.queue, format));
        let hdr = format == wgpu::TextureFormat::Rgba16Float;
        log::info!(
            "surface {format:?} on {:?}: {}",
            rs.adapter.get_info().backend,
            if hdr { "HDR (scRGB)" } else { "SDR" }
        );
        Some(Presenter { hdr, max_side: rs.device.limits().max_texture_dimension_2d, encode_srgb: !hdr && !format.is_srgb() })
    }

    /// One for an HDR surface that is never drawn to, for tests.
    #[cfg(test)]
    pub(crate) fn test_hdr() -> Presenter {
        Presenter { hdr: true, max_side: 8192, encode_srgb: false }
    }

    /// Draw `d` into `rect`.
    pub fn paint(&self, painter: &egui::Painter, rect: egui::Rect, d: Draw<'_>) {
        let cb = Callback {
            key: d.key,
            image: d.image.clone(),
            frame: d.frame,
            uv: d.uv,
            rotation: d.rotation,
            headroom: if self.hdr { d.headroom } else { 0.0 },
            sdr: !self.hdr,
            encode_srgb: self.encode_srgb,
            sampling: d.sampling,
            texels_per_px: d.texels_per_px,
            as_sdr: d.as_sdr,
        };
        painter.add(egui_wgpu::Callback::new_paint_callback(rect, cb));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{GainTexture, HdrKind};
    use lightcraft_codecs::gainmap::{GainImage, GainMapMeta};

    /// Render `img` offscreen (1 texel per pixel) and read back the scRGB values.
    fn render(img: &HdrImage, headroom: f32) -> Option<Vec<[f32; 3]>> {
        render_at(img, headroom, (img.width, img.height), 0, Sampling::Linear, false)
    }

    /// Render all of `img`, rotated, at `size` with `sampling`.
    fn render_at(img: &HdrImage, headroom: f32, size: (u32, u32), rotation: u8, sampling: Sampling, as_sdr: bool) -> Option<Vec<[f32; 3]>> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
        let format = wgpu::TextureFormat::Rgba16Float;
        let mut r = Resources::new(&device, &queue, format);
        r.upload(&device, &queue, 1, img, 0);
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let across = if rotation % 2 == 1 { size.1 } else { size.0 };
        let p = params(img, headroom, false, false, [0.0, 0.0, 1.0, 1.0], rotation, sampling, img.width as f32 / across as f32, as_sdr);
        queue.write_buffer(&r.params, 0, bytemuck::cast_slice(&p));
        let row = (size.0 * 8).next_multiple_of(256); // bytes_per_row alignment
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * size.1),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let view = target.create_view(&Default::default());
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&r.pipeline);
            let current = r.current.as_ref()?;
            pass.set_bind_group(0, if sampling == Sampling::Nearest { &current.bind_nearest } else { &current.bind_linear }, &[]);
            pass.draw(0..6, 0..1);
        }
        enc.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &readback, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None } },
            wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        );
        queue.submit([enc.finish()]);
        readback.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        let data = readback.slice(..).get_mapped_range().ok()?.to_vec();
        let mut out = Vec::new();
        for y in 0..size.1 as usize {
            for x in 0..size.0 as usize {
                let px: &[u16] = bytemuck::cast_slice(&data[y * row as usize + x * 8..][..8]);
                out.push([0, 1, 2].map(|c| half::f16::from_bits(px[c]).to_f32()));
            }
        }
        Some(out)
    }

    #[test]
    fn gpu_gain_map_matches_lightcraft_cpu() {
        let (w, h) = (3usize, 2usize);
        let base: Vec<[f32; 3]> = vec![[0.05, 0.2, 0.9], [0.5, 0.5, 0.5], [1.0, 0.8, 0.1], [0.0, 0.01, 0.3], [0.7, 0.2, 0.25], [0.95, 0.95, 0.95]];
        let codes = vec![0u8, 60, 128, 200, 255, 90];
        let meta = GainMapMeta { max: [2.5; 3], gamma: [1.3; 3], alternate_headroom: 2.0, ..Default::default() };
        let to_srgb = lightcraft_color::DISPLAY_P3.to_space(&lightcraft_color::SRGB).to_f32();
        let img = HdrImage {
            width: w as u32,
            height: h as u32,
            rgba: base.iter().flat_map(|p| [p[0], p[1], p[2], 1.0]).map(|v| half::f16::from_f32(v).to_bits()).collect(),
            gain: Some(GainTexture { width: w as u32, height: h as u32, channels: 1, data: codes.clone(), meta }),
            raw_preview: false,
            raw_mode: crate::decode::RawMode::Preview,
            to_sdr: None,
            animation: None,
            to_srgb,
            kind: HdrKind::GainMap { alternate: 4.0 },
            format: "jpg",
            source_width: w as u32,
            source_height: h as u32,
            peak: 1.0,
            decode_ms: 0.0,
            space: "Display P3",
            file: Default::default(),
        };
        let headroom = 2.0; // weight 0.5
        let Some(gpu) = render(&img, headroom) else {
            eprintln!("no GPU adapter: skipped");
            return;
        };
        // CPU reference: LightCraft's gain map maths on the f16-rounded base, then P3 → sRGB
        let mut cpu: Vec<[f32; 3]> = base.iter().map(|p| p.map(|v| half::f16::from_f32(v).to_f32())).collect();
        let gain = GainImage { width: w, height: h, channels: 1, data: codes };
        lightcraft_codecs::gainmap::apply(&mut cpu, w, h, &gain, &meta, crate::decode::gainmap::weight(&meta, headroom)).unwrap();
        for (i, (g, c)) in gpu.iter().zip(&cpu).enumerate() {
            let c = crate::decode::hdr_tf::mat_apply(&to_srgb, *c).map(|v| v.max(0.0));
            // the roll-off eases pixels whose brightest channel passes its start, scaling all
            // three alike (hue kept): compare those by their ratios, the rest exactly
            let m = c[0].max(c[1]).max(c[2]);
            if m < headroom - img.roll_off_room(headroom) {
                for k in 0..3 {
                    assert!((g[k] - c[k]).abs() <= 2e-3 + c[k] * 2e-3, "pixel {i} ch {k}: gpu {g:?} cpu {c:?}");
                }
            } else {
                let s = g[0].max(g[1]).max(g[2]) / m;
                assert!(s < 1.0 && (0..3).all(|k| (g[k] - c[k] * s).abs() <= 3e-3), "pixel {i}: gpu {g:?} cpu {c:?}");
            }
        }
        // and at headroom 1 (SDR) the shader shows the base alone (a mid grey: below the knee)
        let sdr = render(&img, 1.0).unwrap();
        let grey = crate::decode::hdr_tf::mat_apply(&to_srgb, img_base(&img, 1));
        assert!((0..3).all(|k| (sdr[1][k] - grey[k]).abs() < 2e-3), "{:?} vs {grey:?}", sdr[1]);
    }

    #[test]
    fn gpu_keeps_what_fits_and_rolls_off_what_does_not() {
        let sdr = HdrImage::test_row(HdrKind::Sdr, &[[1.0; 3], [0.9; 3]]);
        let Some(px) = render(&sdr, 1.0) else {
            eprintln!("no GPU adapter: skipped");
            return;
        };
        assert!((px[0][0] - 1.0).abs() < 1e-3 && (px[1][0] - 0.9).abs() < 1e-3, "SDR changed: {px:?}");
        let hdr = HdrImage::test_row(HdrKind::Pq, &[[4.0; 3], [3.0; 3], [0.5; 3]]);
        let fits = render(&hdr, 4.0).unwrap();
        assert!((fits[0][0] - 4.0).abs() < 4e-3 && (fits[1][0] - 3.0).abs() < 4e-3, "{fits:?}");
        let over = render(&hdr, 2.0).unwrap();
        assert!(over[0][0] <= 2.0 && over[0][0] > over[1][0] && over[1][0] > 1.6, "{over:?}");
        assert!((over[2][0] - 0.5).abs() < 1e-3, "{over:?}");
    }

    /// `w` × `h` pixels of `f(x, y)`.
    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> f32) -> HdrImage {
        let px: Vec<[f32; 3]> = (0..w * h).map(|i| [f(i % w, i / w); 3]).collect();
        let img = HdrImage::test_row(HdrKind::Linear, &px);
        HdrImage { width: w, height: h, source_width: w, source_height: h, ..img }
    }

    #[test]
    fn gpu_shows_hdr_raws_in_sdr_as_the_cpu_does() {
        let px: Vec<[f32; 3]> = (0..200).map(|i| i as f32 / 50.0).map(|v| [v, v * 0.6, v * 0.1]).collect();
        for lift in [1.0, 0.17, 0.0] {
            let to_sdr = crate::decode::ToSdr { lift };
            let img = HdrImage { to_sdr: Some(to_sdr), ..HdrImage::test_row(HdrKind::Raw, &px) };
            let Some(sdr) = render_at(&img, 3.0, (200, 1), 0, Sampling::Nearest, true) else {
                eprintln!("no GPU adapter: skipped");
                return;
            };
            for (got, c) in sdr.iter().zip(&px) {
                let want = to_sdr.apply(*c);
                assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < 2e-3), "{c:?} (lift {lift}): {got:?} for {want:?}");
                assert!(got.iter().all(|v| *v <= 1.001));
            }
            // and as it is, in HDR
            let hdr = render_at(&img, 8.0, (200, 1), 0, Sampling::Nearest, false).unwrap();
            assert!(hdr.iter().zip(&px).all(|(a, b)| (a[0] - b[0]).abs() < 4e-3));
        }
    }

    #[test]
    fn filters_are_picked_by_zoom() {
        let pick = |e, s, t| Sampling::new(e, s, t, false);
        assert_eq!(pick(Enlarge::Auto, Shrink::Lanczos, 0.6), Sampling::Linear);
        assert_eq!(pick(Enlarge::Auto, Shrink::Lanczos, 0.4), Sampling::Nearest);
        assert_eq!(pick(Enlarge::Lanczos, Shrink::Bilinear, 0.1), Sampling::Lanczos);
        assert_eq!(pick(Enlarge::Pixels, Shrink::Bicubic, 2.0), Sampling::Bicubic);
        // too many texels to a pixel
        assert_eq!(pick(Enlarge::Pixels, Shrink::Lanczos, 2.0), Sampling::Lanczos);
        assert_eq!(pick(Enlarge::Pixels, Shrink::Lanczos, 3.0), Sampling::Linear);
        for &e in Enlarge::ALL {
            for &s in Shrink::ALL {
                assert_eq!(Sampling::new(e, s, 1.0, true), Sampling::Nearest);
            }
        }
    }

    #[test]
    fn gpu_filters_keep_flat_colour_pixels_and_range() {
        let flat = image(8, 8, |_, _| 0.37);
        if render_at(&flat, 16.0, (8, 8), 0, Sampling::Nearest, false).is_none() {
            eprintln!("no GPU adapter: skipped");
            return;
        }
        // a small, very bright highlight on grey
        let spot = image(16, 16, |x, y| if (6..9).contains(&x) && (6..9).contains(&y) { 12.0 } else { 0.2 });
        for sampling in [Sampling::Linear, Sampling::Bicubic, Sampling::Lanczos] {
            for size in [(3, 3), (5, 7), (8, 8), (29, 31)] {
                let px = render_at(&flat, 16.0, size, 0, sampling, false).unwrap();
                assert!(px.iter().flatten().all(|v| (v - 0.37).abs() < 1e-3), "{sampling:?} {size:?}");
            }
            for size in [(8, 8), (16, 16), (50, 50)] {
                let px = render_at(&spot, 16.0, size, 0, sampling, false).unwrap();
                assert!(px.iter().flatten().all(|v| (0.199..=12.01).contains(v)), "{sampling:?} {size:?} has halos");
                // the corners stay the background's
                assert!((px[0][0] - 0.2).abs() < 1e-3 && (px[px.len() - 1][0] - 0.2).abs() < 1e-3);
            }
        }
        // bicubic and Lanczos are not just bilinear
        let edge = image(8, 1, |x, _| if x < 4 { 0.1 } else { 1.0 });
        let [linear, cubic, lanczos] = [Sampling::Linear, Sampling::Bicubic, Sampling::Lanczos].map(|s| render_at(&edge, 16.0, (64, 1), 0, s, false).unwrap());
        assert!(linear != cubic && cubic != lanczos);
    }

    #[test]
    fn gpu_filters_turn_with_the_image_and_keep_its_pixels() {
        let img = image(5, 3, |x, y| 0.1 + (x + 5 * y) as f32 * 0.05);
        let Some(plain) = render_at(&img, 16.0, (5, 3), 0, Sampling::Nearest, false) else {
            eprintln!("no GPU adapter: skipped");
            return;
        };
        for (i, p) in plain.iter().enumerate() {
            assert_eq!(p[0], half::f16::from_bits(img.rgba[i * 4]).to_f32(), "1:1 is exact");
        }
        for sampling in [Sampling::Nearest, Sampling::Linear, Sampling::Bicubic, Sampling::Lanczos] {
            for rotation in 0..4u8 {
                let (w, h) = if rotation % 2 == 1 { (3, 5) } else { (5, 3) };
                let px = render_at(&img, 16.0, (w, h), rotation, sampling, false).unwrap();
                for y in 0..h {
                    for x in 0..w {
                        let (sx, sy) = match rotation {
                            0 => (x, y),
                            1 => (y, 2 - x),
                            2 => (4 - x, 2 - y),
                            _ => (4 - y, x),
                        };
                        let (got, want) = (px[(y * w + x) as usize][0], plain[(sy * 5 + sx) as usize][0]);
                        assert!((got - want).abs() < 2e-3, "{sampling:?} turned {rotation}: {got} for {want}");
                    }
                }
            }
        }
    }

    /// `HDRVIEW_BENCH=1`: how long a 4K picture takes to draw with each filter (with setup).
    #[test]
    #[ignore]
    fn gpu_filter_times() {
        let img = image(7680, 4320, |x, y| ((x ^ y) & 255) as f32 / 255.0);
        for sampling in [Sampling::Linear, Sampling::Linear, Sampling::Bicubic, Sampling::Lanczos] {
            let t = std::time::Instant::now();
            let drawn = render_at(&img, 4.0, (3840, 2160), 0, sampling, false).is_some();
            println!("{sampling:?}: {:.0} ms (drawn: {drawn})", t.elapsed().as_secs_f64() * 1000.0);
        }
    }

    fn img_base(img: &HdrImage, i: usize) -> [f32; 3] {
        [0, 1, 2].map(|c| half::f16::from_bits(img.rgba[i * 4 + c]).to_f32())
    }
}
