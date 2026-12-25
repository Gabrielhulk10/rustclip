//! The last N seconds, kept on disk.
//!
//! Packets are packed into blocks of about 1 MB. A full block goes to a writer thread, so `push` never waits for the
//! disk. A block is self-contained: if one cannot be written, only that piece is lost. Memory holds the block being
//! filled, the blocks waiting for the disk (never more than `max_ram_bytes`) and a short index of keyframes.

use std::collections::VecDeque;
use std::fs;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

use clip_core::{
    ClipSnapshot, Error, Packet, PacketKind, ReplayLimits, ReplayStore, Result, StreamInfo, Ticks, TICKS_PER_SEC,
};

use crate::scratch::{remove_leftovers, ScratchFile};

const MAX_BLOCK: usize = 1 << 20;
const MIN_BLOCK: usize = 64 << 10;
/// Length, track, kind, two empty bytes, pts, dts, duration.
const RECORD_HEADER: usize = 32;

/// Replay buffer on disk.
///
/// `push` returns an error when data was lost, once for each loss: a block could not be written, or the disk is so
/// slow that the memory limit was reached. The store keeps working, and recovers at the next keyframe.
pub struct DiskReplay {
    dir: PathBuf,
    limits: ReplayLimits,
    block_size: usize,
    blocks: VecDeque<Arc<Block>>,
    open: OpenBlock,
    file: Option<CurrentFile>,
    newest_video: Option<Ticks>,
    newest: Ticks,
    /// Memory was full: packets are discarded until a keyframe arrives and there is room again.
    skipping: bool,
    shared: Arc<Shared>,
    jobs: Option<Sender<Job>>,
    writer: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Shared {
    /// Bytes in blocks that wait for the disk.
    queued: AtomicUsize,
    error: Mutex<Option<String>>,
}

#[derive(Default)]
struct OpenBlock {
    data: Vec<u8>,
    keyframes: Vec<Keyframe>,
}

#[derive(Clone, Copy)]
struct Keyframe {
    offset: usize,
    pts: Ticks,
}

struct CurrentFile {
    file: Arc<ScratchFile>,
    len: u64,
    since: Ticks,
}

struct Block {
    file: Arc<ScratchFile>,
    offset: u64,
    len: usize,
    keyframes: Vec<Keyframe>,
    newest: Ticks,
    place: Mutex<Place>,
}

enum Place {
    Memory(Arc<Vec<u8>>),
    Disk,
    Lost,
}

enum Job {
    Write(Arc<Block>),
    /// Closing a file deletes it, which can take time: the writer thread does that too.
    Release(Arc<Block>),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DiskReplay {
    /// `dir` holds the temporary files. Use a folder for this alone, on a local disk.
    pub fn new(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        remove_leftovers(dir);
        let shared = Arc::new(Shared::default());
        let (jobs, queue) = channel();
        let writer = {
            let shared = shared.clone();
            thread::Builder::new()
                .name("replay-disk".into())
                .stack_size(128 << 10)
                .spawn(move || write_blocks(queue, &shared))?
        };
        Ok(Self {
            dir: dir.to_owned(),
            limits: ReplayLimits { duration: 0, max_ram_bytes: 0 },
            block_size: MIN_BLOCK,
            blocks: VecDeque::new(),
            open: OpenBlock::default(),
            file: None,
            newest_video: None,
            newest: Ticks::MIN,
            skipping: false,
            shared,
            jobs: Some(jobs),
            writer: Some(writer),
        })
    }

    fn send(&self, job: Job) {
        if let Some(jobs) = &self.jobs {
            // The writer thread ends only when this store does.
            let _ = jobs.send(job);
        }
    }

    /// Hands the block being filled to the writer thread.
    fn close_block(&mut self) {
        if self.open.data.is_empty() {
            return;
        }
        let next = Vec::with_capacity(self.block_size);
        let data = mem::replace(&mut self.open.data, next);
        let keyframes = mem::take(&mut self.open.keyframes);

        // Many small files, so that old data leaves the disk soon. About 1/16 of the replay each.
        let file_span = (self.limits.duration / 16).clamp(2 * TICKS_PER_SEC, 60 * TICKS_PER_SEC);
        if self.file.as_ref().is_some_and(|f| self.newest - f.since >= file_span) {
            self.file = None;
        }
        let current = self.file.get_or_insert_with(|| CurrentFile {
            file: Arc::new(ScratchFile::new(&self.dir)),
            len: 0,
            since: self.newest,
        });
        let block = Arc::new(Block {
            file: current.file.clone(),
            offset: current.len,
            len: data.len(),
            keyframes,
            newest: self.newest,
            place: Mutex::new(Place::Memory(Arc::new(data))),
        });
        current.len += block.len as u64;
        self.shared.queued.fetch_add(block.len, Ordering::Relaxed);
        self.blocks.push_back(block.clone());
        self.send(Job::Write(block));
        self.evict();
    }

    /// Position of the last keyframe at or before `cutoff`, else of the first keyframe. The block being filled
    /// counts as the one after the last.
    fn start(&self, cutoff: Ticks) -> Option<(usize, usize)> {
        let mut start = None;
        let closed = self.blocks.iter().map(|b| (&b.keyframes, matches!(*lock(&b.place), Place::Lost)));
        let all = closed.chain([(&self.open.keyframes, false)]);
        for (i, (keyframes, lost)) in all.enumerate() {
            if lost {
                continue;
            }
            for k in keyframes {
                if start.is_some() && k.pts > cutoff {
                    return start;
                }
                start = Some((i, k.offset));
            }
        }
        start
    }

    fn evict(&mut self) {
        let keep_from = self
            .newest_video
            .and_then(|newest| self.start(newest - self.limits.duration))
            .map_or(0, |(block, _)| block);
        // If the video stops while audio goes on, nothing above expires. This keeps the disk from filling up.
        let too_old = self.newest - 2 * self.limits.duration - 60 * TICKS_PER_SEC;
        let mut i = 0;
        while i < keep_from || self.blocks.front().is_some_and(|b| b.newest < too_old) {
            let Some(block) = self.blocks.pop_front() else {
                break;
            };
            self.send(Job::Release(block));
            i += 1;
        }
    }
}

impl ReplayStore for DiskReplay {
    fn begin(&mut self, _info: StreamInfo, limits: ReplayLimits) {
        // Dropped here and not by the writer thread, so that it skips the blocks nobody needs any more.
        self.blocks.clear();
        self.file = None;
        self.limits = limits;
        self.block_size = (limits.max_ram_bytes / 4).clamp(MIN_BLOCK, MAX_BLOCK);
        self.open = OpenBlock::default();
        self.newest_video = None;
        self.newest = Ticks::MIN;
        self.skipping = false;
        *lock(&self.shared.error) = None;
    }

    fn push(&mut self, packet: Packet) -> Result<()> {
        let size = RECORD_HEADER + packet.data.len();
        let keyframe = packet.kind == PacketKind::Keyframe;

        if !self.open.data.is_empty() && self.open.data.len() + size > self.block_size {
            self.close_block();
        }
        if self.ram_bytes() + size > self.limits.max_ram_bytes {
            if !mem::replace(&mut self.skipping, true) {
                return Err(Error::Io("the disk is too slow for the replay: some video was lost".into()));
            }
        } else if keyframe {
            self.skipping = false;
        }
        if !self.skipping {
            self.newest = self.newest.max(packet.pts);
            if packet.kind != PacketKind::Audio {
                self.newest_video = Some(self.newest_video.map_or(packet.pts, |n| n.max(packet.pts)));
            }
            if keyframe {
                self.open.keyframes.push(Keyframe { offset: self.open.data.len(), pts: packet.pts });
            }
            write_record(&mut self.open.data, &packet)?;
        }
        match lock(&self.shared.error).take() {
            Some(e) => Err(Error::Io(e)),
            None => Ok(()),
        }
    }

    fn snapshot(&self, duration: Ticks) -> Result<Box<dyn ClipSnapshot>> {
        let newest = self.newest_video.ok_or(Error::NothingToSave)?;
        let (first, offset) = self.start(newest - duration).ok_or(Error::NothingToSave)?;
        Ok(Box::new(DiskSnapshot {
            blocks: self.blocks.range(first..).cloned().collect(),
            last: Some(self.open.data.clone()),
            data: Arc::default(),
            pos: 0,
            skip: offset,
            wait_keyframe: false,
        }))
    }

    fn ram_bytes(&self) -> usize {
        self.shared.queued.load(Ordering::Relaxed) + self.open.data.len()
    }
}

impl Drop for DiskReplay {
    fn drop(&mut self) {
        self.blocks.clear();
        self.jobs = None;
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

fn write_blocks(queue: Receiver<Job>, shared: &Shared) {
    for job in queue {
        let block = match job {
            Job::Write(block) => block,
            Job::Release(block) => {
                drop(block);
                continue;
            }
        };
        // Nobody else holds it: the session ended before its turn came.
        if Arc::strong_count(&block) > 1 {
            let data = match &*lock(&block.place) {
                Place::Memory(data) => Some(data.clone()),
                _ => None,
            };
            if let Some(data) = data {
                let place = match block.file.write_at(&data, block.offset) {
                    Ok(()) => Place::Disk,
                    Err(e) => {
                        *lock(&shared.error) = Some(format!("replay on disk: {e}"));
                        Place::Lost
                    }
                };
                *lock(&block.place) = place;
            }
        }
        shared.queued.fetch_sub(block.len, Ordering::Relaxed);
    }
}

struct DiskSnapshot {
    blocks: VecDeque<Arc<Block>>,
    /// Copy of the block that was being filled.
    last: Option<Vec<u8>>,
    data: Arc<Vec<u8>>,
    pos: usize,
    /// Where the first keyframe is in the first block.
    skip: usize,
    /// A block was lost: frames that depend on it cannot be decoded.
    wait_keyframe: bool,
}

impl DiskSnapshot {
    /// Loads the next block. `false` at the end.
    fn next_block(&mut self) -> Result<bool> {
        self.pos = mem::take(&mut self.skip);
        let Some(block) = self.blocks.pop_front() else {
            self.data = Arc::new(self.last.take().unwrap_or_default());
            return Ok(!self.data.is_empty());
        };
        let in_memory = match &*lock(&block.place) {
            Place::Memory(data) => Some(data.clone()),
            Place::Disk => None,
            Place::Lost => {
                self.wait_keyframe = true;
                Some(Arc::default())
            }
        };
        self.data = match in_memory {
            Some(data) => data,
            None => {
                // Uses the same buffer again when nobody else holds it.
                let mut buf = Arc::try_unwrap(mem::take(&mut self.data)).unwrap_or_default();
                buf.resize(block.len, 0);
                block.file.read_at(&mut buf, block.offset)?;
                Arc::new(buf)
            }
        };
        Ok(true)
    }
}

impl ClipSnapshot for DiskSnapshot {
    fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if self.pos >= self.data.len() {
                if !self.next_block()? {
                    return Ok(None);
                }
                continue;
            }
            let (packet, size) =
                read_record(&self.data[self.pos..]).ok_or_else(|| Error::Io("the replay on disk is damaged".into()))?;
            self.pos += size;
            match packet.kind {
                PacketKind::Keyframe => self.wait_keyframe = false,
                PacketKind::Delta if self.wait_keyframe => continue,
                _ => {}
            }
            return Ok(Some(packet));
        }
    }
}

fn write_record(out: &mut Vec<u8>, p: &Packet) -> Result<()> {
    let len = u32::try_from(p.data.len()).map_err(|_| Error::Other("packet too large".into()))?;
    let kind = match p.kind {
        PacketKind::Keyframe => 0,
        PacketKind::Delta => 1,
        PacketKind::Audio => 2,
    };
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&[p.track, kind, 0, 0]);
    for t in [p.pts, p.dts, p.duration] {
        out.extend_from_slice(&t.to_le_bytes());
    }
    out.extend_from_slice(&p.data);
    Ok(())
}

fn read_record(data: &[u8]) -> Option<(Packet, usize)> {
    let (head, rest) = data.split_first_chunk::<RECORD_HEADER>()?;
    let len = u32::from_le_bytes(head[0..4].try_into().ok()?) as usize;
    let time = |at: usize| Some(Ticks::from_le_bytes(head[at..at + 8].try_into().ok()?));
    let packet = Packet {
        track: head[4],
        kind: match head[5] {
            0 => PacketKind::Keyframe,
            1 => PacketKind::Delta,
            _ => PacketKind::Audio,
        },
        pts: time(8)?,
        dts: time(16)?,
        duration: time(24)?,
        data: rest.get(..len)?.into(),
    };
    Some((packet, RECORD_HEADER + len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clip_core::RamReplay;
    use std::sync::atomic::AtomicU32;
    use std::time::{Duration, Instant};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!("clip-replay-{}-{n}", std::process::id())))
        }
        fn files(&self) -> usize {
            fs::read_dir(&self.0).map_or(0, |d| d.count())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const FRAME: Ticks = TICKS_PER_SEC / 10;

    /// Ten frames a second, a keyframe every 2 seconds, one audio packet per frame.
    fn packets(frames: std::ops::Range<i64>, size: usize) -> impl Iterator<Item = Packet> {
        frames.flat_map(move |i| {
            let video = Packet {
                track: 0,
                kind: if i % 20 == 0 { PacketKind::Keyframe } else { PacketKind::Delta },
                pts: i * FRAME,
                dts: i * FRAME,
                duration: FRAME,
                data: vec![i as u8; size + (i % 7) as usize].into(),
            };
            let audio =
                Packet { track: 1, kind: PacketKind::Audio, data: vec![!(i as u8); 50].into(), ..video.clone() };
            [video, audio]
        })
    }

    fn limits(secs: i64, max_ram_bytes: usize) -> ReplayLimits {
        ReplayLimits { duration: secs * TICKS_PER_SEC, max_ram_bytes }
    }

    fn all(mut s: Box<dyn ClipSnapshot>) -> Vec<(u8, PacketKind, Ticks, Arc<[u8]>)> {
        let mut out = Vec::new();
        while let Some(p) = s.next_packet().unwrap() {
            out.push((p.track, p.kind, p.pts, p.data));
        }
        out
    }

    fn wait_disk(r: &DiskReplay) {
        let start = Instant::now();
        while r.shared.queued.load(Ordering::Relaxed) > 0 {
            assert!(start.elapsed() < Duration::from_secs(20), "disk writer stuck");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Pushes and lets the disk keep up, as it does at real speed.
    fn fill(r: &mut DiskReplay, frames: std::ops::Range<i64>, size: usize) {
        for p in packets(frames, size) {
            if r.ram_bytes() > r.limits.max_ram_bytes / 2 {
                wait_disk(r);
            }
            r.push(p).unwrap();
        }
    }

    #[test]
    fn same_clips_as_the_reference_in_memory() {
        let dir = TempDir::new();
        let mut disk = DiskReplay::new(&dir.0).unwrap();
        let mut ram = RamReplay::new();
        disk.begin(StreamInfo::default(), limits(20, 1 << 20));
        ram.begin(StreamInfo::default(), limits(20, usize::MAX));
        for end in [15, 300, 301, 777] {
            let from = disk.newest_video.map_or(0, |t| t / FRAME + 1);
            fill(&mut disk, from..end, 20_000);
            packets(from..end, 20_000).for_each(|p| ram.push(p).unwrap());
            for secs in [1, 5, 20] {
                let d = secs * TICKS_PER_SEC;
                let (a, b) = (disk.snapshot(d).unwrap(), ram.snapshot(d).unwrap());
                assert!(all(a) == all(b), "different clip: {secs} s after {end} frames");
            }
        }
    }

    #[test]
    fn memory_stays_low_and_old_files_go_away() {
        let dir = TempDir::new();
        let mut r = DiskReplay::new(&dir.0).unwrap();
        r.begin(StreamInfo::default(), limits(20, 2 << 20));
        for i in 0..30 {
            fill(&mut r, i * 100..(i + 1) * 100, 50_000);
            assert!(r.ram_bytes() <= 2 << 20);
        }
        // 20 s and at most one more group of frames and one more file, out of 300 s.
        let kept: usize = r.blocks.iter().map(|b| b.len).sum();
        assert!(kept < 26 * 10 * 50_100, "{kept} bytes kept");
        wait_disk(&r);
        drop(r);
        assert_eq!(dir.files(), 0);
    }

    #[test]
    fn snapshot_survives_new_packets_a_new_session_and_the_store() {
        let dir = TempDir::new();
        let mut r = DiskReplay::new(&dir.0).unwrap();
        r.begin(StreamInfo::default(), limits(10, 1 << 20));
        fill(&mut r, 0..200, 30_000);
        let expected = all(r.snapshot(10 * TICKS_PER_SEC).unwrap());
        let snapshots: Vec<_> = (0..3).map(|_| r.snapshot(10 * TICKS_PER_SEC).unwrap()).collect();
        let mut snapshots = snapshots.into_iter();
        fill(&mut r, 200..900, 30_000);
        assert!(all(snapshots.next().unwrap()) == expected);
        r.begin(StreamInfo::default(), limits(10, 1 << 20));
        assert_eq!(r.snapshot(TICKS_PER_SEC).err(), Some(Error::NothingToSave));
        assert!(all(snapshots.next().unwrap()) == expected);
        drop(r);
        assert!(all(snapshots.next().unwrap()) == expected);
        assert_eq!(dir.files(), 0);
    }

    #[test]
    fn a_new_store_in_the_same_folder_leaves_an_old_snapshot_alone() {
        let dir = TempDir::new();
        let mut old = DiskReplay::new(&dir.0).unwrap();
        old.begin(StreamInfo::default(), limits(10, 1 << 20));
        fill(&mut old, 0..200, 30_000);
        let expected = all(old.snapshot(10 * TICKS_PER_SEC).unwrap());
        let snapshot = old.snapshot(10 * TICKS_PER_SEC).unwrap();
        drop(old);
        let mut new = DiskReplay::new(&dir.0).unwrap();
        new.begin(StreamInfo::default(), limits(10, 1 << 20));
        fill(&mut new, 1000..1200, 30_000);
        assert!(all(snapshot) == expected);
        let got = all(new.snapshot(TICKS_PER_SEC).unwrap());
        assert_eq!(got.last().unwrap().2, 1199 * FRAME);
    }

    #[test]
    fn a_lost_block_leaves_a_hole_that_ends_at_a_keyframe() {
        let dir = TempDir::new();
        let mut r = DiskReplay::new(&dir.0).unwrap();
        r.begin(StreamInfo::default(), limits(60, 1 << 20));
        fill(&mut r, 0..200, 20_000);
        wait_disk(&r);
        *lock(&r.blocks[3].place) = Place::Lost;
        let got = all(r.snapshot(60 * TICKS_PER_SEC).unwrap());
        let video: Vec<i64> = got.iter().filter(|p| p.0 == 0).map(|p| p.2 / FRAME).collect();
        let hole: Vec<_> = video.windows(2).filter(|w| w[1] != w[0] + 1).collect();
        assert_eq!(hole.len(), 1);
        assert_eq!(hole[0][1] % 20, 0, "resumes on a keyframe");
        assert_eq!((video[0], video[video.len() - 1]), (0, 199));
    }

    #[test]
    fn a_disk_that_fails_is_reported_and_the_store_recovers() {
        let dir = TempDir::new();
        let mut r = DiskReplay::new(&dir.0).unwrap();
        r.begin(StreamInfo::default(), limits(60, 1 << 20));
        // Without the folder, no file can be created.
        fs::remove_dir_all(&dir.0).unwrap();
        let mut errors = 0;
        for p in packets(0..100, 20_000) {
            wait_disk(&r);
            errors += usize::from(r.push(p).is_err());
        }
        assert!(errors > 0);
        fs::create_dir_all(&dir.0).unwrap();
        for p in packets(100..300, 20_000) {
            wait_disk(&r);
            let _ = r.push(p);
        }
        let got = all(r.snapshot(60 * TICKS_PER_SEC).unwrap());
        assert_eq!(got[0].1, PacketKind::Keyframe);
        assert_eq!(got.last().unwrap().2, 299 * FRAME);
        assert!(got[0].2 <= 120 * FRAME, "starts at frame {}", got[0].2 / FRAME);
    }

    #[test]
    fn a_disk_that_is_too_slow_never_exceeds_the_memory_limit() {
        let dir = TempDir::new();
        let mut r = DiskReplay::new(&dir.0).unwrap();
        r.begin(StreamInfo::default(), limits(60, 1 << 20));
        // As if the disk had not finished anything yet.
        r.shared.queued.fetch_add(1 << 20, Ordering::Relaxed);
        let results: Vec<bool> = packets(0..30, 1000).map(|p| r.push(p).is_ok()).collect();
        assert_eq!(results.iter().filter(|ok| !**ok).count(), 1, "one report");
        assert_eq!(r.open.data.len(), 0);
        r.shared.queued.fetch_sub(1 << 20, Ordering::Relaxed);
        fill(&mut r, 30..60, 1000);
        let got = all(r.snapshot(60 * TICKS_PER_SEC).unwrap());
        assert_eq!(got[0].2, 40 * FRAME, "waits for a keyframe");
    }

    #[test]
    fn audio_without_video_does_not_fill_the_disk() {
        let dir = TempDir::new();
        let mut r = DiskReplay::new(&dir.0).unwrap();
        r.begin(StreamInfo::default(), limits(5, 1 << 20));
        for p in packets(0..20_000, 10).filter(|p| p.kind == PacketKind::Audio) {
            if r.ram_bytes() > 512 << 10 {
                wait_disk(&r);
            }
            r.push(p).unwrap();
        }
        assert!(r.blocks.len() < 6, "{} blocks", r.blocks.len());
        assert_eq!(r.snapshot(TICKS_PER_SEC).err(), Some(Error::NothingToSave));
    }

    #[test]
    fn leftovers_of_a_power_cut_are_removed() {
        let dir = TempDir::new();
        fs::create_dir_all(&dir.0).unwrap();
        fs::write(dir.0.join("replay-1-1.seg"), b"old").unwrap();
        fs::write(dir.0.join("notes.txt"), b"not ours").unwrap();
        let _r = DiskReplay::new(&dir.0).unwrap();
        assert_eq!(dir.files(), 1);
    }
}
