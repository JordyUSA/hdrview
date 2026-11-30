//! AVIF through the system libdav1d: container via avif-parse, YUV → RGB here, then the shared
//! PQ/HLG path for HDR files and the sRGB curve for SDR ones.

use lightcraft_color::transfer::srgb_to_linear;
use lightcraft_raster::{Plane as Alpha, Rgb32f, par_rows};

use super::hdr_tf::{self, Transfer};
use super::{DecodeTarget, HdrKind, Linear, nclx};

pub(crate) fn decode(bytes: &[u8], _target: &DecodeTarget) -> Result<Linear, String> {
    let avif = avif_parse::read_avif(&mut &bytes[..]).map_err(|e| format!("AVIF container: {e}"))?;
    let pic = decode_av1(avif.primary_item.to_vec())?;
    let (w, h) = (pic.width() as usize, pic.height() as usize);

    // colour: the container's `nclx` wins over the AV1 sequence header
    let container = nclx::all(bytes).into_iter().next();
    let (prim, tc, mc, full) = match container {
        Some(n) => (n.primaries, n.transfer, n.matrix, n.full_range),
        None => (
            pic.color_primaries() as u16,
            pic.transfer_characteristic() as u16,
            pic.matrix_coefficients() as u16,
            pic.color_range() == dav1d::pixel::YUVRange::Full,
        ),
    };
    let tf = Transfer::from_h273(tc);
    let space = match prim {
        2 => lightcraft_color::SRGB, // unspecified: sRGB
        p => hdr_tf::primaries_from_h273(p),
    };

    let rgb = yuv_to_rgb(&pic, mc, full)?; // 0..1 signal
    let lut = hdr_tf::pq_lut16();
    let luma = hdr_tf::luma(&space);
    let mut image = Rgb32f::new(w, h);
    par_rows(&mut image.data, w, |y, out| {
        for (o, s) in out.iter_mut().zip(&rgb[y * w..][..w]) {
            *o = match tf {
                Some(Transfer::Pq) => s.map(|v| lut[(v.clamp(0.0, 1.0) * 65535.0 + 0.5) as usize]),
                Some(Transfer::Hlg) => hdr_tf::hlg_to_scrgb(*s, luma),
                None if tc == 8 => *s, // linear
                None => s.map(srgb_to_linear),
            };
        }
    });

    let alpha = match avif.alpha_item {
        Some(a) => Some(alpha_plane(&decode_av1(a.to_vec())?, w, h)?),
        None => None,
    };
    if avif.premultiplied_alpha && let Some(a) = &alpha {
        for (p, av) in image.data.iter_mut().zip(&a.data) {
            if *av > 0.0 {
                *p = p.map(|c| c / av);
            }
        }
    }
    Ok(Linear {
        image,
        alpha,
        to_srgb: hdr_tf::to_srgb_matrix(&space),
        orientation: 1,
        kind: match tf {
            Some(Transfer::Pq) => HdrKind::Pq,
            Some(Transfer::Hlg) => HdrKind::Hlg,
            None => HdrKind::Sdr,
        },
        format: "avif",
        source: (w as u32, h as u32),
        gain: None,
        raw_preview: false,
        to_sdr: None,
        animation: None,
    })
}

/// Decode one AV1 still picture.
fn decode_av1(data: Vec<u8>) -> Result<dav1d::Picture, String> {
    let mut settings = dav1d::Settings::new();
    settings.set_n_threads(0); // dav1d picks (all cores)
    settings.set_max_frame_delay(1);
    let mut dec = dav1d::Decoder::with_settings(&settings).map_err(|e| format!("dav1d: {e}"))?;
    match dec.send_data(data, None, None, None) {
        Ok(()) | Err(dav1d::Error::Again) => {}
        Err(e) => return Err(format!("dav1d: {e}")),
    }
    for _ in 0..10_000 {
        match dec.get_picture() {
            Ok(p) => return Ok(p),
            Err(e) if e.is_again() => match dec.send_pending_data() {
                Ok(()) | Err(dav1d::Error::Again) => std::thread::yield_now(),
                Err(e) => return Err(format!("dav1d: {e}")),
            },
            Err(e) => return Err(format!("dav1d: {e}")),
        }
    }
    Err("dav1d returned no picture".into())
}

/// One plane's samples as 0..1 (8-bit, or 10/12-bit stored as little-endian u16).
struct PlaneView {
    plane: dav1d::Plane,
    stride: usize,
    wide: bool,
    max: f32,
}

impl PlaneView {
    fn new(pic: &dav1d::Picture, comp: dav1d::PlanarImageComponent) -> PlaneView {
        let bd = pic.bit_depth();
        PlaneView { plane: pic.plane(comp), stride: pic.stride(comp) as usize, wide: bd > 8, max: ((1u32 << bd) - 1) as f32 }
    }

    #[inline]
    fn at(&self, x: usize, y: usize) -> f32 {
        let d: &[u8] = &self.plane;
        let i = y * self.stride;
        let v = if self.wide { u16::from_le_bytes([d[i + x * 2], d[i + x * 2 + 1]]) } else { u16::from(d[i + x]) };
        f32::from(v) / self.max
    }
}

/// YUV (any subsampling, H.273 matrix `mc`) to non-linear RGB 0..1.
fn yuv_to_rgb(pic: &dav1d::Picture, mc: u16, full: bool) -> Result<Vec<[f32; 3]>, String> {
    use dav1d::{PixelLayout, PlanarImageComponent as C};
    let (w, h) = (pic.width() as usize, pic.height() as usize);
    let layout = pic.pixel_layout();
    let (sx, sy) = match layout {
        PixelLayout::I400 | PixelLayout::I444 => (0, 0),
        PixelLayout::I422 => (1, 0),
        PixelLayout::I420 => (1, 1),
    };
    let yp = PlaneView::new(pic, C::Y);
    let chroma = (layout != PixelLayout::I400).then(|| (PlaneView::new(pic, C::U), PlaneView::new(pic, C::V)));
    let (kr, kb) = match mc {
        1 => (0.2126, 0.0722),
        5 | 6 => (0.299, 0.114),
        9 | 10 => (0.2627, 0.0593),
        0 => (0.0, 0.0), // identity (GBR)
        _ => (0.299, 0.114),
    };
    let kg = 1.0 - kr - kb;
    let (y_off, y_scale, c_scale) = if full { (0.0, 1.0, 1.0) } else { (16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0) };
    let (cw, ch) = ((w + sx) >> sx, (h + sy) >> sy);
    let mut out = vec![[0f32; 3]; w * h];
    par_rows(&mut out, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let yy = (yp.at(x, y) - y_off) * y_scale;
            let Some((u, v)) = &chroma else {
                *o = [yy; 3];
                continue;
            };
            // bilinear chroma, centre-sited
            let (fx, fy) = (((x as f32 + 0.5) / (1 << sx) as f32 - 0.5).clamp(0.0, (cw - 1) as f32), ((y as f32 + 0.5) / (1 << sy) as f32 - 0.5).clamp(0.0, (ch - 1) as f32));
            let (x0, y0) = (fx as usize, fy as usize);
            let (x1, y1) = ((x0 + 1).min(cw - 1), (y0 + 1).min(ch - 1));
            let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
            let bil = |p: &PlaneView| {
                let a = p.at(x0, y0) + (p.at(x1, y0) - p.at(x0, y0)) * tx;
                let b = p.at(x0, y1) + (p.at(x1, y1) - p.at(x0, y1)) * tx;
                a + (b - a) * ty
            };
            let (cb, cr) = ((bil(u) - 0.5) * c_scale, (bil(v) - 0.5) * c_scale);
            *o = if mc == 0 {
                [cr / c_scale + 0.5, yy, cb / c_scale + 0.5] // GBR: Y=G, U=B, V=R
            } else {
                let r = yy + 2.0 * (1.0 - kr) * cr;
                let b = yy + 2.0 * (1.0 - kb) * cb;
                let g = (yy - kr * r - kb * b) / kg;
                [r, g, b]
            };
        }
    });
    Ok(out)
}

/// The alpha item's luma plane as 0..1, resized to the colour image if needed.
fn alpha_plane(pic: &dav1d::Picture, w: usize, h: usize) -> Result<Alpha, String> {
    let p = PlaneView::new(pic, dav1d::PlanarImageComponent::Y);
    let (aw, ah) = (pic.width() as usize, pic.height() as usize);
    let mut a = Alpha::new(w, h);
    for y in 0..h {
        for x in 0..w {
            a.data[y * w + x] = p.at(x * aw / w, y * ah / h);
        }
    }
    Ok(a)
}
