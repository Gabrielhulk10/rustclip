//! Just enough parsing to find keyframes and parameter sets.
//!
//! Adapted from Rewind, `src/capture.rs`. Unlike the original it stops at the first picture data instead of
//! reading every byte of every frame.

use clip_core::Codec;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct FrameInfo {
    /// A frame that can be decoded without any earlier one.
    pub keyframe: bool,
    /// Parameter sets with their start codes (H.264, HEVC) or the sequence header OBU (AV1).
    pub header: Vec<u8>,
}

/// `clean_point` is what the encoder said about the frame. It is only trusted for AV1: some H.264 encoders also set
/// it on intra frames that later frames can look past.
pub fn inspect(data: &[u8], codec: Codec, clean_point: bool) -> FrameInfo {
    match codec {
        Codec::Av1 => {
            let header = av1_sequence_header(data);
            FrameInfo { keyframe: clean_point || !header.is_empty(), header }
        }
        _ => inspect_annex_b(data, codec),
    }
}

fn inspect_annex_b(data: &[u8], codec: Codec) -> FrameInfo {
    let mut info = FrameInfo::default();
    let mut next = start_code(data, 0);
    while let Some((begin, payload)) = next {
        let Some(&first) = data.get(payload) else {
            break;
        };
        let (parameter_set, picture, keyframe) = if codec == Codec::Hevc {
            let t = (first >> 1) & 0x3F;
            ((32..=34).contains(&t), t < 32, (16..=21).contains(&t))
        } else {
            let t = first & 0x1F;
            (matches!(t, 7 | 8), (1..=5).contains(&t), t == 5)
        };
        if picture {
            info.keyframe = keyframe;
            break;
        }
        next = start_code(data, payload);
        if parameter_set {
            let end = next.map_or(data.len(), |(b, _)| b);
            info.header.extend_from_slice(&data[begin..end]);
        }
    }
    info
}

/// Position of the next start code and of the byte after it.
fn start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let at = from + data.get(from..)?.windows(3).position(|w| w == [0, 0, 1])?;
    let begin = if at > from && data[at - 1] == 0 { at - 1 } else { at };
    Some((begin, at + 3))
}

fn av1_sequence_header(data: &[u8]) -> Vec<u8> {
    let mut at = 0;
    while let Some(&head) = data.get(at) {
        let (extension, has_size) = (head & 0x04 != 0, head & 0x02 != 0);
        let size_at = at + 1 + usize::from(extension);
        let end = if has_size {
            let Some((size, bytes)) = leb128(data.get(size_at..).unwrap_or(&[])) else {
                break;
            };
            size_at.saturating_add(bytes).saturating_add(size)
        } else {
            data.len()
        };
        let Some(obu) = data.get(at..end).filter(|o| !o.is_empty()) else {
            break;
        };
        if (head >> 3) & 0x0F == 1 {
            return obu.to_vec();
        }
        at = end;
    }
    Vec::new()
}

/// Value and number of bytes read.
fn leb128(data: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0u64;
    for (i, b) in data.iter().take(8).enumerate() {
        value |= u64::from(b & 0x7F) << (7 * i);
        if b & 0x80 == 0 {
            return Some((usize::try_from(value).ok()?, i + 1));
        }
    }
    None
}

/// The header an encoder declares before the first frame. For AV1 it can be wrapped in an `av1C` record.
pub fn declared_header(blob: &[u8], codec: Codec) -> Vec<u8> {
    match codec {
        Codec::Av1 if blob.first() == Some(&0x81) => av1_sequence_header(blob.get(4..).unwrap_or(&[])),
        Codec::Av1 => av1_sequence_header(blob),
        _ => inspect_annex_b(blob, codec).header,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h264_keyframe_with_parameter_sets() {
        // Access unit delimiter, SPS, PPS, SEI, IDR.
        let data = [0, 0, 0, 1, 9, 0x10, 0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 1, 6, 9, 0, 0, 1, 0x65, 7, 7];
        let info = inspect(&data, Codec::H264, false);
        assert!(info.keyframe);
        assert_eq!(info.header, [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3]);
    }

    #[test]
    fn h264_intra_frame_that_is_not_idr_is_not_a_keyframe() {
        let info = inspect(&[0, 0, 0, 1, 0x41, 7, 7], Codec::H264, true);
        assert_eq!(info, FrameInfo::default());
    }

    #[test]
    fn hevc_frames() {
        let key = [0, 0, 0, 1, 0x40, 1, 5, 0, 0, 0, 1, 0x42, 1, 6, 0, 0, 0, 1, 0x44, 1, 7, 0, 0, 0, 1, 0x26, 1, 8];
        let info = inspect(&key, Codec::Hevc, false);
        assert!(info.keyframe);
        assert_eq!(info.header, key[..21]);
        assert!(!inspect(&[0, 0, 0, 1, 0x02, 1, 8], Codec::Hevc, false).keyframe);
    }

    #[test]
    fn av1_frames() {
        // Temporal delimiter, sequence header, frame.
        let key = [0x12, 0x00, 0x0A, 0x02, 0xAA, 0xBB, 0x32, 0x01, 0xCC];
        let info = inspect(&key, Codec::Av1, false);
        assert!(info.keyframe);
        assert_eq!(info.header, [0x0A, 0x02, 0xAA, 0xBB]);
        assert!(!inspect(&[0x12, 0x00, 0x32, 0x01, 0xCC], Codec::Av1, false).keyframe);
    }

    #[test]
    fn av1c_record_is_unwrapped() {
        let blob = [0x81, 0x08, 0x0C, 0x00, 0x0A, 0x01, 0xAA];
        assert_eq!(declared_header(&blob, Codec::Av1), [0x0A, 0x01, 0xAA]);
    }

    #[test]
    fn broken_data_does_not_panic() {
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            for data in [&[][..], &[0, 0, 1], &[0, 0, 0, 1], &[0x0A, 0xFF], &[0x0A, 0x7F, 1], &[0x0E], &[0xFF; 12]] {
                inspect(data, codec, false);
                declared_header(data, codec);
            }
        }
    }
}
