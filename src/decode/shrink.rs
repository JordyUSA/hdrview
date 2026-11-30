//! Shrinking images: what `resample::fit` does, to the bit, sooner. That makes the whole image as
//! narrow first (about 95 MB of rows for a 16 MP photo), then goes through it all again for the
//! height. Here each band of rows of the result is made at once, from the few narrowed rows it
//! needs, which stay in the processor's cache.

use lightcraft_raster::Image;
use lightcraft_raster::resample::{self, Filter, Pixel};
use rayon::prelude::*;

/// Rows of the result made together. (The rows shared with the next band are narrowed twice.)
const BAND: usize = 64;

/// Fit `img` within `max_w` × `max_h`, keeping its shape; it is never enlarged.
pub fn fit<T: Pixel>(img: &Image<T>, max_w: usize, max_h: usize, filter: Filter) -> Image<T> {
    let s = (max_w as f64 / img.width as f64).min(max_h as f64 / img.height as f64).min(1.0);
    let side = |v: usize| ((v as f64 * s).round() as usize).max(1);
    let (w, h) = (side(img.width), side(img.height));
    if (w, h) == (img.width, img.height) {
        return img.clone();
    }
    let (across, down) = (resample::weights(img.width, w, filter), resample::weights(img.height, h, filter));
    // the narrowed rows one row of the result needs
    let held = down.iter().map(|(_, taps)| taps.len()).max().unwrap_or(1).max(1);
    let mut out = Image::<T>::new(w, h);
    out.data.par_chunks_mut(w * BAND).zip(down.par_chunks(BAND)).for_each(|(rows, down)| {
        let mut narrow = vec![T::zero(); w * held];
        // (row `y` of the image is kept at `y % held`)
        let mut next = down.first().map_or(0, |(first, _)| *first);
        for (row, (first, taps)) in rows.chunks_exact_mut(w).zip(down) {
            for y in next.max(*first)..first + taps.len() {
                let src = img.row(y);
                for (o, (lo, taps)) in narrow[y % held * w..][..w].iter_mut().zip(&across) {
                    *o = src[*lo..][..taps.len()].iter().zip(taps).fold(T::zero(), |sum, (s, weight)| sum.madd(*s, *weight));
                }
            }
            next = next.max(first + taps.len());
            for (k, weight) in taps.iter().enumerate() {
                for (o, s) in row.iter_mut().zip(&narrow[(first + k) % held * w..][..w]) {
                    *o = o.madd(*s, *weight);
                }
            }
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noise, with some very bright and some negative values.
    fn noise(i: usize) -> f32 {
        let v = (i as u32).wrapping_mul(2_654_435_761).rotate_left(13).wrapping_mul(3_266_489_917);
        (v >> 8) as f32 / (1 << 24) as f32 * if v & 31 == 0 { 40.0 } else { 1.0 } - 0.02
    }

    #[test]
    fn is_the_librarys_to_the_bit() {
        let sizes = [(1, 1), (7, 300), (300, 7), (459, 345), (640, 1000)];
        let boxes = [(1, 1), (5, 5), (64, 64), (99, 1000), (240, 180), (458, 344), (5000, 65), (5000, 5000)];
        for (w, h) in sizes {
            let rgb = Image::<[f32; 3]>::from_fn(w, h, |x, y| [0, 1, 2].map(|c| noise((y * w + x) * 3 + c)));
            let rgba = Image::<[f32; 4]>::from_fn(w, h, |x, y| [0, 1, 2, 3].map(|c| noise((y * w + x) * 4 + c)));
            let plane = Image::<f32>::from_fn(w, h, |x, y| noise(y * w + x));
            for (bw, bh) in boxes {
                for filter in [Filter::Box, Filter::Bilinear, Filter::Mitchell, Filter::Lanczos3] {
                    let what = format!("{w}x{h} into {bw}x{bh}, {filter:?}");
                    let (a, b) = (fit(&rgb, bw, bh, filter), resample::fit(&rgb, bw, bh, filter));
                    assert_eq!((a.width, a.height), (b.width, b.height), "{what}");
                    assert!(a.data.as_flattened().iter().zip(b.data.as_flattened()).all(|(a, b)| a.to_bits() == b.to_bits()), "{what}");
                    let (a, b) = (fit(&rgba, bw, bh, filter), resample::fit(&rgba, bw, bh, filter));
                    assert!(a.data.as_flattened().iter().zip(b.data.as_flattened()).all(|(a, b)| a.to_bits() == b.to_bits()), "{what}");
                    let (a, b) = (fit(&plane, bw, bh, filter), resample::fit(&plane, bw, bh, filter));
                    assert!(a.data.iter().zip(&b.data).all(|(a, b)| a.to_bits() == b.to_bits()), "{what}");
                }
            }
        }
    }

    /// How long both take for a 16 MP and a 6 MP photo at screen size.
    #[test]
    #[ignore]
    fn times() {
        for (w, h, bw, bh) in [(4592, 3448, 2880, 1800), (3016, 2016, 2880, 1800)] {
            let img = Image::<[f32; 3]>::from_fn(w, h, |x, y| [noise(y * w + x); 3]);
            let time = |f: &dyn Fn() -> Image<[f32; 3]>| {
                let mut t: Vec<f64> = (0..9)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        drop(std::hint::black_box(f()));
                        t.elapsed().as_secs_f64() * 1000.0
                    })
                    .collect();
                t.sort_by(f64::total_cmp);
                t[4]
            };
            let (old, new) = (time(&|| resample::fit(&img, bw, bh, Filter::Mitchell)), time(&|| fit(&img, bw, bh, Filter::Mitchell)));
            println!("SHRINK {w}x{h}: library {old:.0} ms, this {new:.0} ms (medians of 9)");
        }
    }
}
