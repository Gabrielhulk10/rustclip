//! Checks that a file is a clip like ours before anything opens it, reading only its
//! structure: a friend's PC can be infected, or changed to send something else.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

const MAX_MOOV: u64 = 64 * 1024 * 1024;

/// Looks at a whole file. `Ok(None)`: not a clip.
pub fn check(file: &mut File) -> io::Result<Option<Info>> {
    let size = file.metadata()?.len();
    let (mut at, mut boxes, mut data, mut info) = (0, 0, false, None);
    while at < size {
        let left = size - at;
        if left < 8 || boxes == 64 {
            return Ok(None);
        }
        let mut start = vec![0; left.min(16) as usize];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut start)?;
        let Some(h) = header(&start) else { return Ok(None) };
        let length = if h.size == 0 { left } else { h.size };
        if length > left || (boxes == 0 && h.kind != *b"ftyp") {
            return Ok(None);
        }
        match &h.kind {
            b"moov" => {
                let body = length - h.header;
                if info.is_some() || body == 0 || body > MAX_MOOV {
                    return Ok(None);
                }
                let mut moov = vec![0; body as usize];
                file.seek(SeekFrom::Start(at + h.header))?;
                file.read_exact(&mut moov)?;
                info = inspect(&moov);
                if info.is_none() {
                    return Ok(None);
                }
            }
            b"mdat" => data = true,
            _ => {}
        }
        at += length;
        boxes += 1;
    }
    Ok(info.filter(|_| data))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
}

struct Header {
    kind: [u8; 4],
    header: u64,
    /// Whole box, header included. Zero means "until the end of the file".
    size: u64,
}

/// Reads a box header. 16 bytes are always enough.
fn header(b: &[u8]) -> Option<Header> {
    let size = u64::from(be32(b, 0)?);
    let kind = b.get(4..8)?.try_into().ok()?;
    let (header, size) = if size == 1 { (16, be64(b, 8)?) } else { (8, size) };
    (size == 0 || size >= header).then_some(Header { kind, header, size })
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

/// Direct children of a box. `None` if any size does not add up.
fn children(mut b: &[u8]) -> Option<Vec<([u8; 4], &[u8])>> {
    let mut found = Vec::new();
    while !b.is_empty() {
        let h = header(b)?;
        let size = if h.size == 0 { b.len() } else { usize::try_from(h.size).ok()? };
        found.push((h.kind, b.get(h.header as usize..size)?));
        b = &b[size..];
        if found.len() > 1000 {
            return None;
        }
    }
    Some(found)
}

fn child<'a>(b: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    children(b)?.into_iter().find(|c| c.0 == *kind).map(|c| c.1)
}

/// `moov` is the content of that box. One video track in a known format, known
/// audio only, and no track that points to a file or address elsewhere.
fn inspect(moov: &[u8]) -> Option<Info> {
    let boxes = children(moov)?;
    let mvhd = boxes.iter().find(|b| b.0 == *b"mvhd")?.1;
    let (scale, length) = match mvhd.first()? {
        0 => (be32(mvhd, 12)?, u64::from(be32(mvhd, 16)?)),
        1 => (be32(mvhd, 20)?, be64(mvhd, 24)?),
        _ => return None,
    };
    let duration_ms = length.checked_mul(1000)?.checked_div(u64::from(scale))?;

    let mut size = None;
    let tracks: Vec<_> = boxes.iter().filter(|b| b.0 == *b"trak").collect();
    if tracks.len() > 16 {
        return None;
    }
    for (_, trak) in tracks {
        let mdia = child(trak, b"mdia")?;
        let kind = child(mdia, b"hdlr")?.get(8..12)?;
        let minf = child(mdia, b"minf")?;

        let dref = child(child(minf, b"dinf")?, b"dref")?;
        let sources = children(dref.get(8..)?)?;
        // Flag 1: "the data is in this same file".
        if sources.is_empty() || !sources.iter().all(|(k, b)| k == b"url " && be32(b, 0) == Some(1)) {
            return None;
        }

        let stsd = child(child(minf, b"stbl")?, b"stsd")?;
        let formats = children(stsd.get(8..)?)?;
        let allowed: &[&[u8; 4]] = match kind {
            b"vide" => &[b"avc1", b"avc3", b"hvc1", b"hev1", b"av01"],
            b"soun" => &[b"mp4a", b"Opus"],
            _ => return None,
        };
        if formats.is_empty() || !formats.iter().all(|f| allowed.contains(&&f.0)) {
            return None;
        }
        if kind == b"vide" {
            let tkhd = child(trak, b"tkhd")?;
            let at = tkhd.len().checked_sub(8)?;
            let (w, h) = (be32(tkhd, at)? >> 16, be32(tkhd, at + 4)? >> 16);
            if size.is_some() || !(16..=8192).contains(&w) || !(16..=8192).contains(&h) {
                return None;
            }
            size = Some((w, h));
        }
    }
    let (width, height) = size?;
    (duration_ms > 0).then_some(Info { duration_ms, width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp4_box(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
        let body = parts.concat();
        let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend(kind);
        b.extend(body);
        b
    }

    fn track(kind: &[u8; 4], format: &[u8; 4], url_flags: u8) -> Vec<u8> {
        let mut tkhd = vec![0u8; 76];
        tkhd.extend((1920u32 << 16).to_be_bytes());
        tkhd.extend((1080u32 << 16).to_be_bytes());
        let url = mp4_box(b"url ", &[&[0, 0, 0, url_flags], b"http://evil.example/\0"]);
        let count = [0, 0, 0, 0, 0, 0, 0, 1];
        mp4_box(
            b"trak",
            &[
                &mp4_box(b"tkhd", &[&tkhd]),
                &mp4_box(
                    b"mdia",
                    &[
                        &mp4_box(b"hdlr", &[&[0; 8], kind, &[0; 12]]),
                        &mp4_box(
                            b"minf",
                            &[
                                &mp4_box(b"dinf", &[&mp4_box(b"dref", &[&count, &url])]),
                                &mp4_box(b"stbl", &[&mp4_box(b"stsd", &[&count, &mp4_box(format, &[&[0; 78]])])]),
                            ],
                        ),
                    ],
                ),
            ],
        )
    }

    fn moov(tracks: &[Vec<u8>]) -> Vec<u8> {
        let mut mvhd = vec![0u8; 12];
        mvhd.extend(1000u32.to_be_bytes());
        mvhd.extend(30_000u32.to_be_bytes());
        [mp4_box(b"mvhd", &[&mvhd]), tracks.concat()].concat()
    }

    #[test]
    fn accepts_our_clips_and_refuses_the_rest() {
        let good = moov(&[track(b"vide", b"avc1", 1), track(b"soun", b"mp4a", 1)]);
        assert_eq!(inspect(&good), Some(Info { duration_ms: 30_000, width: 1920, height: 1080 }));

        assert!(inspect(&moov(&[track(b"vide", b"avc1", 0)])).is_none(), "data at another address");
        assert!(inspect(&moov(&[track(b"soun", b"mp4a", 1)])).is_none(), "no video");
        assert!(inspect(&moov(&[track(b"vide", b"evil", 1)])).is_none(), "unknown codec");
        assert!(inspect(&moov(&[track(b"vide", b"avc1", 1), track(b"text", b"tx3g", 1)])).is_none(), "other track");
    }

    /// Any damaged file must be refused or read, never crash the server.
    #[test]
    fn survives_damaged_files() {
        let good = moov(&[track(b"vide", b"avc1", 1), track(b"soun", b"mp4a", 1)]);
        for end in 0..good.len() {
            let _ = inspect(&good[..end]);
        }
        for at in 0..good.len() {
            for value in [0, 1, 7, 0x7f, 0x80, 0xff] {
                let mut bad = good.clone();
                bad[at] = value;
                let _ = inspect(&bad);
                let end = (at + 4).min(bad.len());
                bad[at..end].fill(value);
                let _ = inspect(&bad);
            }
        }
    }
}
