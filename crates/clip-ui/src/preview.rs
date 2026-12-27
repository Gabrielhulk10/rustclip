//! What the editor needs from the clip that is open: the player, the strip of pictures and the waves. It all goes
//! away with this value.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use clip_core::{AudioTrack, Ticks, TICKS_PER_SEC};
use clip_media::{Frame, Player, PlayerEvent, Thumbnails};
use clip_shared::EditJob;
use slint::{Rgb8Pixel, SharedPixelBuffer};

/// Pictures in the strip.
pub const STRIP: usize = 10;
/// Columns in a wave.
const COLUMNS: usize = 160;
const STRIP_SIZE: (u32, u32) = (240, 100);

pub type Pixels = SharedPixelBuffer<Rgb8Pixel>;

/// Called on other threads.
pub enum Part {
    /// There is a new picture to take with [`Shown::take`].
    Frame,
    Ended,
    Failed(String),
    Tracks(Vec<AudioTrack>),
    Strip(usize, Pixels),
    Wave(AudioTrack, Vec<i32>),
}

/// The last picture of the player. A slow window skips the ones in between instead of falling behind.
#[derive(Default, Clone)]
pub struct Shown(Arc<Mutex<Option<(f32, Pixels)>>>);

impl Shown {
    /// Says whether the window has to be told: it already knows when the last picture is still here.
    fn put(&self, frame: &Frame) -> bool {
        let picture = (seconds(frame.pts), pixels(frame));
        self.0.lock().unwrap_or_else(PoisonError::into_inner).replace(picture).is_none()
    }

    /// Position in seconds, and picture.
    pub fn take(&self) -> Option<(f32, Pixels)> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

pub struct Preview {
    pub shown: Shown,
    player: Option<Player>,
    closed: Arc<AtomicBool>,
}

impl Preview {
    /// The picture of the player fits in `size`.
    pub fn open(path: &Path, size: (u32, u32), on_part: impl Fn(Part) + Send + Clone + 'static) -> Self {
        let preview = Self::play(on_part.clone(), |event| Player::open(path, size, event));
        let (path, stop) = (path.to_owned(), preview.closed.clone());
        std::thread::spawn(move || timeline(&path, &stop, on_part));
        preview
    }

    /// Only to watch: without strip and waves.
    pub fn watch(path: &Path, size: (u32, u32), on_part: impl Fn(Part) + Send + Clone + 'static) -> Self {
        Self::play(on_part, |event| Player::open(path, size, event))
    }

    /// The montage as it will be exported.
    pub fn open_edit(job: &EditJob, size: (u32, u32), on_part: impl Fn(Part) + Send + Clone + 'static) -> Self {
        Self::play(on_part, |event| Player::open_edit(job, size, event))
    }

    fn play(
        on_part: impl Fn(Part) + Send + Clone + 'static,
        open: impl FnOnce(Box<dyn FnMut(PlayerEvent) + Send>) -> clip_core::Result<Player>,
    ) -> Self {
        let shown = Shown::default();
        let closed = Arc::<AtomicBool>::default();
        let (frames, tell) = (shown.clone(), on_part.clone());
        let event = move |event| match event {
            PlayerEvent::Frame(frame) => {
                if frames.put(&frame) {
                    tell(Part::Frame);
                }
            }
            PlayerEvent::Ended => tell(Part::Ended),
            PlayerEvent::Failed(reason) => tell(Part::Failed(reason)),
        };
        let player = match open(Box::new(event)) {
            Ok(player) => Some(player),
            Err(e) => {
                on_part(Part::Failed(e.to_string()));
                None
            }
        };
        Self { shown, player, closed }
    }

    pub fn player(&self) -> Option<&Player> {
        self.player.as_ref()
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        // It waits for the end of the player's thread, which may be opening the file: not on the window's thread.
        let player = self.player.take();
        std::thread::spawn(move || {
            drop(player);
            // By then the window has let go of the last pictures too.
            std::thread::sleep(std::time::Duration::from_secs(1));
            crate::windows_api::give_back();
        });
    }
}

/// Strip and waves. What cannot be read stays empty: the clip can still be cut.
pub fn timeline(path: &Path, closed: &AtomicBool, on_part: impl Fn(Part)) {
    let Ok(info) = clip_media::clip_info(path) else { return };
    on_part(Part::Tracks(info.audio.clone()));
    let open = || !closed.load(Ordering::Relaxed);
    if let Ok(mut pictures) = Thumbnails::open(path, STRIP_SIZE) {
        for i in 0..STRIP {
            if !open() {
                return;
            }
            // The middle of its part of the strip.
            let at = info.duration * (2 * i as Ticks + 1) / (2 * STRIP as Ticks);
            if let Ok(Some(frame)) = pictures.at(at, false) {
                on_part(Part::Strip(i, pixels(&frame)));
            }
        }
    }
    for kind in [AudioTrack::Game, AudioTrack::Microphone, AudioTrack::Voice] {
        let Some(track) = position(&info.audio, kind) else { continue };
        if !open() {
            return;
        }
        if let Ok(peaks) = clip_media::peaks(path, track.into(), COLUMNS) {
            on_part(Part::Wave(kind, wave(&peaks)));
        }
    }
}

/// Where a track is among the audio tracks of the file. A clip with one track has only the mix, which then answers
/// to the controls of the game.
pub fn position(tracks: &[AudioTrack], kind: AudioTrack) -> Option<u8> {
    if tracks.len() == 1 {
        return (kind == AudioTrack::Game).then_some(0);
    }
    tracks.iter().position(|t| *t == kind).and_then(|i| u8::try_from(i).ok())
}

/// Heights from 0 to 100. The root lifts quiet sounds, which would be invisible.
fn wave(peaks: &[f32]) -> Vec<i32> {
    peaks.iter().map(|p| (p.clamp(0.0, 1.0).sqrt() * 100.0).round() as i32).collect()
}

/// Nobody spoke, or Discord was closed.
pub fn is_silent(wave: &[i32]) -> bool {
    wave.iter().all(|height| *height <= 1)
}

fn pixels(frame: &Frame) -> Pixels {
    let mut picture = Pixels::new(frame.width, frame.height);
    for (to, from) in picture.make_mut_slice().iter_mut().zip(frame.bgra.chunks_exact(4)) {
        *to = Rgb8Pixel { r: from[2], g: from[1], b: from[0] };
    }
    picture
}

pub fn ticks(seconds: f32) -> Ticks {
    (f64::from(seconds.max(0.0)) * TICKS_PER_SEC as f64) as Ticks
}

fn seconds(ticks: Ticks) -> f32 {
    (ticks as f64 / TICKS_PER_SEC as f64) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_are_found_by_kind() {
        use AudioTrack::*;
        assert_eq!(position(&[Mix, Game, Microphone], Microphone), Some(2));
        assert_eq!(position(&[Mix, Game], Microphone), None);
        assert_eq!((position(&[Mix], Game), position(&[Mix], Microphone)), (Some(0), None));
        assert_eq!(position(&[], Game), None);
    }

    #[test]
    fn waves_go_from_0_to_100() {
        assert_eq!(wave(&[0.0, 0.25, 1.0, 1.5]), [0, 50, 100, 100]);
    }

    #[test]
    fn colours_keep_their_place() {
        let frame = Frame { width: 1, height: 1, pts: 0, bgra: vec![1, 2, 3, 255] };
        assert_eq!(pixels(&frame).as_slice(), [Rgb8Pixel { r: 3, g: 2, b: 1 }]);
    }
}
