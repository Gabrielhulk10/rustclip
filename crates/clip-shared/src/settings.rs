use std::path::{Path, PathBuf};

use clip_core::{
    AudioConfig, AudioTrack, CaptureTarget, Codec, Command, Error, GameInfo, RateControl, ReplayLimits, Result,
    SaveOrigin, VideoConfig, TICKS_PER_SEC,
};
use serde::{Deserialize, Serialize};

const KEYFRAME_SECS: u32 = 2;
/// Bitrate of each audio track.
pub const AUDIO_KBPS: u32 = 160;
/// Memory for packets when the replay is on disk.
const DISK_MODE_RAM: usize = 16 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The window of the game being played. Nothing is recorded without a game.
    Game,
    /// The monitor in `Settings::monitor`.
    Monitor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub save: String,
    pub copy_last: String,
    pub record: String,
    pub microphone: String,
    /// Works only during a long recording.
    pub bookmark: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            save: "Alt+C".into(),
            copy_last: "Alt+D".into(),
            record: "Alt+V".into(),
            microphone: "Alt+M".into(),
            bookmark: "Alt+B".into(),
        }
    }
}

/// Clips that the app saves by itself, in the games that tell what happens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoClips {
    pub on: bool,
    pub kills: bool,
    /// Fewer kills than this in a row make no clip.
    pub min_kills: u32,
    pub wins: bool,
    pub goals: bool,
    pub deaths: bool,
    /// Rare moments: aces, steals, advancements.
    pub special: bool,
    /// Games where it stays off, by the names that the module for automatic clips uses.
    pub off_games: Vec<String>,
    /// Games whose settings the player agreed to change, because they say nothing otherwise. The same names.
    pub set_up_games: Vec<String>,
    /// Deletes the oldest automatic clips for good while all the clips take more than `Settings::max_storage_gb`.
    /// See `Library::old_auto_clips` for what is never touched.
    pub delete_old: bool,
}

impl Default for AutoClips {
    fn default() -> Self {
        Self {
            on: true,
            kills: true,
            min_kills: 1,
            wins: true,
            goals: true,
            deaths: false,
            special: true,
            off_games: Vec::new(),
            set_up_games: Vec::new(),
            delete_old: true,
        }
    }
}

/// Discord and its test versions.
const VOICE_APPS: [&str; 3] = ["discord", "discordptb", "discordcanary"];

/// The settings file. The window writes it, then sends `Command::ReloadConfig` to the engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Code of the language, as in the module for the languages. Empty is the language of Windows.
    pub language: String,
    pub replay_on: bool,
    pub replay_secs: u32,
    pub replay_on_disk: bool,
    /// 0 keeps the size of the source. (TOML has no empty value, so `None` would come back as the default.)
    pub height: u32,
    pub fps: u32,
    pub quality: Quality,
    pub discord_limit_mb: u32,
    pub microphone_on: bool,
    /// Endpoint id of the device (`IMMDevice::GetId`); `None` is the Windows default device.
    pub microphone: Option<String>,
    pub microphone_volume: u8,
    /// The voices of the friends on Discord are in the clips.
    pub voice_on: bool,
    /// From 0 to 100.
    pub voice_volume: u8,
    pub separate_tracks: bool,
    pub start_with_windows: bool,
    /// New versions of the app install themselves while nobody plays.
    pub auto_update: bool,
    pub notify: bool,
    pub sound: bool,
    pub clips_dir: PathBuf,
    /// Space for all the clips. Only `AutoClips::delete_old` acts on it. 0 is no limit.
    pub max_storage_gb: u32,
    pub source: Source,
    /// Device name such as `\\.\DISPLAY2`; `None` is the main monitor.
    pub monitor: Option<String>,
    pub hotkeys: Hotkeys,
    pub auto_clips: AutoClips,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: String::new(),
            replay_on: true,
            replay_secs: 60,
            replay_on_disk: true,
            height: 1080,
            fps: 60,
            quality: Quality::Medium,
            discord_limit_mb: 20,
            microphone_on: true,
            microphone: None,
            microphone_volume: 100,
            voice_on: true,
            voice_volume: 100,
            separate_tracks: true,
            start_with_windows: false,
            auto_update: true,
            notify: true,
            sound: true,
            clips_dir: crate::paths::default_clips_dir(),
            max_storage_gb: 50,
            source: Source::Game,
            monitor: None,
            hotkeys: Hotkeys::default(),
            auto_clips: AutoClips::default(),
        }
    }
}

impl Settings {
    /// Reads the file. A missing file gives the defaults. A damaged one does too, and is kept with a `.bad` ending.
    /// When the player's choices cannot be read, no clip is deleted: they may have said no, or set another limit.
    pub fn load(path: &Path) -> Self {
        let mut careful = Self::default();
        careful.auto_clips.delete_old = false;
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(_) => return careful,
        };
        match toml::from_str::<Self>(&text) {
            Ok(s) => s.clamped(),
            Err(_) => {
                let _ = std::fs::rename(path, path.with_extension("toml.bad"));
                careful
            }
        }
    }

    /// Replaces the file in one step, so a crash cannot leave half of it.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| Error::Other(e.to_string()))?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    fn clamped(mut self) -> Self {
        self.replay_secs = self.replay_secs.clamp(15, 600);
        self.fps = self.fps.clamp(15, 240);
        if self.height != 0 {
            self.height = self.height.clamp(360, 4320) & !1;
        }
        self.discord_limit_mb = self.discord_limit_mb.clamp(1, 10_000);
        self.microphone_volume = self.microphone_volume.min(100);
        self.voice_volume = self.voice_volume.min(100);
        self
    }

    /// `None` when old automatic clips must stay.
    pub fn storage_limit(&self) -> Option<u64> {
        (self.auto_clips.delete_old && self.max_storage_gb > 0).then(|| u64::from(self.max_storage_gb) << 30)
    }

    /// The quality, and a ceiling of about 25 Mbps at medium quality in 1920x1080 at 60 fps. Only busy pictures get
    /// there. Games full of small details, like Minecraft, looked coarse with 16.
    fn rate(&self) -> RateControl {
        let (level, max_millibits_per_pixel) = match self.quality {
            Quality::Low => (60, 80),
            Quality::Medium => (72, 200),
            Quality::High => (85, 320),
        };
        RateControl::Quality { level, max_millibits_per_pixel }
    }

    /// The most that is written each second while the replay runs, for a video of this size.
    pub fn bytes_per_sec(&self, video: (u32, u32)) -> u64 {
        let audio = AUDIO_KBPS * u32::try_from(self.audio_tracks().len()).unwrap_or(1);
        u64::from(self.rate().max_kbps(video, self.fps) + audio) * 1000 / 8
    }

    /// What to record now, or `None` when the source is the game and there is none.
    pub fn target(&self, game: Option<&GameInfo>) -> Option<CaptureTarget> {
        match self.source {
            Source::Game => game.map(|g| CaptureTarget::Window(g.window)),
            Source::Monitor => Some(CaptureTarget::Monitor(self.monitor.clone())),
        }
    }

    pub fn video_config(&self, target: CaptureTarget) -> VideoConfig {
        VideoConfig {
            target,
            height: (self.height != 0).then_some(self.height),
            fps: self.fps,
            // Plays everywhere, Discord's preview included.
            codec: Codec::H264,
            rate: self.rate(),
            keyframe_secs: KEYFRAME_SECS,
            show_cursor: true,
        }
    }

    fn audio_tracks(&self) -> Vec<AudioTrack> {
        let mut tracks = vec![AudioTrack::Mix];
        let voices = self.voice_on && self.voice_volume > 0;
        // Without the microphone and the voices the mix is already the game alone.
        if self.separate_tracks && (self.microphone_on || voices) {
            tracks.push(AudioTrack::Game);
            tracks.extend(self.microphone_on.then_some(AudioTrack::Microphone));
            // Last, so the others keep the place they have in older clips.
            tracks.extend(voices.then_some(AudioTrack::Voice));
        }
        tracks
    }

    pub fn audio_config(&self, game: Option<&GameInfo>) -> AudioConfig {
        AudioConfig {
            tracks: self.audio_tracks(),
            game_pid: game.map(|g| g.pid),
            voice_apps: VOICE_APPS.map(String::from).to_vec(),
            voice_volume: if self.voice_on { self.voice_volume } else { 0 },
            music_apps: Vec::new(),
            microphone: self.microphone.clone(),
            microphone_volume: if self.microphone_on { self.microphone_volume } else { 0 },
            kbps_per_track: AUDIO_KBPS,
            // In memory, uncompressed sound would take ten times the space.
            compress: !self.replay_on_disk,
        }
    }

    /// `video` is the size of the picture that is recorded.
    pub fn replay_limits(&self, video: (u32, u32)) -> ReplayLimits {
        let secs = self.replay_secs + KEYFRAME_SECS;
        let max_ram_bytes = if self.replay_on_disk {
            DISK_MODE_RAM
        } else {
            // Room for an encoder that goes a little over its ceiling.
            usize::try_from(self.bytes_per_sec(video) * u64::from(secs) * 5 / 4).unwrap_or(usize::MAX)
        };
        ReplayLimits { duration: i64::from(self.replay_secs) * TICKS_PER_SEC, max_ram_bytes }
    }

    pub fn bindings(&self) -> Vec<(String, Command)> {
        let h = &self.hotkeys;
        [
            (&h.save, Command::SaveReplay { origin: SaveOrigin::Hotkey }),
            (&h.copy_last, Command::CopyLastClip),
            (&h.record, Command::ToggleRecording),
            (&h.microphone, Command::ToggleMicrophone),
            (&h.bookmark, Command::AddBookmark { label: None }),
        ]
        .into_iter()
        .filter(|(keys, _)| !keys.trim().is_empty())
        .map(|(keys, command)| (keys.clone(), command))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ciak-{name}-{}.toml", std::process::id()))
    }

    #[test]
    fn saved_settings_come_back() {
        let path = temp("roundtrip");
        let s = Settings { replay_secs: 120, height: 0, source: Source::Monitor, ..Settings::default() };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        let named = Settings { monitor: Some(r"\\.\DISPLAY2".into()), ..s };
        named.save(&path).unwrap();
        assert_eq!(Settings::load(&path), named);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn old_files_get_defaults_for_new_settings() {
        let path = temp("partial");
        std::fs::write(&path, "fps = 30\nreplay_secs = 99999\n[hotkeys]\nsave = \"F8\"\n").unwrap();
        let s = Settings::load(&path);
        assert_eq!((s.fps, s.replay_secs, s.hotkeys.save.as_str()), (30, 600, "F8"));
        assert_eq!(s.hotkeys.record, "Alt+V");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn damaged_file_is_kept_aside() {
        let path = temp("damaged");
        std::fs::write(&path, "fps = = 3").unwrap();
        let read = Settings::load(&path);
        assert_eq!(read.storage_limit(), None, "deletes clips without knowing the limit");
        let mut expected = Settings::default();
        expected.auto_clips.delete_old = false;
        assert_eq!(read, expected);
        assert!(path.with_extension("toml.bad").exists());
        std::fs::remove_file(path.with_extension("toml.bad")).unwrap();
    }

    #[test]
    fn a_microphone_that_is_off_is_not_in_any_track() {
        for separate_tracks in [true, false] {
            let on = Settings { microphone_volume: 80, separate_tracks, ..Settings::default() };
            assert_eq!(on.audio_config(None).microphone_volume, 80);
            let off = Settings { microphone_on: false, ..on }.audio_config(None);
            // The mix has the microphone in it, unless its volume is 0.
            assert!(!off.tracks.contains(&AudioTrack::Microphone));
            assert_eq!(off.microphone_volume, 0);
        }
    }

    #[test]
    fn the_separate_tracks_are_those_that_are_on() {
        use AudioTrack::{Game, Microphone, Mix, Voice};
        let tracks = |separate_tracks, microphone_on, voice_on| {
            Settings { separate_tracks, microphone_on, voice_on, ..Settings::default() }.audio_tracks()
        };
        assert_eq!(tracks(true, true, true), [Mix, Game, Microphone, Voice]);
        assert_eq!(tracks(true, true, false), [Mix, Game, Microphone]);
        assert_eq!(tracks(true, false, true), [Mix, Game, Voice]);
        assert_eq!(tracks(true, false, false), [Mix]);
        assert_eq!(tracks(false, true, true), [Mix]);
    }

    #[test]
    fn the_voices_of_friends_can_be_lowered_and_turned_off() {
        let volume = |s: &Settings| s.audio_config(None).voice_volume;
        let s = Settings { voice_volume: 40, ..Settings::default() };
        assert_eq!((volume(&Settings::default()), volume(&s)), (100, 40));
        assert_eq!(volume(&Settings { voice_on: false, ..s.clone() }), 0);
        // The programs stay in the list: switched off, their voices must be taken out of the rest.
        assert!(!Settings { voice_on: false, ..s }.audio_config(None).voice_apps.is_empty());
        assert_eq!(Settings { voice_volume: 200, ..Settings::default() }.clamped().voice_volume, 100);
    }

    #[test]
    fn the_storage_limit_can_be_changed_and_turned_off() {
        let mut s = Settings { max_storage_gb: 2, ..Settings::default() };
        assert_eq!(s.storage_limit(), Some(2 << 30));
        s.max_storage_gb = 0;
        assert_eq!(s.storage_limit(), None);
        s.max_storage_gb = 2;
        s.auto_clips.delete_old = false;
        assert_eq!(s.storage_limit(), None);
    }

    #[test]
    fn rates_match_the_design() {
        let s = Settings::default();
        let normal = s.rate().max_kbps((1920, 1080), s.fps);
        assert!((24_500..=25_500).contains(&normal), "{normal}");
        // The same for each pixel on an ultrawide screen, also in memory.
        let wide = s.rate().max_kbps((2580, 1080), s.fps);
        assert!((33_000..=33_900).contains(&wide), "{wide}");
        assert_eq!(s.replay_limits((1920, 1080)).max_ram_bytes, 16 << 20);
        let ram = Settings { replay_on_disk: false, ..s.clone() };
        assert!(ram.replay_limits((2580, 1080)).max_ram_bytes > ram.replay_limits((1920, 1080)).max_ram_bytes);
        assert!(s.target(None).is_none());
    }
}
