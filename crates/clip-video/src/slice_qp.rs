//! Reads the quantiser that an H.264 encoder really used, from the picture headers.
//!
//! Encoders can accept a quality setting and then ignore it. The number in the stream is the only proof.

/// The fields of the parameter sets needed to reach the quantiser in a picture header.
#[derive(Debug, Default, Clone, Copy)]
struct Sequence {
    separate_planes: bool,
    frame_num_bits: u32,
    order_type: u32,
    order_bits: u32,
    order_always_zero: bool,
    frames_only: bool,
}

#[derive(Debug, Default, Clone, Copy)]
struct Picture {
    cabac: bool,
    order_present: bool,
    weighted: bool,
    redundant: bool,
    initial_qp: i32,
}

/// Follows one H.264 stream. The parameter sets must come first, as they do in any stream that can be played.
#[derive(Debug, Default)]
pub struct QpReader {
    sequence: Option<Sequence>,
    picture: Option<Picture>,
}

impl QpReader {
    /// Quantiser of the first slice, for a frame with start codes.
    pub fn frame(&mut self, data: &[u8]) -> Option<u32> {
        let mut at = start(data, 0)?;
        loop {
            // A picture header is far shorter than this, so the rest of the frame is not read.
            if let Some(qp) = self.unit(data.get(at..)?) {
                return Some(qp);
            }
            if matches!(data.get(at)? & 0x1F, 1..=5) {
                return None;
            }
            at = start(data, at)?;
        }
    }

    /// The same for one unit without start code. `None` if it is not a picture, or is of a kind not read here.
    pub fn unit(&mut self, unit: &[u8]) -> Option<u32> {
        let (&head, body) = unit.split_first()?;
        let kind = head & 0x1F;
        match kind {
            7 => self.sequence = sequence(&mut Bits::new(body)),
            8 => self.picture = picture(&mut Bits::new(body)),
            1 | 5 => return self.slice(&mut Bits::new(body), kind == 5, head & 0x60 != 0),
            _ => {}
        }
        None
    }

    fn slice(&self, b: &mut Bits, idr: bool, reference: bool) -> Option<u32> {
        let (s, p) = (self.sequence?, self.picture?);
        b.ue()?; // first macroblock
        let kind = b.ue()? % 5;
        let intra = kind == 2;
        if !intra && (kind != 0 || p.weighted) {
            // B-frames and weighted prediction are not used by our encoders.
            return None;
        }
        b.ue()?; // picture parameter set
        if s.separate_planes {
            b.bits(2)?;
        }
        b.bits(s.frame_num_bits)?;
        let field = !s.frames_only && b.flag()?;
        if field {
            b.flag()?;
        }
        if idr {
            b.ue()?;
        }
        if s.order_type == 0 {
            b.bits(s.order_bits)?;
            if p.order_present && !field {
                b.ue()?;
            }
        } else if s.order_type == 1 && !s.order_always_zero {
            b.ue()?;
            if p.order_present && !field {
                b.ue()?;
            }
        }
        if p.redundant {
            b.ue()?;
        }
        if !intra {
            if b.flag()? {
                b.ue()?; // number of references
            }
            if b.flag()? {
                // Order of the references: pairs until a 3.
                while b.ue()? != 3 {
                    b.ue()?;
                }
            }
        }
        if reference {
            if idr {
                b.bits(2)?;
            } else if b.flag()? {
                loop {
                    match b.ue()? {
                        0 => break,
                        3 => {
                            b.ue()?;
                            b.ue()?;
                        }
                        5 => {}
                        _ => {
                            b.ue()?;
                        }
                    }
                }
            }
        }
        if p.cabac && !intra {
            b.ue()?;
        }
        u32::try_from(p.initial_qp + b.se()?).ok().filter(|qp| *qp <= 51)
    }
}

fn sequence(b: &mut Bits) -> Option<Sequence> {
    let mut s = Sequence::default();
    let profile = b.bits(8)?;
    b.bits(16)?; // constraints and level
    b.ue()?;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        let chroma = b.ue()?;
        if chroma == 3 {
            s.separate_planes = b.flag()?;
        }
        b.ue()?;
        b.ue()?;
        b.flag()?;
        if b.flag()? {
            // Custom scaling lists would need a longer reader, and our encoders do not send them.
            return None;
        }
    }
    s.frame_num_bits = b.ue()? + 4;
    s.order_type = b.ue()?;
    if s.order_type == 0 {
        s.order_bits = b.ue()? + 4;
    } else if s.order_type == 1 {
        s.order_always_zero = b.flag()?;
        b.ue()?;
        b.ue()?;
        for _ in 0..b.ue()? {
            b.ue()?;
        }
    }
    b.ue()?; // references
    b.flag()?;
    b.ue()?; // width
    b.ue()?; // height
    s.frames_only = b.flag()?;
    Some(s)
}

fn picture(b: &mut Bits) -> Option<Picture> {
    b.ue()?;
    b.ue()?;
    let (cabac, order_present) = (b.flag()?, b.flag()?);
    if b.ue()? != 0 {
        return None; // slice groups
    }
    b.ue()?;
    b.ue()?;
    let weighted = b.flag()?;
    b.bits(2)?;
    let initial_qp = 26 + b.se()?;
    b.se()?;
    b.se()?;
    b.bits(2)?;
    Some(Picture { cabac, order_present, weighted, redundant: b.flag()?, initial_qp })
}

/// Position after the next start code.
fn start(data: &[u8], from: usize) -> Option<usize> {
    Some(from + data.get(from..)?.windows(3).position(|w| w == [0, 0, 1])? + 3)
}

/// Bits of a unit, without the bytes added so that it never looks like a start code.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    bit: u32,
    zeros: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0, bit: 0, zeros: 0 }
    }

    fn flag(&mut self) -> Option<bool> {
        if self.bit == 0 && self.zeros >= 2 && self.data.get(self.at) == Some(&3) {
            self.at += 1;
            self.zeros = 0;
        }
        let byte = *self.data.get(self.at)?;
        let value = byte >> (7 - self.bit) & 1 == 1;
        self.bit += 1;
        if self.bit == 8 {
            self.bit = 0;
            self.at += 1;
            self.zeros = if byte == 0 { self.zeros + 1 } else { 0 };
        }
        Some(value)
    }

    fn bits(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0u32, |v, _| Some(v << 1 | u32::from(self.flag()?)))
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        // At most 31 bits follow, so neither the shift nor the sum can overflow.
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }

    fn se(&mut self) -> Option<i32> {
        let v = i32::try_from(self.ue()?).ok()?;
        Some(if v % 2 == 1 { v / 2 + 1 } else { -(v / 2) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: &[u8] = &[
        0x67, 0x64, 0x00, 0x1e, 0xac, 0xb2, 0x01, 0x40, 0x5f, 0xf2, 0xe0, 0x22, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00,
        0x00, 0x03, 0x00, 0x78, 0x1e, 0x2c, 0x5c, 0x90,
    ];
    const PPS: &[u8] = &[0x68, 0xeb, 0x85, 0x2c, 0x8b];
    const KEY: &[u8] = &[0x65, 0x88, 0x84, 0x3f, 0xd4, 0x57, 0x6d, 0x7d, 0xda, 0x78];
    const DELTA: &[u8] = &[0x41, 0x9a, 0x39, 0xff, 0xb7, 0x7f, 0x5a, 0xb3, 0x69, 0x5f];

    /// The first frames of a stream made by x264 with `-qp 27`, which gives 24 to keyframes and 27 to the others.
    #[test]
    fn reads_the_quantiser_of_a_real_stream() {
        let mut reader = QpReader::default();
        assert_eq!(reader.frame(&[&[0, 0, 0, 1], DELTA].concat()), None);
        let mut first = Vec::new();
        for unit in [SPS, PPS, KEY] {
            first.extend([0, 0, 0, 1]);
            first.extend(unit);
        }
        assert_eq!(reader.frame(&first), Some(24));
        assert_eq!(reader.frame(&[&[0, 0, 1], DELTA].concat()), Some(27));
    }

    #[test]
    fn broken_data_does_not_panic() {
        let mut reader = QpReader::default();
        for unit in [SPS, PPS, KEY, DELTA] {
            for length in 0..=unit.len() {
                reader.unit(&unit[..length]);
                reader.frame(&[&[0, 0, 1], &unit[..length]].concat());
            }
        }
        for byte in 0..=255 {
            for fill in [0, 0x55, 0xFF] {
                reader.unit(&[byte, fill, fill, fill, fill, fill, fill, fill, fill, fill, fill, fill]);
            }
        }
    }
}
