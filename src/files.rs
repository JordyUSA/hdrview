//! The folder's image files, in natural order.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Extensions the viewer opens (lowercase).
pub const EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "tif", "tiff", "webp", "avif", "heic", "heif", "hif", "jxl", "gif", "bmp", "psd", "psb", "exr",
    "hdr", "pic", "dng", "cr2", "cr3", "nef", "nrw", "arw", "raf", "rw2", "pef", "srw", "orf", "3fr", "fff", "erf", "iiq",
];

/// Camera RAW extensions (lowercase).
const RAW_EXTENSIONS: &[&str] = &["dng", "cr2", "cr3", "nef", "nrw", "arw", "raf", "rw2", "pef", "srw", "orf", "3fr", "fff", "erf", "iiq"];

pub fn is_raw(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| RAW_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

pub fn is_image(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// The images to browse for `arg` (a file or a folder) and the index to start at.
pub fn list(arg: &Path) -> (Vec<PathBuf>, usize) {
    let (dir, start) = if arg.is_dir() { (arg.to_path_buf(), None) } else { (arg.parent().map(Path::to_path_buf).unwrap_or_default(), Some(arg)) };
    let dir = if dir.as_os_str().is_empty() { PathBuf::from(".") } else { dir };
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|rd| rd.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.is_file() && is_image(p)).collect())
        .unwrap_or_default();
    files.sort_by(|a, b| natural_cmp(&name(a), &name(b)));
    let index = match start {
        Some(s) => match files.iter().position(|f| same_file(f, s)) {
            Some(i) => i,
            None => {
                // opened a file with an unknown extension: show it anyway
                files.insert(0, s.to_path_buf());
                0
            }
        },
        None => 0,
    };
    (files, index)
}

fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// Compare with digit runs as numbers ("img2" < "img10").
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let da = a.iter().take_while(|c| c.is_ascii_digit()).count();
                let db = b.iter().take_while(|c| c.is_ascii_digit()).count();
                let (na, nb) = (trim_zeros(&a[..da]), trim_zeros(&b[..db]));
                let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb)).then_with(|| da.cmp(&db));
                if ord != Ordering::Equal {
                    return ord;
                }
                (a, b) = (&a[da..], &b[db..]);
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(y);
                }
                (a, b) = (&a[1..], &b[1..]);
            }
        }
    }
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let n = d.iter().take_while(|c| **c == b'0').count();
    &d[n.min(d.len().saturating_sub(1))..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["img10.jpg", "img2.jpg", "img1.jpg", "img02.jpg", "a.png", "img.jpg"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["a.png", "img.jpg", "img1.jpg", "img2.jpg", "img02.jpg", "img10.jpg"]);
    }

    #[test]
    fn extensions_are_case_insensitive() {
        assert!(is_image(Path::new("/x/IMG_1.HEIC")));
        assert!(is_image(Path::new("a b .avif")));
        assert!(!is_image(Path::new("notes.txt")));
    }
}
