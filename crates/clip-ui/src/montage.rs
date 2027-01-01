//! The montage in the editor: pieces of clips, how they join, the shape. Only values: the window shows them and
//! `clip-export.exe` makes the video.
//!
//! Times are in milliseconds. The rules for overlaps are those of `clip-media`, so what is drawn is what comes out.

use std::path::PathBuf;

use clip_core::AudioTrack;
use clip_lang::t;
use clip_shared::{
    EditJob, ExportSize, Framing, Music, Piece, Shape, Text, TextMotion, TextStyle, Transition, TransitionKind,
};

use crate::{export, Volumi};

/// The shortest piece that can be made. A person could not grab a shorter one.
pub const SHORTEST: u64 = 300;
const UNDO_STEPS: usize = 100;
/// What a new transition starts with.
const TRANSITION_MS: u32 = 500;

/// In the order of the buttons.
pub const KINDS: [TransitionKind; 6] = [
    TransitionKind::Cut,
    TransitionKind::Fade,
    TransitionKind::Black,
    TransitionKind::White,
    TransitionKind::SlideLeft,
    TransitionKind::SlideUp,
];

/// How long a new text stays.
const TEXT_MS: u64 = 5000;

/// A clip of the library, as much as a montage needs to know.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub clip: i32,
    pub path: PathBuf,
    pub name: String,
    pub length: u64,
    pub megabytes: f32,
    pub tracks: Vec<AudioTrack>,
    pub size: (u32, u32),
    pub fps: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub id: i32,
    pub source: Source,
    pub start: u64,
    pub end: u64,
    /// How it takes over from the one before. Ignored for the first.
    pub transition: Transition,
}

impl Part {
    fn length(&self) -> u64 {
        self.end - self.start
    }
}

/// A text. It always has an end.
#[derive(Debug, Clone, PartialEq)]
pub struct Caption {
    pub id: i32,
    pub text: Text,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Song {
    pub music: Music,
    /// Of the whole song.
    pub length: u64,
}

/// What is dragged of a text or of the music.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grip {
    Whole,
    Start,
    End,
}

/// Where a bar goes when a grip is dragged to `at`, in a video of `length`.
fn drag((start, end): (u64, u64), grip: Grip, at: u64, length: u64) -> (u64, u64) {
    let long = end - start;
    match grip {
        Grip::Whole => {
            let start = at.min(length.saturating_sub(long));
            (start, start + long)
        }
        Grip::Start => (at.min(end.saturating_sub(SHORTEST)), end),
        Grip::End => (start, at.max(start + SHORTEST).min(length.max(start + SHORTEST))),
    }
}

/// A bar never goes past the end of the video, also after the pieces become shorter.
fn inside(start: u64, end: Option<u64>, length: u64) -> (u64, u64) {
    let start = start.min(length.saturating_sub(SHORTEST));
    (start, end.unwrap_or(length).min(length).max((start + SHORTEST).min(length)))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub parts: Vec<Part>,
    /// Original, vertical, square, wide.
    pub shape: i32,
    pub framing: Framing,
    pub fade_in: u32,
    pub fade_out: u32,
    /// Later ones are drawn over earlier ones.
    pub texts: Vec<Caption>,
    pub music: Option<Song>,
}

/// Where a part is in the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u64,
    pub end: u64,
    /// For this long from `start`, the part before is still there.
    pub overlap: u64,
}

/// Changes of the same kind in a row, as while dragging, are undone together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    TrimStart(i32),
    TrimEnd(i32),
    TransitionLength(i32),
    Framing,
    Fades,
    /// A property of a text, by number.
    Text(i32, i32),
    Music(i32),
    /// Never joined to the one before.
    Other,
}

pub struct Montage {
    pub edit: Edit,
    /// Part it was started from: opening the same clip again goes on with it.
    pub origin: i32,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    last: Kind,
    next: i32,
}

impl Montage {
    pub fn new(source: Source) -> Self {
        let origin = source.clip;
        let edit = Edit {
            parts: Vec::new(),
            shape: 0,
            framing: Framing { zoom: 0, position: 50 },
            fade_in: 0,
            fade_out: 0,
            texts: Vec::new(),
            music: None,
        };
        let mut montage = Self { edit, origin, undo: Vec::new(), redo: Vec::new(), last: Kind::Other, next: 0 };
        let first = montage.part(source);
        montage.edit.parts.push(first);
        montage
    }

    fn part(&mut self, source: Source) -> Part {
        self.next += 1;
        Part { id: self.next, start: 0, end: source.length, source, transition: Transition::default() }
    }

    fn position(&self, id: i32) -> Option<usize> {
        self.edit.parts.iter().position(|p| p.id == id)
    }

    /// Returns whether anything changed.
    pub fn change(&mut self, kind: Kind, f: impl FnOnce(&mut Edit)) -> bool {
        let before = self.edit.clone();
        f(&mut self.edit);
        if self.edit == before {
            return false;
        }
        if kind == Kind::Other || kind != self.last {
            self.undo.push(before);
            if self.undo.len() > UNDO_STEPS {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.last = kind;
        true
    }

    /// The next change is a new step, also if it is of the same kind.
    pub fn rest(&mut self) {
        self.last = Kind::Other;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some(edit) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.edit, edit));
            self.rest();
        }
    }

    pub fn redo(&mut self) {
        if let Some(edit) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.edit, edit));
            self.rest();
        }
    }

    /// At the end. Returns its number.
    pub fn add(&mut self, source: Source) -> i32 {
        let part = self.part(source);
        let id = part.id;
        self.change(Kind::Other, |e| e.parts.push(part));
        id
    }

    /// Splits the part that shows at `at`. Returns the number of the second half, or `None` when a half would be too
    /// short.
    pub fn split(&mut self, at: u64) -> Option<i32> {
        let spans = self.edit.spans();
        let i = spans.iter().rposition(|s| s.start <= at)?;
        let part = self.edit.parts[i].clone();
        let cut = part.start + (at - spans[i].start);
        if cut < part.start + SHORTEST || cut + SHORTEST > part.end {
            return None;
        }
        self.next += 1;
        let second = Part { id: self.next, start: cut, transition: Transition::default(), ..part };
        let id = second.id;
        self.change(Kind::Other, |e| {
            e.parts[i].end = cut;
            e.parts.insert(i + 1, second);
        });
        Some(id)
    }

    /// The last part stays: a video needs one.
    pub fn delete(&mut self, id: i32) -> bool {
        match self.position(id) {
            Some(i) if self.edit.parts.len() > 1 => self.change(Kind::Other, |e| drop(e.parts.remove(i))),
            _ => false,
        }
    }

    /// Moves a part to a place in the order.
    pub fn move_to(&mut self, id: i32, place: usize) -> bool {
        let Some(i) = self.position(id) else { return false };
        self.change(Kind::Other, |e| {
            let part = e.parts.remove(i);
            e.parts.insert(place.min(e.parts.len()), part);
        })
    }

    pub fn trim_start(&mut self, id: i32, start: u64) -> bool {
        let Some(i) = self.position(id) else { return false };
        self.change(Kind::TrimStart(id), |e| {
            let part = &mut e.parts[i];
            part.start = start.min(part.end.saturating_sub(SHORTEST));
        })
    }

    pub fn trim_end(&mut self, id: i32, end: u64) -> bool {
        let Some(i) = self.position(id) else { return false };
        self.change(Kind::TrimEnd(id), |e| {
            let part = &mut e.parts[i];
            part.end = end.max(part.start + SHORTEST).min(part.source.length);
        })
    }

    pub fn set_transition(&mut self, id: i32, kind: TransitionKind) -> bool {
        let Some(i) = self.position(id) else { return false };
        self.change(Kind::Other, |e| {
            let t = &mut e.parts[i].transition;
            t.kind = kind;
            if t.ms == 0 {
                t.ms = TRANSITION_MS;
            }
        })
    }

    pub fn set_transition_length(&mut self, id: i32, ms: u32) -> bool {
        let Some(i) = self.position(id) else { return false };
        self.change(Kind::TransitionLength(id), |e| e.parts[i].transition.ms = ms)
    }

    /// At `at`, in the middle of the picture. Returns its number.
    pub fn add_text(&mut self, at: u64) -> i32 {
        // Near the end it starts earlier, so that there is time to read it.
        let length = self.edit.length();
        let start = at.min(length.saturating_sub(TEXT_MS));
        let end = (start + TEXT_MS).min(length);
        let text = Text {
            text: t("Nuovo testo").into(),
            start_ms: start,
            end_ms: Some(end),
            x: 500,
            y: 450,
            size: 60,
            color: [255; 3],
            style: TextStyle::Outline,
            motion: TextMotion::Fade,
            font: String::new(),
        };
        self.push_text(text)
    }

    fn push_text(&mut self, text: Text) -> i32 {
        self.next += 1;
        let id = self.next;
        self.change(Kind::Other, |e| e.texts.push(Caption { id, text }));
        id
    }

    /// A little lower, so that both are seen.
    pub fn duplicate_text(&mut self, id: i32) -> Option<i32> {
        let mut text = self.edit.texts.iter().find(|t| t.id == id)?.text.clone();
        text.y = if text.y > 800 { text.y - 100 } else { text.y + 100 };
        Some(self.push_text(text))
    }

    /// `what` says which property: the same one again is the same step for undo.
    pub fn change_text(&mut self, id: i32, what: i32, f: impl FnOnce(&mut Text)) -> bool {
        let Some(i) = self.edit.texts.iter().position(|t| t.id == id) else { return false };
        self.change(Kind::Text(id, what), |e| f(&mut e.texts[i].text))
    }

    pub fn drag_text(&mut self, id: i32, grip: Grip, at: u64) -> bool {
        let length = self.edit.length();
        self.change_text(id, -1 - grip as i32, |t| {
            let (start, end) = drag(inside(t.start_ms, t.end_ms, length), grip, at, length);
            (t.start_ms, t.end_ms) = (start, Some(end));
        })
    }

    pub fn delete_text(&mut self, id: i32) -> bool {
        self.change(Kind::Other, |e| e.texts.retain(|t| t.id != id))
    }

    /// Another song keeps the place and the volume of the one before.
    pub fn set_song(&mut self, path: PathBuf, length: u64) -> bool {
        self.change(Kind::Other, |e| {
            let music = match e.music.take() {
                Some(old) => Music { path, from_ms: 0, ..old.music },
                None => Music {
                    path,
                    from_ms: 0,
                    start_ms: 0,
                    end_ms: None,
                    percent: 40,
                    repeat: true,
                    fade_in_ms: 600,
                    fade_out_ms: 1200,
                    duck: true,
                },
            };
            e.music = Some(Song { music, length });
        })
    }

    pub fn change_music(&mut self, what: i32, f: impl FnOnce(&mut Music)) -> bool {
        self.change(Kind::Music(what), |e| {
            if let Some(song) = &mut e.music {
                f(&mut song.music);
            }
        })
    }

    pub fn drag_music(&mut self, grip: Grip, at: u64) -> bool {
        let length = self.edit.length();
        self.change_music(-1 - grip as i32, |m| {
            let (start, end) = drag(inside(m.start_ms, m.end_ms, length), grip, at, length);
            // At the end it follows the video when it becomes longer.
            (m.start_ms, m.end_ms) = (start, (end < length).then_some(end));
        })
    }

    pub fn delete_music(&mut self) -> bool {
        self.change(Kind::Other, |e| e.music = None)
    }
}

impl Edit {
    pub fn spans(&self) -> Vec<Span> {
        let mut spans: Vec<Span> = Vec::with_capacity(self.parts.len());
        for part in &self.parts {
            let length = part.length();
            let (start, overlap) = match spans.last() {
                Some(last) if part.transition.kind != TransitionKind::Cut => {
                    let overlap = u64::from(part.transition.ms).min((last.end - last.start).min(length) / 2);
                    (last.end - overlap, overlap)
                }
                Some(last) => (last.end, 0),
                None => (0, 0),
            };
            spans.push(Span { start, end: start + length, overlap });
        }
        spans
    }

    pub fn length(&self) -> u64 {
        self.spans().last().map_or(0, |s| s.end)
    }

    pub fn shape(&self) -> Shape {
        match self.shape {
            1 => Shape::Vertical(self.framing),
            2 => Shape::Square(self.framing),
            3 => Shape::Wide(self.framing),
            _ => Shape::Original,
        }
    }

    /// Only a cut, perhaps with music: the picture does not have to be encoded again.
    pub fn keeps_picture(&self) -> bool {
        self.parts.len() == 1
            && self.shape == 0
            && self.fade_in == 0
            && self.fade_out == 0
            && self.texts.is_empty()
    }

    /// Nothing but a cut.
    pub fn is_plain(&self) -> bool {
        self.keeps_picture() && self.music.is_none()
    }

    /// Start and end of a text in the result.
    pub fn text_span(&self, text: &Text) -> (u64, u64) {
        inside(text.start_ms, text.end_ms, self.length())
    }

    pub fn music_span(&self, music: &Music) -> (u64, u64) {
        inside(music.start_ms, music.end_ms, self.length())
    }

    /// The row of each text in the timeline: those at the same time are one under the other.
    pub fn text_rows(&self) -> Vec<usize> {
        let mut ends: Vec<u64> = Vec::new();
        let mut rows = vec![0; self.texts.len()];
        let mut order: Vec<usize> = (0..self.texts.len()).collect();
        order.sort_by_key(|&i| self.text_span(&self.texts[i].text).0);
        for i in order {
            let (start, end) = self.text_span(&self.texts[i].text);
            let row = ends.iter().position(|e| *e <= start).unwrap_or(ends.len());
            if row == ends.len() {
                ends.push(end);
            } else {
                ends[row] = end;
            }
            rows[i] = row;
        }
        rows
    }

    /// Rate of the picture in the best quality, when it is encoded again.
    fn best_kbps(&self) -> u32 {
        let first = self.parts.first().map_or((0, 0), |p| p.source.size);
        let fps = self.parts.iter().map(|p| p.source.fps).max().unwrap_or(60);
        clip_media::montage_kbps(self.shape(), first, fps)
    }

    /// Megabytes in the best quality, and in the light one.
    pub fn estimate(&self) -> (f32, f32) {
        if let (true, Some(p)) = (self.keeps_picture(), self.parts.first()) {
            let whole = p.source.megabytes * p.length() as f32 / p.source.length.max(1) as f32;
            return (whole, whole * export::LIGHT);
        }
        let megabytes = |kbps: f32| (kbps + 192.0) * self.length() as f32 / 1000.0 / 8.0 / 1048.576;
        let best = self.best_kbps() as f32;
        (megabytes(best), megabytes(best * export::LIGHT))
    }

    /// `profile` as in `Taglio`.
    pub fn job(&self, profile: i32, limit_mb: u32, volumes: &Volumi, output: PathBuf, copy: bool) -> EditJob {
        let piece = |p: &Part| Piece {
            source: p.source.path.clone(),
            start_ms: p.start,
            // The end of the clip is known better by who reads it.
            end_ms: (p.end < p.source.length).then_some(p.end),
            volumes: export::volumes(&p.source.tracks, volumes),
            transition: p.transition,
        };
        EditJob {
            pieces: self.parts.iter().map(piece).collect(),
            shape: self.shape(),
            texts: self
                .texts
                .iter()
                .map(|t| {
                    let (start, end) = self.text_span(&t.text);
                    Text { start_ms: start, end_ms: Some(end), ..t.text.clone() }
                })
                .collect(),
            music: self.music.as_ref().map(|s| Music {
                start_ms: self.music_span(&s.music).0,
                ..s.music.clone()
            }),
            fade_in_ms: self.fade_in,
            fade_out_ms: self.fade_out,
            size: match profile {
                0 => ExportSize::MaxBytes(u64::from(limit_mb) * 1_000_000),
                1 => ExportSize::Original,
                _ => ExportSize::Kbps(((self.best_kbps() as f32 * export::LIGHT) as u32).max(1000)),
            },
            output,
            copy,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(clip: i32, length: u64) -> Source {
        Source {
            clip,
            path: format!("{clip}.mp4").into(),
            name: format!("Clip {clip}"),
            length,
            megabytes: 40.0,
            tracks: vec![AudioTrack::Mix, AudioTrack::Game, AudioTrack::Microphone],
            size: (1920, 1080),
            fps: 60,
        }
    }

    fn cuts(m: &Montage) -> Vec<(i32, u64, u64)> {
        m.edit.parts.iter().map(|p| (p.source.clip, p.start, p.end)).collect()
    }

    #[test]
    fn a_split_keeps_every_moment_and_can_be_undone() {
        let mut m = Montage::new(source(1, 10_000));
        let second = m.split(4000).unwrap();
        assert_eq!(cuts(&m), [(1, 0, 4000), (1, 4000, 10_000)]);
        assert_eq!(m.edit.length(), 10_000);
        // Times are those of the result, not of the clip.
        m.trim_start(m.edit.parts[0].id, 1000);
        assert!(m.split(5000).is_some());
        assert_eq!(cuts(&m), [(1, 1000, 4000), (1, 4000, 6000), (1, 6000, 10_000)]);
        assert_eq!(m.edit.parts[1].id, second);
        // Too close to an edge.
        assert_eq!((m.split(100), m.split(8900)), (None, None));
        for _ in 0..3 {
            m.undo();
        }
        assert_eq!(cuts(&m), [(1, 0, 10_000)]);
        assert!(!m.can_undo() && m.can_redo());
        m.redo();
        assert_eq!(cuts(&m), [(1, 0, 4000), (1, 4000, 10_000)]);
    }

    #[test]
    fn a_drag_is_one_step_and_the_next_drag_another() {
        let mut m = Montage::new(source(1, 10_000));
        let id = m.edit.parts[0].id;
        for start in [100, 200, 300] {
            m.trim_start(id, start);
        }
        m.rest();
        m.trim_start(id, 900);
        m.undo();
        assert_eq!(cuts(&m), [(1, 300, 10_000)]);
        m.undo();
        assert_eq!(cuts(&m), [(1, 0, 10_000)]);
        assert!(!m.trim_start(id, 0) && !m.can_undo());
    }

    #[test]
    fn trims_stay_inside_the_clip_and_leave_something() {
        let mut m = Montage::new(source(1, 10_000));
        let id = m.edit.parts[0].id;
        m.trim_end(id, 99_000);
        m.trim_start(id, 99_000);
        assert_eq!(cuts(&m), [(1, 10_000 - SHORTEST, 10_000)]);
        m.trim_end(id, 0);
        assert_eq!(cuts(&m), [(1, 10_000 - SHORTEST, 10_000)]);
    }

    #[test]
    fn parts_move_and_the_last_one_cannot_be_deleted() {
        let mut m = Montage::new(source(1, 1000));
        let second = m.add(source(2, 2000));
        m.add(source(3, 3000));
        let order = |m: &Montage| m.edit.parts.iter().map(|p| p.source.clip).collect::<Vec<_>>();
        m.move_to(second, 0);
        assert_eq!(order(&m), [2, 1, 3]);
        m.move_to(second, 99);
        assert_eq!(order(&m), [1, 3, 2]);
        assert!(!m.move_to(second, 2));
        while m.edit.parts.len() > 1 {
            assert!(m.delete(m.edit.parts[0].id));
        }
        assert!(!m.delete(second));
        assert_eq!(order(&m), [2]);
    }

    #[test]
    fn transitions_overlap_as_in_the_export() {
        let mut m = Montage::new(source(1, 3000));
        let fade = m.add(source(2, 2000));
        m.add(source(3, 1000));
        let long = m.add(source(4, 60_000));
        m.set_transition(fade, TransitionKind::Fade);
        assert_eq!(m.edit.parts[1].transition.ms, TRANSITION_MS);
        m.set_transition(long, TransitionKind::Black);
        m.set_transition_length(long, 5000);
        // The numbers of the test in clip-media.
        let spans: Vec<_> = m.edit.spans().iter().map(|s| (s.start, s.end, s.overlap)).collect();
        assert_eq!(spans, [(0, 3000, 0), (2500, 4500, 500), (4500, 5500, 0), (5000, 65_000, 500)]);
    }

    #[test]
    fn texts_stay_in_the_video_and_go_in_rows() {
        let mut m = Montage::new(source(1, 10_000));
        let a = m.add_text(8000);
        assert_eq!(m.edit.texts[0].text.start_ms, 5000);
        m.drag_text(a, Grip::Start, 8000);
        let b = m.add_text(1000);
        let c = m.duplicate_text(b).unwrap();
        let span = |m: &Montage, i: usize| m.edit.text_span(&m.edit.texts[i].text);
        assert_eq!((span(&m, 0), span(&m, 1)), ((8000, 10_000), (1000, 6000)));
        assert_eq!(m.edit.text_rows(), [0, 0, 1]);
        m.drag_text(b, Grip::Whole, 9000);
        assert_eq!(span(&m, 1), (5000, 10_000));
        m.drag_text(a, Grip::End, 0);
        assert_eq!(span(&m, 0), (8000, 8000 + SHORTEST));
        m.drag_text(c, Grip::Start, 99_000);
        assert_eq!(span(&m, 2), (6000 - SHORTEST, 6000));
        // The video becomes shorter than the start of a text.
        m.trim_end(m.edit.parts[0].id, 4000);
        assert_eq!(span(&m, 0), (4000 - SHORTEST, 4000));
        let job = m.edit.job(1, 0, &Volumi { gioco: 100, microfono: 100, voci: 100 }, "b.mp4".into(), false);
        assert_eq!((job.texts[0].start_ms, job.texts[0].end_ms), (4000 - SHORTEST, Some(4000)));
        // Typing is one step.
        let steps = m.undo.len();
        for word in ["C", "Ci", "Ciao"] {
            m.change_text(a, 0, |t| t.text = word.into());
        }
        assert_eq!(m.undo.len(), steps + 1);
        assert!(m.delete_text(a) && !m.delete_text(a));
    }

    #[test]
    fn music_follows_the_video_and_leaves_the_picture_alone() {
        let mut m = Montage::new(source(1, 10_000));
        m.set_song("a.mp3".into(), 200_000);
        assert!(m.edit.keeps_picture() && !m.edit.is_plain());
        assert_eq!(m.edit.estimate().0, 40.0);
        m.drag_music(Grip::Start, 2000);
        m.add(source(2, 5000));
        let song = |m: &Montage| m.edit.music.clone().unwrap().music;
        assert_eq!(m.edit.music_span(&song(&m)), (2000, 15_000));
        m.drag_music(Grip::End, 6000);
        m.drag_music(Grip::Whole, 0);
        assert_eq!((song(&m).start_ms, song(&m).end_ms), (0, Some(4000)));
        m.change_music(0, |m| m.percent = 80);
        m.set_song("b.mp3".into(), 1000);
        assert_eq!((song(&m).percent, song(&m).end_ms), (80, Some(4000)));
        m.delete_music();
        m.undo();
        assert_eq!(song(&m).path, PathBuf::from("b.mp3"));
    }

    #[test]
    fn the_job_says_what_is_shown() {
        let mut m = Montage::new(source(1, 10_000));
        assert!(m.edit.is_plain());
        assert_eq!(m.edit.estimate().0, 40.0);
        let id = m.edit.parts[0].id;
        m.trim_end(id, 5000);
        m.add(source(2, 4000));
        m.change(Kind::Other, |e| e.shape = 1);
        assert!(!m.edit.is_plain());
        let job = m.edit.job(0, 20, &Volumi { gioco: 100, microfono: 0, voci: 100 }, "b.mp4".into(), true);
        assert_eq!((job.pieces[0].end_ms, job.pieces[1].end_ms), (Some(5000), None));
        assert_eq!(job.pieces[1].volumes[1].percent, 0);
        assert_eq!(job.shape, Shape::Vertical(Framing { zoom: 0, position: 50 }));
        assert_eq!(job.size, ExportSize::MaxBytes(20_000_000));
        let (best, light) = m.edit.estimate();
        assert!(best > light && light > 0.0);
    }
}
