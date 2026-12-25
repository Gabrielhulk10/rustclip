//! The thread that receives every compressed packet, keeps the replay and writes long recordings.
//!
//! Capture and audio hand packets over through a bounded queue and never wait. If the disk stalls until the queue is
//! full, video is dropped up to the next keyframe, so what follows still plays.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;

use clip_core::{
    ClipSnapshot, ClipWriter, Error, Packet, PacketKind, PacketSink, ReplayLimits, ReplayStore, Result, StreamInfo,
    Ticks,
};

/// About five seconds of video and three audio tracks.
const QUEUE: usize = 1024;

enum Message {
    Packet(Packet),
    Begin(Box<dyn ReplayStore>, StreamInfo, ReplayLimits),
    Snapshot(Ticks, SyncSender<Result<Box<dyn ClipSnapshot>>>),
    Record(Box<dyn ClipWriter>),
    Position(SyncSender<Result<Ticks>>),
    FinishRecording(SyncSender<Result<Recorded>>),
    Forget(SyncSender<()>),
    Quit,
}

/// A write that failed. Reported from the packet thread.
#[derive(Debug)]
pub enum Failure {
    /// The replay lost some packets and goes on.
    Replay(Error),
    /// The recording cannot go on, but what is in the file can be saved.
    Recording(Error),
}

/// A finished long recording.
#[derive(Debug, PartialEq, Eq)]
pub struct Recorded {
    pub path: std::path::PathBuf,
    pub duration: Ticks,
}

#[derive(Default)]
struct Shared {
    dropped: AtomicU64,
    /// Video is being dropped until the next keyframe.
    skipping: AtomicBool,
    /// Set when frames were dropped, so that the engine asks for a keyframe.
    wants_keyframe: AtomicBool,
    ram_bytes: AtomicUsize,
    buffered: AtomicI64,
}

pub struct Sink {
    tx: SyncSender<Message>,
    shared: Arc<Shared>,
    on_drop: Box<dyn Fn() + Send + Sync>,
}

impl PacketSink for Sink {
    fn push(&self, packet: Packet) {
        let kind = packet.kind;
        let skipping = self.shared.skipping.load(Ordering::Relaxed);
        if skipping && kind == PacketKind::Delta {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let sent = self.tx.try_send(Message::Packet(packet)).is_ok();
        if kind == PacketKind::Audio {
            return;
        }
        if sent {
            if skipping {
                self.shared.skipping.store(false, Ordering::Relaxed);
            }
        } else {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            self.shared.skipping.store(true, Ordering::Relaxed);
            if !self.shared.wants_keyframe.swap(true, Ordering::Relaxed) {
                (self.on_drop)();
            }
        }
    }
}

pub struct Hub {
    tx: SyncSender<Message>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    pub fn start(on_error: impl Fn(Failure) + Send + 'static) -> Result<Self> {
        let (tx, rx) = sync_channel(QUEUE);
        let shared = Arc::new(Shared::default());
        let state = State { shared: shared.clone(), store: None, recording: None, first: None, limit: 0 };
        let thread = std::thread::Builder::new().name("packets".into()).spawn(move || state.run(&rx, &on_error))?;
        Ok(Self { tx, shared, thread: Some(thread) })
    }

    /// `on_drop` runs on the capture thread when frames start being dropped.
    pub fn sink(&self, on_drop: impl Fn() + Send + Sync + 'static) -> Arc<dyn PacketSink> {
        Arc::new(Sink { tx: self.tx.clone(), shared: self.shared.clone(), on_drop: Box::new(on_drop) })
    }

    fn send(&self, m: Message) {
        // Waits for room. The thread never stops reading before `Quit`.
        let _ = self.tx.send(m);
    }

    /// Starts a session. Packets that were already queued belong to the old one and are gone after this.
    pub fn begin(&self, store: Box<dyn ReplayStore>, info: StreamInfo, limits: ReplayLimits) {
        self.shared.skipping.store(false, Ordering::Relaxed);
        self.shared.wants_keyframe.store(false, Ordering::Relaxed);
        self.send(Message::Begin(store, info, limits));
    }

    pub fn keyframe_requested(&self) {
        self.shared.wants_keyframe.store(false, Ordering::Relaxed);
    }

    pub fn snapshot(&self, duration: Ticks) -> Result<Box<dyn ClipSnapshot>> {
        self.ask(|tx| Message::Snapshot(duration, tx))
    }

    /// The file starts at the next keyframe.
    pub fn record(&self, writer: Box<dyn ClipWriter>) {
        self.send(Message::Record(writer));
    }

    /// How long the recording is at this moment.
    pub fn position(&self) -> Result<Ticks> {
        self.ask(Message::Position)
    }

    pub fn finish_recording(&self) -> Result<Recorded> {
        self.ask(Message::FinishRecording)
    }

    fn ask<T>(&self, message: impl FnOnce(SyncSender<Result<T>>) -> Message) -> Result<T> {
        let (tx, rx) = sync_channel(1);
        self.send(message(tx));
        rx.recv().map_err(|_| Error::Other("the packet thread stopped".into()))?
    }

    /// Frees the replay. Its files are closed when this returns.
    pub fn forget(&self) {
        let (tx, rx) = sync_channel(1);
        self.send(Message::Forget(tx));
        let _ = rx.recv();
    }

    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    pub fn ram_bytes(&self) -> usize {
        self.shared.ram_bytes.load(Ordering::Relaxed)
    }

    pub fn buffered(&self) -> Ticks {
        self.shared.buffered.load(Ordering::Relaxed)
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.send(Message::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Recording {
    writer: Box<dyn ClipWriter>,
    first: Option<Ticks>,
    end: Ticks,
    /// A write failed, for example on a full disk. What is already in the file can still be saved.
    broken: bool,
}

struct State {
    shared: Arc<Shared>,
    store: Option<Box<dyn ReplayStore>>,
    recording: Option<Recording>,
    first: Option<Ticks>,
    limit: Ticks,
}

impl State {
    fn run(mut self, rx: &Receiver<Message>, on_error: &dyn Fn(Failure)) {
        while let Ok(message) = rx.recv() {
            match message {
                Message::Packet(p) => self.packet(p, on_error),
                Message::Begin(mut store, info, limits) => {
                    self.clear();
                    store.begin(info, limits);
                    self.limit = limits.duration;
                    self.store = Some(store);
                }
                Message::Snapshot(duration, tx) => {
                    let _ = tx.send(match &self.store {
                        Some(s) => s.snapshot(duration),
                        None => Err(Error::NothingToSave),
                    });
                }
                Message::Record(writer) => {
                    self.recording = Some(Recording { writer, first: None, end: 0, broken: false })
                }
                Message::Position(tx) => {
                    let recording = self.recording.as_ref().filter(|r| !r.broken);
                    let position = recording.and_then(|r| Some(r.end - r.first?));
                    let _ = tx.send(position.ok_or(Error::NothingToSave));
                }
                Message::FinishRecording(tx) => {
                    let _ = tx.send(self.finish_recording());
                }
                Message::Forget(tx) => {
                    self.clear();
                    let _ = tx.send(());
                }
                Message::Quit => break,
            }
        }
        // The engine finishes a recording before it quits. This saves the file if it could not.
        let _ = self.finish_recording();
    }

    fn clear(&mut self) {
        self.store = None;
        self.first = None;
        self.shared.ram_bytes.store(0, Ordering::Relaxed);
        self.shared.buffered.store(0, Ordering::Relaxed);
    }

    fn packet(&mut self, p: Packet, on_error: &dyn Fn(Failure)) {
        // Before `begin` there is no format to describe the packet.
        let Some(store) = &mut self.store else { return };
        if let Some(r) = self.recording.as_mut().filter(|r| !r.broken) {
            if r.first.is_none() && p.kind == PacketKind::Keyframe {
                r.first = Some(p.pts);
            }
            if r.first.is_some() {
                match r.writer.write(&p) {
                    Ok(()) if p.kind != PacketKind::Audio => r.end = r.end.max(p.pts + p.duration),
                    Ok(()) => {}
                    Err(e) => {
                        r.broken = true;
                        on_error(Failure::Recording(e));
                    }
                }
            }
        }
        if p.kind != PacketKind::Audio {
            let first = *self.first.get_or_insert(p.pts);
            self.shared.buffered.store((p.pts + p.duration - first).clamp(0, self.limit), Ordering::Relaxed);
        }
        if let Err(e) = store.push(p) {
            on_error(Failure::Replay(e));
        }
        self.shared.ram_bytes.store(store.ram_bytes(), Ordering::Relaxed);
    }

    fn finish_recording(&mut self) -> Result<Recorded> {
        let r = self.recording.take().ok_or(Error::NothingToSave)?;
        let first = r.first.ok_or(Error::NothingToSave)?;
        let path = r.writer.path().to_owned();
        r.writer.finish()?;
        Ok(Recorded { path, duration: r.end - first })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clip_core::{RamReplay, TICKS_PER_SEC};
    use std::sync::Mutex;

    fn packet(kind: PacketKind, n: i64) -> Packet {
        Packet {
            track: 0,
            kind,
            pts: n * TICKS_PER_SEC,
            dts: n * TICKS_PER_SEC,
            duration: TICKS_PER_SEC,
            data: vec![0; 8].into(),
        }
    }

    /// A store that stops at the first packet until the lock is free, like a disk that hangs.
    struct Stuck(Arc<Mutex<()>>, RamReplay);
    impl ReplayStore for Stuck {
        fn begin(&mut self, i: StreamInfo, l: ReplayLimits) {
            self.1.begin(i, l);
        }
        fn push(&mut self, p: Packet) -> Result<()> {
            drop(self.0.lock().unwrap());
            self.1.push(p)
        }
        fn snapshot(&self, d: Ticks) -> Result<Box<dyn ClipSnapshot>> {
            self.1.snapshot(d)
        }
        fn ram_bytes(&self) -> usize {
            self.1.ram_bytes()
        }
    }

    #[test]
    fn a_stuck_disk_drops_whole_groups_and_never_blocks_capture() {
        let hub = Hub::start(|e| panic!("{e:?}")).unwrap();
        let disk = Arc::new(Mutex::new(()));
        let limits = ReplayLimits { duration: 100_000 * TICKS_PER_SEC, max_ram_bytes: usize::MAX };
        hub.begin(Box::new(Stuck(disk.clone(), RamReplay::new())), StreamInfo::default(), limits);
        let drops = Arc::new(AtomicU64::new(0));
        let d = drops.clone();
        let sink = hub.sink(move || {
            d.fetch_add(1, Ordering::Relaxed);
        });

        let held = disk.lock().unwrap();
        sink.push(packet(PacketKind::Keyframe, 0));
        for n in 1..2000 {
            sink.push(packet(PacketKind::Delta, n));
        }
        drop(held);
        assert!(hub.dropped() > 900, "{}", hub.dropped());
        assert_eq!(drops.load(Ordering::Relaxed), 1, "asked for one keyframe");

        // The thread answers in order, so the queue is empty after this.
        let _ = hub.snapshot(0);
        sink.push(packet(PacketKind::Delta, 2000));
        sink.push(packet(PacketKind::Keyframe, 2001));
        sink.push(packet(PacketKind::Delta, 2002));
        let mut clip = hub.snapshot(100_000 * TICKS_PER_SEC).unwrap();
        let mut last = None;
        while let Some(p) = clip.next_packet().unwrap() {
            let n = p.pts / TICKS_PER_SEC;
            assert!(p.kind == PacketKind::Keyframe || last == Some(n - 1), "a frame after a gap: {n}");
            last = Some(n);
        }
        assert_eq!(last, Some(2002));
    }

    #[test]
    fn nothing_to_save_before_a_session() {
        let hub = Hub::start(|_| {}).unwrap();
        hub.sink(|| {}).push(packet(PacketKind::Keyframe, 0));
        assert_eq!(hub.snapshot(1).err(), Some(Error::NothingToSave));
        assert_eq!(hub.finish_recording(), Err(Error::NothingToSave));
    }
}
