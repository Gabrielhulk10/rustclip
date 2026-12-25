//! What the MP4 file needs to know about each video codec: the decoder configuration, and how samples are stored.
//!
//! The Annex B parser and the layout of `avcC` and `hvcC` are adapted from Rewind (`src/remuxer.rs`, GPL-3.0-only).

use clip_core::{Codec, Error, Result};

use super::bits::BitReader;
use super::boxes::mp4_box;

/// Header units (SPS, PPS, VPS or the AV1 sequence header) of one video track.
pub struct VideoHeader {
    codec: Codec,
    units: Vec<Vec<u8>>,
}

impl VideoHeader {
    pub fn new(codec: Codec, header: &[u8]) -> Self {
        let mut this = Self { codec, units: Vec::new() };
        this.add_missing(header);
        this
    }

    /// Takes from `data` the kinds of unit that are not known yet. Some encoders only send them with a keyframe.
    pub fn add_missing(&mut self, data: &[u8]) {
        let known: Vec<u8> = self.units.iter().map(|u| self.kind(u)).collect();
        let mut add = |unit: &[u8], kind: u8| {
            if !known.contains(&kind) && !self.units.iter().any(|u| u == unit) {
                self.units.push(unit.to_vec());
            }
        };
        if self.codec == Codec::Av1 {
            for obu in obus(data).flatten().filter(|o| o.kind == OBU_SEQUENCE) {
                add(&with_size_field(&obu), OBU_SEQUENCE);
            }
        } else {
            for nal in nals(data) {
                let kind = nal_kind(self.codec, nal);
                if required_kinds(self.codec).contains(&kind) {
                    add(nal, kind);
                }
            }
        }
    }

    fn kind(&self, unit: &[u8]) -> u8 {
        match self.codec {
            Codec::Av1 => OBU_SEQUENCE,
            codec => nal_kind(codec, unit),
        }
    }

    pub fn is_complete(&self) -> bool {
        required_kinds(self.codec).iter().all(|k| self.of_kind(*k).next().is_some())
    }

    fn of_kind(&self, kind: u8) -> impl Iterator<Item = &[u8]> {
        self.units.iter().filter(move |u| self.kind(u) == kind).map(Vec::as_slice)
    }

    /// The `avcC`, `hvcC` or `av1C` box, and the name of the sample entry that holds it.
    pub fn config(&self) -> Result<([u8; 4], Vec<u8>)> {
        let config = match self.codec {
            Codec::H264 => self.avcc().map(|b| (*b"avc1", b)),
            Codec::Hevc => self.hvcc().map(|b| (*b"hvc1", b)),
            Codec::Av1 => self.av1c().map(|b| (*b"av01", b)),
        };
        config.ok_or_else(|| Error::Other(format!("unreadable {:?} header", self.codec)))
    }

    fn avcc(&self) -> Option<Vec<u8>> {
        let sps = self.of_kind(7).next()?;
        let mut b = vec![1, *sps.get(1)?, *sps.get(2)?, *sps.get(3)?, 0xFF];
        put_units(&mut b, 0xE0, self.of_kind(7))?;
        put_units(&mut b, 0, self.of_kind(8))?;
        if matches!(sps[1], 100 | 110 | 122 | 144) {
            let rbsp = unescape(sps);
            let mut r = BitReader::new(&rbsp[4..]);
            r.ue()?;
            let chroma = r.ue()?;
            if chroma == 3 {
                r.bit()?;
            }
            let (luma_depth, chroma_depth) = (r.ue()?, r.ue()?);
            b.extend_from_slice(&[0xFC | chroma as u8, 0xF8 | luma_depth as u8, 0xF8 | chroma_depth as u8, 0]);
        }
        Some(mp4_box(b"avcC", &b))
    }

    fn hvcc(&self) -> Option<Vec<u8>> {
        let rbsp = unescape(self.of_kind(33).next()?);
        let first = *rbsp.get(2)?;
        let sub_layers = u32::from(first >> 1 & 7);
        let nested = first & 1;
        // Profile, compatibility flags, constraints and level, copied as they are.
        let general = rbsp.get(3..15)?;

        let mut r = BitReader::new(&rbsp[15..]);
        let mut present = Vec::new();
        for _ in 0..sub_layers {
            present.push((r.bit()?, r.bit()?));
        }
        if sub_layers > 0 {
            r.skip(2 * (8 - sub_layers))?;
        }
        for (profile, level) in present {
            r.skip(if profile { 88 } else { 0 } + if level { 8 } else { 0 })?;
        }
        r.ue()?;
        let chroma = r.ue()?;
        if chroma == 3 {
            r.bit()?;
        }
        r.ue()?;
        r.ue()?;
        if r.bit()? {
            for _ in 0..4 {
                r.ue()?;
            }
        }
        let (luma_depth, chroma_depth) = (r.ue()?, r.ue()?);

        let mut b = vec![1];
        b.extend_from_slice(general);
        b.extend_from_slice(&[0xF0, 0, 0xFC]);
        b.extend_from_slice(&[0xFC | chroma as u8, 0xF8 | luma_depth as u8, 0xF8 | chroma_depth as u8]);
        // Unknown frame rate, then 4-byte sample lengths.
        b.extend_from_slice(&[0, 0, (sub_layers as u8 + 1) << 3 | nested << 2 | 3]);
        b.push(3);
        for kind in [32, 33, 34] {
            b.extend_from_slice(&[0x80 | kind, 0]);
            put_units(&mut b, 0, self.of_kind(kind))?;
        }
        Some(mp4_box(b"hvcC", &b))
    }

    fn av1c(&self) -> Option<Vec<u8>> {
        let unit = self.units.first()?;
        let obu = obus(unit).next()??;
        let s = Av1Sequence::parse(obu.payload)?;
        let mut b = vec![
            0x81,
            s.profile << 5 | s.level,
            s.tier << 7
                | s.high_bitdepth << 6
                | s.twelve_bit << 5
                | s.monochrome << 4
                | s.subsampling_x << 3
                | s.subsampling_y << 2
                | s.sample_position,
            0,
        ];
        b.extend_from_slice(unit);
        Some(mp4_box(b"av1C", &b))
    }

    /// Turns an encoded frame into an MP4 sample: lengths in place of start codes, and no header units that the
    /// configuration already has. `emit` receives the pieces in order.
    pub fn sample<'a>(
        &self,
        data: &'a [u8],
        mut emit: impl FnMut(&[u8]) -> std::io::Result<()>,
    ) -> std::io::Result<u64> {
        let mut size = 0;
        let mut put = |piece: &[u8]| {
            size += piece.len() as u64;
            emit(piece)
        };
        if self.codec == Codec::Av1 {
            if obus(data).any(|o| o.is_none()) {
                put(data)?;
            } else {
                for obu in obus(data).flatten().filter(|o| o.kind != OBU_DELIMITER) {
                    put(obu.whole)?;
                }
            }
        } else {
            for nal in nals(data).filter(|n: &&'a [u8]| !self.units.iter().any(|u| u == n)) {
                put(&(nal.len() as u32).to_be_bytes())?;
                put(nal)?;
            }
        }
        Ok(size)
    }
}

/// A count of units (with `flags` in its upper bits), then each with its 16-bit length.
fn put_units<'a>(b: &mut Vec<u8>, flags: u8, units: impl Iterator<Item = &'a [u8]>) -> Option<()> {
    let count_at = b.len();
    b.push(flags);
    for u in units {
        b[count_at] += 1;
        b.extend_from_slice(&u16::try_from(u.len()).ok()?.to_be_bytes());
        b.extend_from_slice(u);
    }
    Some(())
}

fn required_kinds(codec: Codec) -> &'static [u8] {
    match codec {
        Codec::H264 => &[7, 8],
        Codec::Hevc => &[32, 33, 34],
        Codec::Av1 => &[OBU_SEQUENCE],
    }
}

fn nal_kind(codec: Codec, nal: &[u8]) -> u8 {
    match codec {
        Codec::H264 => nal[0] & 0x1F,
        _ => nal[0] >> 1 & 0x3F,
    }
}

/// Position just after the next `00 00 01`, and where that start code begins.
fn start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from + 2;
    while i < data.len() {
        match data[i] {
            0 => i += 1,
            1 if data[i - 1] == 0 && data[i - 2] == 0 => return Some((i - 2, i + 1)),
            _ => i += 3,
        }
    }
    None
}

/// NAL units of an Annex B stream, without start codes. Never empty ones.
fn nals(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut next = start_code(data, 0).map(|(_, body)| body);
    std::iter::from_fn(move || {
        let start = next?;
        let (end, following) = match start_code(data, start) {
            Some((end, body)) => (end, Some(body)),
            None => (data.len(), None),
        };
        next = following;
        Some(&data[start..end])
    })
    .map(|nal| {
        // Zeros before the next start code are padding.
        let len = nal.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
        &nal[..len]
    })
    .filter(|nal| !nal.is_empty())
}

/// Removes the bytes that keep start codes out of the payload.
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

const OBU_SEQUENCE: u8 = 1;
const OBU_DELIMITER: u8 = 2;

struct Obu<'a> {
    kind: u8,
    header: &'a [u8],
    payload: &'a [u8],
    whole: &'a [u8],
}

/// Units of an AV1 frame. Ends with `None` if the data is malformed.
fn obus(data: &[u8]) -> impl Iterator<Item = Option<Obu<'_>>> {
    let mut rest = data;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let obu = obu(rest);
        rest = obu.as_ref().map_or(&[], |o| &rest[o.whole.len()..]);
        Some(obu)
    })
}

fn obu(data: &[u8]) -> Option<Obu<'_>> {
    let first = *data.first()?;
    let header_len = if first & 4 != 0 { 2 } else { 1 };
    let (start, len) = if first & 2 != 0 {
        let (mut size, mut at, mut shift) = (0_u64, header_len, 0);
        loop {
            let b = *data.get(at)?;
            at += 1;
            size |= u64::from(b & 0x7F) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                break;
            }
            if shift > 28 {
                return None;
            }
        }
        (at, usize::try_from(size).ok()?)
    } else {
        (header_len, data.len().checked_sub(header_len)?)
    };
    let end = start.checked_add(len)?;
    Some(Obu {
        kind: first >> 3 & 15,
        header: data.get(..header_len)?,
        payload: data.get(start..end)?,
        whole: data.get(..end)?,
    })
}

/// The configuration box needs units that carry their own size.
fn with_size_field(obu: &Obu) -> Vec<u8> {
    let mut out = obu.header.to_vec();
    out[0] |= 2;
    let mut len = obu.payload.len();
    while len > 0x7F {
        out.push(len as u8 | 0x80);
        len >>= 7;
    }
    out.push(len as u8);
    out.extend_from_slice(obu.payload);
    out
}

#[derive(Default)]
struct Av1Sequence {
    profile: u8,
    level: u8,
    tier: u8,
    high_bitdepth: u8,
    twelve_bit: u8,
    monochrome: u8,
    subsampling_x: u8,
    subsampling_y: u8,
    sample_position: u8,
}

impl Av1Sequence {
    /// AV1 specification, section 5.5.
    fn parse(payload: &[u8]) -> Option<Self> {
        let mut s = Self::default();
        let mut r = BitReader::new(payload);
        s.profile = r.bits(3)? as u8;
        r.bit()?;
        let reduced = r.bit()?;
        if reduced {
            s.level = r.bits(5)? as u8;
        } else {
            let mut delay_bits = None;
            if r.bit()? {
                r.skip(64)?;
                if r.bit()? {
                    r.ue()?;
                }
                if r.bit()? {
                    delay_bits = Some(r.bits(5)? + 1);
                    r.skip(42)?;
                }
            }
            let display_delay = r.bit()?;
            for i in 0..=r.bits(5)? {
                r.skip(12)?;
                let level = r.bits(5)? as u8;
                let tier = if level > 7 { r.bits(1)? as u8 } else { 0 };
                if i == 0 {
                    (s.level, s.tier) = (level, tier);
                }
                if let Some(n) = delay_bits {
                    if r.bit()? {
                        r.skip(2 * n + 1)?;
                    }
                }
                if display_delay && r.bit()? {
                    r.skip(4)?;
                }
            }
        }
        let (width_bits, height_bits) = (r.bits(4)? + 1, r.bits(4)? + 1);
        r.skip(width_bits + height_bits)?;
        if !reduced && r.bit()? {
            r.skip(7)?;
        }
        r.skip(3)?;
        if !reduced {
            r.skip(4)?;
            let order_hint = r.bit()?;
            if order_hint {
                r.skip(2)?;
            }
            let screen_content = r.bit()? || r.bit()?;
            if screen_content && !r.bit()? {
                r.bit()?;
            }
            if order_hint {
                r.skip(3)?;
            }
        }
        r.skip(3)?;

        s.high_bitdepth = r.bits(1)? as u8;
        if s.profile == 2 && s.high_bitdepth == 1 {
            s.twelve_bit = r.bits(1)? as u8;
        }
        if s.profile != 1 {
            s.monochrome = r.bits(1)? as u8;
        }
        let color = if r.bit()? { (r.bits(8)?, r.bits(8)?, r.bits(8)?) } else { (2, 2, 2) };
        if s.monochrome == 1 {
            (s.subsampling_x, s.subsampling_y) = (1, 1);
        } else if color != (1, 13, 0) {
            r.bit()?;
            (s.subsampling_x, s.subsampling_y) = match (s.profile, s.twelve_bit) {
                (0, _) => (1, 1),
                (1, _) => (0, 0),
                (_, 0) => (1, 0),
                _ => {
                    let x = r.bits(1)? as u8;
                    (x, if x == 1 { r.bits(1)? as u8 } else { 0 })
                }
            };
            if (s.subsampling_x, s.subsampling_y) == (1, 1) {
                s.sample_position = r.bits(2)? as u8;
            }
        }
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_annex_b() {
        let data = [0, 0, 0, 1, 9, 5, 0, 0, 1, 7, 0, 0, 3, 1, 0, 0, 0, 1, 8, 0, 0, 0];
        let got: Vec<&[u8]> = nals(&data).collect();
        assert_eq!(got, [&[9, 5][..], &[7, 0, 0, 3, 1], &[8]]);
        assert_eq!(nals(&[1, 2, 3]).count(), 0);
        assert_eq!(nals(&[0, 0, 1]).count(), 0);
        assert_eq!(unescape(&[7, 0, 0, 3, 1, 0, 0, 3]), [7, 0, 0, 1, 0, 0]);
    }

    #[test]
    fn bad_headers_are_errors_and_not_panics() {
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            assert!(!VideoHeader::new(codec, &[]).is_complete());
            for len in 0..40 {
                for fill in [0x00, 0x42, 0x64, 0xFF] {
                    let mut data = Vec::new();
                    for start in [0x67, 0x68, 0x40, 0x42, 0x44, 0x0A] {
                        data.extend_from_slice(&[0, 0, 1, start]);
                        data.extend(std::iter::repeat_n(fill, len));
                    }
                    let _ = VideoHeader::new(codec, &data).config();
                    data.drain(..data.len() - len.min(data.len()));
                    let _ = VideoHeader::new(codec, &data).sample(&data, |_| Ok(()));
                }
            }
        }
    }
}
