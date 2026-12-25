use std::collections::VecDeque;

use crate::{ClipSnapshot, Error, Packet, PacketKind, ReplayLimits, ReplayStore, Result, StreamInfo, Ticks};

/// Reference replay buffer in memory.
///
/// Always keeps the keyframe that starts the requested time, so a snapshot is never shorter than asked unless the
/// memory limit forced older packets out.
#[derive(Default)]
pub struct RamReplay {
    packets: VecDeque<Packet>,
    limits: Option<ReplayLimits>,
    bytes: usize,
    newest_video: Option<Ticks>,
}

impl RamReplay {
    pub fn new() -> Self {
        Self::default()
    }

    fn pop_front(&mut self) {
        if let Some(p) = self.packets.pop_front() {
            self.bytes -= p.data.len();
        }
    }

    /// Index of the last keyframe at or before `cutoff`, else of the first keyframe.
    fn start_index(&self, cutoff: Ticks) -> Option<usize> {
        let mut start = None;
        for (i, p) in self.packets.iter().enumerate() {
            if p.kind == PacketKind::Keyframe {
                if start.is_some() && p.pts > cutoff {
                    break;
                }
                start = Some(i);
            }
        }
        start
    }

    fn evict(&mut self) {
        let Some(limits) = self.limits else { return };
        if let Some(newest) = self.newest_video {
            let keep_from = self.start_index(newest - limits.duration).unwrap_or(0);
            for _ in 0..keep_from {
                self.pop_front();
            }
        }
        while self.bytes > limits.max_ram_bytes {
            self.pop_front();
        }
    }
}

impl ReplayStore for RamReplay {
    fn begin(&mut self, _info: StreamInfo, limits: ReplayLimits) {
        *self = Self { limits: Some(limits), ..Self::default() };
    }

    fn push(&mut self, packet: Packet) -> Result<()> {
        let keyframe = packet.kind == PacketKind::Keyframe;
        if packet.kind != PacketKind::Audio {
            self.newest_video = Some(self.newest_video.map_or(packet.pts, |n| n.max(packet.pts)));
        }
        self.bytes += packet.data.len();
        self.packets.push_back(packet);
        // Whole groups of frames expire together, so the scan is only needed when a new group starts.
        if keyframe || self.limits.is_some_and(|l| self.bytes > l.max_ram_bytes) {
            self.evict();
        }
        Ok(())
    }

    fn snapshot(&self, duration: Ticks) -> Result<Box<dyn ClipSnapshot>> {
        let newest = self.newest_video.ok_or(Error::NothingToSave)?;
        let start = self.start_index(newest - duration).ok_or(Error::NothingToSave)?;
        Ok(Box::new(RamSnapshot(self.packets.range(start..).cloned().collect())))
    }

    fn ram_bytes(&self) -> usize {
        self.bytes
    }
}

struct RamSnapshot(VecDeque<Packet>);

impl ClipSnapshot for RamSnapshot {
    fn next_packet(&mut self) -> Result<Option<Packet>> {
        Ok(self.0.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TICKS_PER_SEC;

    fn packet(kind: PacketKind, sec: i64, len: usize) -> Packet {
        let pts = sec * TICKS_PER_SEC;
        Packet { track: 0, kind, pts, dts: pts, duration: TICKS_PER_SEC, data: vec![0; len].into() }
    }

    /// One frame a second with a keyframe every 2 seconds.
    fn filled(secs: i64, keep: i64, max_ram_bytes: usize) -> RamReplay {
        let mut r = RamReplay::new();
        r.begin(StreamInfo::default(), ReplayLimits { duration: keep * TICKS_PER_SEC, max_ram_bytes });
        for s in 0..secs {
            let kind = if s % 2 == 0 { PacketKind::Keyframe } else { PacketKind::Delta };
            r.push(packet(kind, s, 100)).unwrap();
        }
        r
    }

    fn seconds(mut s: Box<dyn ClipSnapshot>) -> Vec<i64> {
        let mut out = Vec::new();
        while let Some(p) = s.next_packet().unwrap() {
            out.push(p.pts / TICKS_PER_SEC);
        }
        out
    }

    #[test]
    fn snapshot_starts_on_a_keyframe_and_covers_the_request() {
        let r = filled(20, 10, usize::MAX);
        assert_eq!(seconds(r.snapshot(4 * TICKS_PER_SEC).unwrap()), vec![14, 15, 16, 17, 18, 19]);
    }

    #[test]
    fn old_packets_leave() {
        let r = filled(100, 10, usize::MAX);
        assert!(r.ram_bytes() <= 14 * 100, "{} bytes", r.ram_bytes());
        assert!(seconds(r.snapshot(10 * TICKS_PER_SEC).unwrap()).len() >= 10);
    }

    #[test]
    fn memory_limit_wins_over_duration() {
        let r = filled(100, 60, 1000);
        assert!(r.ram_bytes() <= 1000);
        assert_eq!(seconds(r.snapshot(60 * TICKS_PER_SEC).unwrap())[0] % 2, 0);
    }

    #[test]
    fn nothing_to_save_without_a_keyframe() {
        let mut r = filled(0, 10, usize::MAX);
        assert_eq!(r.snapshot(TICKS_PER_SEC).err(), Some(Error::NothingToSave));
        r.push(packet(PacketKind::Audio, 0, 10)).unwrap();
        r.push(packet(PacketKind::Delta, 0, 10)).unwrap();
        assert_eq!(r.snapshot(TICKS_PER_SEC).err(), Some(Error::NothingToSave));
    }

    #[test]
    fn snapshot_is_stable_while_recording_goes_on() {
        let mut r = filled(10, 4, usize::MAX);
        let s = r.snapshot(4 * TICKS_PER_SEC).unwrap();
        for sec in 10..50 {
            r.push(packet(PacketKind::Keyframe, sec, 100)).unwrap();
        }
        assert_eq!(seconds(s).last(), Some(&9));
    }
}
