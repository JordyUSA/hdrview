//! The `colr`/`nclx` colour description of a HEIF or AVIF file (ISO 23008-12 / ISO 14496-12),
//! read without parsing the container: enough to route PQ/HLG files to the HDR path.

use super::hdr_tf::Transfer;

/// H.273 code points from an `nclx` box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nclx {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

/// How far into the file to look: the item properties sit in the leading `meta` box.
const SCAN_LIMIT: usize = 1 << 20;

/// Every `nclx` colour box in the file's leading metadata.
pub fn all(bytes: &[u8]) -> Vec<Nclx> {
    let head = &bytes[..bytes.len().min(SCAN_LIMIT)];
    head.windows(8)
        .enumerate()
        .filter(|(_, w)| *w == b"colrnclx")
        .filter_map(|(i, _)| {
            let b = head.get(i + 8..i + 15)?;
            Some(Nclx {
                primaries: u16::from_be_bytes([b[0], b[1]]),
                transfer: u16::from_be_bytes([b[2], b[3]]),
                matrix: u16::from_be_bytes([b[4], b[5]]),
                full_range: b[6] & 0x80 != 0,
            })
        })
        .collect()
}

/// The HDR transfer (and its `nclx`) when the file describes a PQ or HLG image.
pub fn hdr(bytes: &[u8]) -> Option<(Transfer, Nclx)> {
    all(bytes).into_iter().find_map(|n| Transfer::from_h273(n.transfer).map(|t| (t, n)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_pq_bt2020_full_range() {
        let mut f = b"....ftypheic....ipco".to_vec();
        f.extend_from_slice(&[0, 0, 0, 19]);
        f.extend_from_slice(b"colrnclx");
        f.extend_from_slice(&[0, 9, 0, 16, 0, 9, 0x80]);
        let (t, n) = hdr(&f).unwrap();
        assert_eq!(t, Transfer::Pq);
        assert_eq!(n, Nclx { primaries: 9, transfer: 16, matrix: 9, full_range: true });
    }

    #[test]
    fn sdr_and_truncated_boxes_are_not_hdr() {
        let mut f = b"colrnclx".to_vec();
        f.extend_from_slice(&[0, 1, 0, 13, 0, 6, 0]);
        assert!(hdr(&f).is_none());
        assert!(hdr(b"colrnclx\0\x09").is_none());
    }
}
