//! Says how much each clip was compressed: size, bitrate, frames per second and the quantiser in every frame.
//!
//! It reads MP4 files with H.264 video and changes nothing: `qualita_clip clip1.mp4 clip2.mp4`. The messages are in
//! Italian, for the person who runs it.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use clip_video::QpReader;

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        println!("qualita_clip clip1.mp4 [clip2.mp4 ...]");
    }
    for name in files {
        match describe(&name) {
            Ok(text) => println!("{text}"),
            Err(e) => println!("non leggibile: {e}"),
        }
    }
}

type Error = Box<dyn std::error::Error>;

fn describe(name: &str) -> Result<String, Error> {
    let mut file = File::open(name)?;
    let moov = top_level(&mut file, b"moov")?;
    let track = children(&moov)
        .filter(|(kind, _)| kind == b"trak")
        .find_map(|(_, trak)| find(trak, &[b"mdia", b"minf", b"stbl"]).filter(|t| avc(t).is_some()).map(|t| (trak, t)));
    let (trak, table) = track.ok_or("nessun video H.264")?;
    let entry = avc(table).ok_or("descrizione del video mancante")?;
    let (width, height) = (be16(entry, 24)?, be16(entry, 26)?);
    let config = find(entry.get(78..).ok_or("descrizione corta")?, &[b"avcC"]).ok_or("avcC mancante")?;

    let mut reader = QpReader::default();
    for set in parameter_sets(config)? {
        reader.unit(set);
    }
    let length_bytes = usize::from(config.get(4).ok_or("avcC corto")? & 3) + 1;
    let samples = samples(table)?;

    let (mut all, mut bytes) = (Vec::new(), 0u64);
    for (offset, size) in &samples {
        bytes += u64::from(*size);
        file.seek(SeekFrom::Start(*offset))?;
        let mut data = vec![0; *size as usize];
        file.read_exact(&mut data)?;
        let mut rest = &data[..];
        while rest.len() > length_bytes {
            let (length, after) = rest.split_at(length_bytes);
            let length = length.iter().fold(0usize, |v, b| v << 8 | usize::from(*b));
            let Some(unit) = after.get(..length) else { break };
            if let Some(qp) = reader.unit(unit) {
                all.push(qp);
                break;
            }
            rest = &after[length..];
        }
    }
    let media = find(trak, &[b"mdia", b"mdhd"]).ok_or("durata mancante")?;
    let (scale, duration) = match media.first() {
        Some(1) => (be32(media, 20)?, u64::from(be32(media, 24)?) << 32 | u64::from(be32(media, 28)?)),
        _ => (be32(media, 12)?, u64::from(be32(media, 16)?)),
    };
    let seconds = duration as f64 / f64::from(scale.max(1));
    let mbps = bytes as f64 * 8.0 / seconds.max(0.001) / 1e6;
    let per_pixel = bytes as f64 * 8.0 / (samples.len().max(1) as f64 * f64::from(width) * f64::from(height));
    let mut text = format!(
        "{width}x{height}, {seconds:.1} s, {} fotogrammi ({:.1} al secondo), {mbps:.1} Mbps, {per_pixel:.3} bit per pixel",
        samples.len(),
        samples.len() as f64 / seconds.max(0.001),
    );
    if all.is_empty() {
        text += ", QP non leggibile";
        return Ok(text);
    }
    let first: Vec<String> = all.iter().take(8).map(u32::to_string).collect();
    all.sort_unstable();
    let at = |percent: usize| all[(all.len() - 1) * percent / 100];
    text += &format!(
        "\n  QP letto in {} fotogrammi: minimo {}, 10% {}, meta' {}, 90% {}, massimo {}; i primi: {}",
        all.len(),
        at(0),
        at(10),
        at(50),
        at(90),
        at(100),
        first.join(" ")
    );
    Ok(text)
}

/// Content of a box of the file, found without reading the others.
fn top_level(file: &mut File, wanted: &[u8; 4]) -> Result<Vec<u8>, Error> {
    let end = file.metadata()?.len();
    let mut at = 0;
    while at + 8 <= end {
        file.seek(SeekFrom::Start(at))?;
        let mut head = [0; 16];
        let read = 16.min((end - at) as usize);
        file.read_exact(&mut head[..read])?;
        let (mut header, mut size) = (8, u64::from(be32(&head, 0)?));
        if size == 1 {
            (header, size) = (16, u64::from(be32(&head, 8)?) << 32 | u64::from(be32(&head, 12)?));
        } else if size == 0 {
            size = end - at;
        }
        if size < header || size > end - at {
            break;
        }
        if &head[4..8] == wanted {
            let mut data = vec![0; usize::try_from(size - header)?];
            file.seek(SeekFrom::Start(at + header))?;
            file.read_exact(&mut data)?;
            return Ok(data);
        }
        at += size;
    }
    Err("non e' un MP4 completo".into())
}

fn children(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let size = usize::try_from(be32(data, 0).ok()?).ok()?;
        let kind = data.get(4..8)?.try_into().ok()?;
        let content = data.get(8..size)?;
        data = &data[size..];
        Some((kind, content))
    })
}

fn find<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(data, |d, wanted| children(d).find(|(kind, _)| kind == *wanted).map(|(_, c)| c))
}

/// Description of the H.264 track.
fn avc(table: &[u8]) -> Option<&[u8]> {
    let entries = find(table, &[b"stsd"])?.get(8..)?;
    children(entries).find(|(kind, _)| kind == b"avc1" || kind == b"avc3").map(|(_, c)| c)
}

fn parameter_sets(config: &[u8]) -> Result<Vec<&[u8]>, Error> {
    let (mut sets, mut at) = (Vec::new(), 5);
    for _ in 0..2 {
        let count = config.get(at).ok_or("avcC corto")? & 0x1F;
        at += 1;
        for _ in 0..count {
            let length = usize::from(be16(config, at)?);
            sets.push(config.get(at + 2..at + 2 + length).ok_or("avcC corto")?);
            at += 2 + length;
        }
    }
    Ok(sets)
}

/// Position and size of each frame.
fn samples(table: &[u8]) -> Result<Vec<(u64, u32)>, Error> {
    let sizes = find(table, &[b"stsz"]).ok_or("stsz mancante")?;
    let runs = find(table, &[b"stsc"]).ok_or("stsc mancante")?;
    let (chunks, wide) = match find(table, &[b"co64"]) {
        Some(c) => (c, true),
        None => (find(table, &[b"stco"]).ok_or("stco mancante")?, false),
    };
    let (fixed, count) = (be32(sizes, 4)?, be32(sizes, 8)? as usize);
    let (run_count, chunk_count) = (be32(runs, 4)? as usize, be32(chunks, 4)? as usize);
    let (mut found, mut run) = (Vec::new(), 0);
    for chunk in 0..chunk_count {
        while run + 1 < run_count && be32(runs, 8 + (run + 1) * 12)? as usize <= chunk + 1 {
            run += 1;
        }
        let mut offset = if wide {
            u64::from(be32(chunks, 8 + chunk * 8)?) << 32 | u64::from(be32(chunks, 12 + chunk * 8)?)
        } else {
            u64::from(be32(chunks, 8 + chunk * 4)?)
        };
        for _ in 0..be32(runs, 12 + run * 12)? {
            if found.len() == count {
                return Ok(found);
            }
            let size = if fixed != 0 { fixed } else { be32(sizes, 12 + found.len() * 4)? };
            found.push((offset, size));
            offset += u64::from(size);
        }
    }
    Ok(found)
}

fn be16(data: &[u8], at: usize) -> Result<u16, Error> {
    Ok(u16::from_be_bytes(data.get(at..at + 2).ok_or("dati corti")?.try_into()?))
}

fn be32(data: &[u8], at: usize) -> Result<u32, Error> {
    Ok(u32::from_be_bytes(data.get(at..at + 4).ok_or("dati corti")?.try_into()?))
}
