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

/// Why a folder can't be browsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// It has no images the viewer opens.
    Empty,
    Missing,
    Unreadable(String),
}

impl Problem {
    fn from_io(e: &std::io::Error) -> Problem {
        match e.kind() {
            std::io::ErrorKind::NotFound => Problem::Missing,
            std::io::ErrorKind::PermissionDenied => Problem::Unreadable("permission denied".into()),
            _ => Problem::Unreadable(e.to_string()),
        }
    }

    /// What to tell the user about `path`.
    pub fn text(&self, path: &Path) -> String {
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        match self {
            Problem::Empty => format!("No supported photos in “{name}”"),
            Problem::Missing => format!("Can't find “{name}”"),
            Problem::Unreadable(why) => format!("Can't read “{name}”: {why}"),
        }
    }
}

/// [`list`], or what is wrong with the folder `arg`. (A file is always listed: the view says why
/// it can't be shown. A missing path is taken for a folder unless it is named like an image.)
pub fn open(arg: &Path) -> Result<(Vec<PathBuf>, usize), Problem> {
    match std::fs::metadata(arg) {
        Ok(m) if m.is_dir() => {
            std::fs::read_dir(arg).map_err(|e| Problem::from_io(&e))?;
        }
        Err(e) if !is_image(arg) => return Err(Problem::from_io(&e)),
        _ => {}
    }
    let (files, index) = list(arg);
    if files.is_empty() { Err(Problem::Empty) } else { Ok((files, index)) }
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

/// The files of a dropped `text/uri-list`, and whether it also had things that aren't files on
/// this computer.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn from_uri_list(list: &[u8]) -> (Vec<PathBuf>, bool) {
    use std::os::unix::ffi::OsStringExt;
    let mut others = false;
    let mut files = Vec::new();
    for line in list.split(|b| matches!(b, b'\n' | b'\r' | 0)).map(<[u8]>::trim_ascii).filter(|l| !l.is_empty() && l[0] != b'#') {
        let path = match line.split_at_checked(5) {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case(b"file:") => match rest.strip_prefix(b"//") {
                Some(rest) => rest.iter().position(|b| *b == b'/').map(|i| rest.split_at(i)).filter(|(host, _)| host.is_empty() || host.eq_ignore_ascii_case(b"localhost")).map(|(_, p)| p),
                None => Some(rest).filter(|p| p.starts_with(b"/")),
            },
            _ => None,
        };
        match path.and_then(percent_decoded) {
            Some(path) => files.push(PathBuf::from(std::ffi::OsString::from_vec(path))),
            None => others = true,
        }
    }
    (files, others)
}

/// `None` for a bad code, or one for a NUL.
#[cfg(all(unix, not(target_os = "macos")))]
fn percent_decoded(s: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s.iter();
    while let Some(&b) = rest.next() {
        let b = if b == b'%' {
            let mut digit = || rest.next().and_then(|d| char::from(*d).to_digit(16));
            (digit()? * 16 + digit()?) as u8
        } else {
            b
        };
        if b == 0 {
            return None;
        }
        out.push(b);
    }
    Some(out)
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

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn uri_lists_become_files() {
        use std::os::unix::ffi::OsStrExt;
        let list = b"# from Dolphin\r\nfile:///a%20b/%C3%A9.png\r\nfile://localhost/c.jpg\nFILE:/d.jpg\n\n";
        let (files, others) = from_uri_list(list);
        assert_eq!(files, ["/a b/\u{e9}.png", "/c.jpg", "/d.jpg"].map(PathBuf::from));
        assert!(!others);
        // not text, a plain `%` written as its code, and `#` in a name
        assert_eq!(from_uri_list(b"file:///%FF").0[0].as_os_str().as_bytes(), b"/\xff");
        assert_eq!(from_uri_list(b"file:///100%25/a%23b.png").0, [PathBuf::from("/100%/a#b.png")]);
        // not here, or not right
        for bad in ["https://example.com/a.png", "file://server/a.png", "smb://server/a.png", "file:a.png", "file:///%", "file:///%zz", "file:///a%00b", "file://"] {
            assert_eq!(from_uri_list(bad.as_bytes()), (vec![], true), "{bad}");
        }
        assert_eq!(from_uri_list(b""), (vec![], false));
    }

    #[test]
    fn folder_problems_are_told_apart() {
        let dir = std::env::temp_dir().join(format!("hdrview-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        assert_eq!(open(&dir), Err(Problem::Empty));
        assert_eq!(open(&dir.join("gone")), Err(Problem::Missing));
        // files are listed whatever they are
        assert_eq!(open(&dir.join("notes.txt")), Ok((vec![dir.join("notes.txt")], 0)));
        std::fs::write(dir.join("a.png"), "").unwrap();
        assert_eq!(open(&dir), Ok((vec![dir.join("a.png")], 0)));
        assert_eq!(open(&dir.join("gone.jpg")).unwrap().1, 0);
        std::fs::remove_dir_all(&dir).unwrap();
        let denied = Problem::from_io(&std::io::ErrorKind::PermissionDenied.into());
        assert_eq!(denied.text(Path::new("/x/Private")), "Can't read “Private”: permission denied");
        assert_eq!(Problem::Empty.text(Path::new("/")), "No supported photos in “/”");
    }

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
