//! The page of the montage: shows [`Montage`] in the window and applies what the person does.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clip_core::{AudioTrack, TICKS_PER_SEC};
use clip_lang::t;
use clip_shared::{Text, TextMotion, TextStyle};
use slint::{ComponentHandle, Image, Model, ModelRc, Timer, TimerMode, VecModel};

use crate::app::{on_window, App};
use crate::montage::{Edit, Grip, Kind, Montage, Source, KINDS};
use crate::preview::{self, Part, Preview};
use crate::{windows_api, Anteprima, Brano, Esempi, Finestra, Montaggio, Pezzo, Scritta, Volumi};

/// Opening the preview again takes a moment: wait until the person stops dragging.
const REST: Duration = Duration::from_millis(150);

// In the order of the window.
const COLORS: [[u8; 3]; 6] =
    [[255, 255, 255], [255, 226, 112], [59, 214, 134], [255, 107, 107], [103, 184, 214], [214, 158, 255]];
const FONTS: [&str; 6] = ["Segoe UI", "Impact", "Arial Black", "Trebuchet MS", "Consolas", "Georgia"];
const STYLES: [TextStyle; 3] = [TextStyle::Plain, TextStyle::Outline, TextStyle::Box];
const MOTIONS: [TextMotion; 3] = [TextMotion::None, TextMotion::Fade, TextMotion::Rise];

/// What the timeline draws for a clip. It is filled while it is on screen.
#[derive(Clone)]
struct Drawing {
    strip: Rc<VecModel<Image>>,
    game: Rc<VecModel<i32>>,
    microphone: Rc<VecModel<i32>>,
    voices: Rc<VecModel<i32>>,
}

#[derive(Default)]
pub struct Page {
    /// Stays when the page closes: the same clip goes on from here.
    montage: RefCell<Option<Montage>>,
    open: Cell<bool>,
    volumes: RefCell<Volumi>,
    pieces: Rc<VecModel<Pezzo>>,
    texts: Rc<VecModel<Scritta>>,
    drawings: RefCell<HashMap<i32, Drawing>>,
    /// Stops the threads that make the drawings.
    closed: RefCell<Arc<AtomicBool>>,
    refresh: Timer,
}

impl Page {
    pub fn close(&self) {
        self.open.set(false);
        self.refresh.stop();
        self.closed.take().store(true, Ordering::Relaxed);
        self.pieces.set_vec(Vec::new());
        self.texts.set_vec(Vec::new());
        self.drawings.borrow_mut().clear();
    }

    pub fn is_open(&self) -> bool {
        self.open.get()
    }

    /// Clip it was started from, montage, and volumes of the tracks.
    pub fn current(&self) -> Option<(i32, Edit, Volumi)> {
        self.montage.borrow().as_ref().map(|m| (m.origin, m.edit.clone(), self.volumes.borrow().clone()))
    }

    /// Audio tracks of a clip, if it is in the montage on screen.
    pub fn tracks(&self, clip: i32) -> Option<Vec<AudioTrack>> {
        let montage = self.montage.borrow();
        let part = montage.as_ref().filter(|_| self.is_open())?.edit.parts.iter().find(|p| p.source.clip == clip)?;
        Some(part.source.tracks.clone())
    }
}

pub fn connect(window: &Finestra, app: &Rc<App>) {
    let page = window.global::<Montaggio>();
    page.set_pezzi(ModelRc::from(app.montage.pieces.clone()));
    page.set_scritte(ModelRc::from(app.montage.texts.clone()));
    macro_rules! on {
        ($set:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {
            page.$set({
                let weak = Rc::downgrade(app);
                move |$($arg),*| {
                    if let Some($app) = weak.upgrade() {
                        $body;
                    }
                }
            });
        };
    }
    on!(on_apri, |app, id| app.open_montage(id));
    on!(on_comincia, |app| app.with_montage(Montage::rest));
    on!(on_inizio_pezzo, |app, id, at| {
        app.change_montage(|m| m.trim_start(id, ms(at)));
        app.show_edge(id, false);
    });
    on!(on_fine_pezzo, |app, id, at| {
        app.change_montage(|m| m.trim_end(id, ms(at)));
        app.show_edge(id, true);
    });
    on!(on_dividi, |app, at| app.split(ms(at)));
    on!(on_elimina, |app, id| app.change_montage(|m| m.delete(id)));
    on!(on_sposta, |app, id, place| app.change_montage(|m| m.move_to(id, usize::try_from(place).unwrap_or(0))));
    on!(on_aggiungi, |app, clip| app.add_to_montage(clip));
    on!(on_transizione, |app, id, kind| {
        let kind = KINDS.get(kind as usize).copied().unwrap_or_default();
        app.change_montage(|m| m.set_transition(id, kind));
    });
    on!(on_cambia_durata, |app, id| {
        if let Some(w) = app.window() {
            let length = ms(w.global::<Montaggio>().get_durata_transizione()) as u32;
            app.change_montage(|m| m.set_transition_length(id, length));
        }
    });
    on!(on_cambia_formato, |app| app.read_shape(Kind::Other));
    on!(on_cambia_inquadratura, |app| app.read_shape(Kind::Framing));
    on!(on_cambia_nero, |app| {
        if let Some(w) = app.window() {
            let page = w.global::<Montaggio>();
            let (fade_in, fade_out) = (ms(page.get_dal_nero()) as u32, ms(page.get_al_nero()) as u32);
            app.change_montage(|m| m.change(Kind::Fades, |e| (e.fade_in, e.fade_out) = (fade_in, fade_out)));
        }
    });
    on!(on_aggiungi_scritta, |app, at| {
        let id = app.with_montage(|m| m.add_text(ms(at)));
        app.show_new(3, id);
    });
    on!(on_duplica_scritta, |app, id| {
        let id = app.with_montage(|m| m.duplicate_text(id)).flatten();
        app.show_new(3, id);
    });
    on!(on_elimina_scritta, |app, id| app.change_montage(|m| m.delete_text(id)));
    on!(on_cambia_scritta, |app, what| app.read_text(what));
    on!(on_cambia_brano, |app, what| app.read_song(what));
    on!(on_tira, |app, id, grip, at| {
        let grip = [Grip::Whole, Grip::Start, Grip::End][grip.clamp(0, 2) as usize];
        app.change_montage(|m| if id == 0 { m.drag_music(grip, ms(at)) } else { m.drag_text(id, grip, ms(at)) });
    });
    on!(on_scegli_musica, |app| app.pick_song());
    on!(on_togli_musica, |app| {
        app.change_montage(|m| m.delete_music());
        if let Some(w) = app.window() {
            w.global::<Montaggio>().set_scelta(0);
        }
    });
    on!(on_annulla, |app| app.change_montage(|m| {
        m.undo();
        true
    }));
    on!(on_ripeti, |app| app.change_montage(|m| {
        m.redo();
        true
    }));
    on!(on_volumi, |app, chosen| {
        if app.montage.volumes.replace(chosen.clone()) != chosen && app.montage.is_open() {
            app.refresh_montage();
        }
    });
    on!(on_esporta, |app, profile, copy| {
        if app.library.is_none() {
            app.say(t("Prova: l'esportazione arriva con il motore"));
        } else {
            app.export_montage(profile, copy);
        }
    });
    let weak: Weak<App> = Rc::downgrade(app);
    page.on_posto(move |id, at| weak.upgrade().map_or(0, |app| app.place(id, ms(at))));
}

fn ms(seconds: f32) -> u64 {
    (f64::from(seconds.max(0.0)) * 1000.0).round() as u64
}

fn seconds(ms: u64) -> f32 {
    ms as f32 / 1000.0
}

/// Changes only the rows that are different.
fn show_rows<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    if model.row_count() != rows.len() {
        return model.set_vec(rows);
    }
    for (i, row) in rows.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&row) {
            model.set_row_data(i, row);
        }
    }
}

impl App {
    fn with_montage<T>(&self, f: impl FnOnce(&mut Montage) -> T) -> Option<T> {
        self.montage.montage.borrow_mut().as_mut().map(f)
    }

    fn open_montage(&self, id: i32) {
        self.close_preview();
        let Some(w) = self.window() else { return };
        let page = w.global::<Montaggio>();
        let clips = self.clips.borrow().iter().map(|c| crate::Clip { anteprima: Image::default(), ..c.clone() }).collect::<Vec<_>>();
        page.set_clip(ModelRc::new(VecModel::from(clips)));
        let resumed = self.montage.montage.borrow().as_ref().is_some_and(|m| m.origin == id);
        if !resumed {
            let source = self.source(id);
            *self.montage.montage.borrow_mut() = source.map(Montage::new);
        }
        if self.montage.montage.borrow().is_none() {
            return self.say(t("La clip non si legge: il file è stato spostato?"));
        }
        self.montage.open.set(true);
        self.show_montage();
        self.refresh_montage();
    }

    /// What the montage needs to know about a clip. `None` if its file cannot be read.
    fn source(&self, id: i32) -> Option<Source> {
        let clip = self.clips.borrow().iter().find(|c| c.id == id).cloned()?;
        let source = |path, length, tracks, size, fps| Source {
            clip: id,
            path,
            name: clip.titolo.to_string(),
            length,
            megabytes: clip.mb,
            tracks,
            size,
            fps,
        };
        if self.library.is_none() {
            let tracks = vec![AudioTrack::Mix, AudioTrack::Game, AudioTrack::Microphone, AudioTrack::Voice];
            return Some(source(PathBuf::new(), ms(clip.secondi), tracks, (1920, 1080), 60));
        }
        let path = self.records.borrow().get(&id)?.path.clone();
        let info = clip_media::clip_info(&path).ok()?;
        let length = u64::try_from(info.duration / (TICKS_PER_SEC / 1000)).ok()?;
        Some(source(path, length, info.audio, (info.width, info.height), info.fps))
    }

    /// Applies a change and shows it. `f` says whether there was one.
    fn change_montage(&self, f: impl FnOnce(&mut Montage) -> bool) {
        if self.with_montage(f) == Some(true) {
            self.show_montage();
            self.refresh_montage();
        }
    }

    fn split(&self, at: u64) {
        match self.with_montage(|m| m.split(at)).flatten() {
            Some(id) => {
                if let Some(w) = self.window() {
                    let page = w.global::<Montaggio>();
                    page.set_quale(id);
                    page.set_scelta(1);
                }
                self.show_montage();
                self.refresh_montage();
            }
            None => self.say(t("Troppo vicino a un bordo: sposta il cursore e riprova")),
        }
    }

    fn add_to_montage(&self, clip: i32) {
        let Some(source) = self.source(clip) else {
            return self.say(t("La clip non si legge: il file è stato spostato?"));
        };
        let id = self.with_montage(|m| m.add(source));
        self.show_new(1, id);
    }

    /// Shows the montage with something just added, already chosen.
    fn show_new(&self, kind: i32, id: Option<i32>) {
        if let (Some(w), Some(id)) = (self.window(), id) {
            let page = w.global::<Montaggio>();
            page.set_quale(id);
            page.set_scelta(kind);
        }
        self.show_montage();
        self.refresh_montage();
    }

    fn read_text(&self, what: i32) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Montaggio>();
        let shown = page.get_scritta();
        let pick = |i: i32| usize::try_from(i).unwrap_or(0);
        self.change_montage(|m| {
            m.change_text(page.get_quale(), what, |t| {
                t.text = shown.testo.to_string();
                (t.x, t.y) = (shown.x.round() as u16, shown.y.round() as u16);
                t.size = shown.grandezza.round() as u16;
                t.color = COLORS[pick(shown.colore).min(5)];
                t.style = STYLES[pick(shown.stile).min(2)];
                t.motion = MOTIONS[pick(shown.movimento).min(2)];
                t.font = FONTS[pick(shown.carattere).min(5)].into();
            })
        });
    }

    fn read_song(&self, what: i32) {
        let Some(w) = self.window() else { return };
        let shown = w.global::<Montaggio>().get_brano();
        self.change_montage(|m| {
            m.change_music(what, |m| {
                m.percent = shown.volume.round().clamp(0.0, 200.0) as u8;
                m.from_ms = ms(shown.da);
                (m.fade_in_ms, m.fade_out_ms) = (ms(shown.entra) as u32, ms(shown.esce) as u32);
                (m.repeat, m.duck) = (shown.ripeti, shown.abbassa);
            })
        });
    }

    fn pick_song(&self) {
        if self.library.is_none() {
            self.set_song("Notturno sintetico.mp3".into(), 187_000);
            return;
        }
        let owner = self.handle();
        // Its own thread, because the dialog waits for the person.
        std::thread::spawn(move || {
            windows_api::init_com();
            let Some(path) = windows_api::pick_song(owner) else { return };
            // Another one: the reader wants COM in its own way.
            let song = std::thread::spawn(move || (clip_media::song_length(&path), path)).join();
            on_window(move |app| match song {
                Ok((Ok(length), path)) => app.set_song(path, (length / (TICKS_PER_SEC / 1000)) as u64),
                Ok((Err(e), _)) => {
                    eprintln!("music: {e}");
                    app.say(t("Questa musica non si apre: prova con un MP3, M4A, WAV, FLAC o WMA"));
                }
                Err(_) => {}
            });
        });
    }

    fn set_song(&self, path: PathBuf, length: u64) {
        // The page may have been closed in the meantime.
        if self.montage.is_open() {
            self.change_montage(|m| m.set_song(path, length));
        }
    }

    fn read_shape(&self, kind: Kind) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Montaggio>();
        let percent = |v: f32| v.round().clamp(0.0, 100.0) as u8;
        let framing = clip_shared::Framing { zoom: percent(page.get_zoom()), position: percent(page.get_posizione()) };
        let shape = page.get_formato();
        self.change_montage(|m| m.change(kind, |e| (e.shape, e.framing) = (shape, framing)));
    }

    /// The place in the order of a part dropped at `at`.
    fn place(&self, id: i32, at: u64) -> i32 {
        self.with_montage(|m| {
            let spans = m.edit.spans();
            let before = |(p, s): (&crate::montage::Part, &crate::montage::Span)| p.id != id && (s.start + s.end) / 2 < at;
            m.edit.parts.iter().zip(&spans).filter(|x| before(*x)).count() as i32
        })
        .unwrap_or(0)
    }

    /// Moves the playback to the edge that is being dragged.
    fn show_edge(&self, id: i32, end: bool) {
        let at = self.with_montage(|m| {
            let i = m.edit.parts.iter().position(|p| p.id == id)?;
            let span = m.edit.spans()[i];
            Some(if end { span.end.saturating_sub(20) } else { span.start + span.overlap })
        });
        if let (Some(w), Some(at)) = (self.window(), at.flatten()) {
            w.global::<Anteprima>().set_testa(seconds(at));
        }
    }

    fn show_montage(&self) {
        let (Some(w), Some((_, edit, _))) = (self.window(), self.montage.current()) else { return };
        let page = w.global::<Montaggio>();
        let mut shown = Vec::with_capacity(edit.parts.len());
        for (part, span) in edit.parts.iter().zip(edit.spans()) {
            let drawing = self.drawing(&w, &part.source);
            shown.push(Pezzo {
                id: part.id,
                nome: part.source.name.as_str().into(),
                inizio: seconds(span.start),
                durata: seconds(span.end - span.start),
                sovrapposto: seconds(span.overlap),
                da: seconds(part.start),
                intera: seconds(part.source.length.max(1)),
                transizione: KINDS.iter().position(|k| *k == part.transition.kind).unwrap_or(0) as i32,
                pellicola: ModelRc::from(drawing.strip),
                onda_gioco: ModelRc::from(drawing.game),
                onda_microfono: ModelRc::from(drawing.microphone),
                onda_voci: ModelRc::from(drawing.voices),
            });
        }
        let length = seconds(edit.length());
        page.set_durata(length);
        page.set_somma(shown.iter().map(|p| p.durata).sum());
        // The rows stay the same while dragging: new ones would drop the mouse.
        show_rows(&self.montage.pieces, shown);
        let (best, light) = edit.estimate();
        page.set_mb(best);
        page.set_mb_leggera(light);
        page.set_semplice(edit.keeps_picture());
        page.set_si_annulla(self.with_montage(|m| m.can_undo()) == Some(true));
        page.set_si_ripete(self.with_montage(|m| m.can_redo()) == Some(true));
        page.set_formato(edit.shape);
        page.set_zoom(edit.framing.zoom.into());
        page.set_posizione(edit.framing.position.into());
        page.set_dal_nero(edit.fade_in as f32 / 1000.0);
        page.set_al_nero(edit.fade_out as f32 / 1000.0);
        // What was chosen may be gone, or be the first now, which has no transition.
        let chosen = edit.parts.iter().position(|p| p.id == page.get_quale());
        match (page.get_scelta(), chosen) {
            (1 | 2, None) | (2, Some(0)) => page.set_scelta(0),
            (3, _) if !edit.texts.iter().any(|t| t.id == page.get_quale()) => page.set_scelta(0),
            _ => {}
        }
        self.show_transition(&page, &edit);
        self.show_texts(&page, &edit);
        self.show_voices();
        page.set_con_musica(edit.music.is_some());
        if let Some(song) = &edit.music {
            let (start, end) = edit.music_span(&song.music);
            page.set_brano(Brano {
                nome: song.music.path.file_name().unwrap_or_default().to_string_lossy().as_ref().into(),
                inizio: seconds(start),
                durata: seconds(end - start),
                da: seconds(song.music.from_ms),
                intera: seconds(song.length),
                volume: song.music.percent.into(),
                entra: song.music.fade_in_ms as f32 / 1000.0,
                esce: song.music.fade_out_ms as f32 / 1000.0,
                ripeti: song.music.repeat,
                abbassa: song.music.duck,
            });
        }
        let playback = w.global::<Anteprima>();
        if playback.get_testa() > length {
            playback.set_testa(length);
        }
    }

    fn show_texts(&self, page: &Montaggio, edit: &Edit) {
        let rows = edit.text_rows();
        page.set_righe(rows.iter().max().map_or(0, |r| r + 1) as i32);
        let shown = |text: &Text, id, row: usize| {
            let (start, end) = edit.text_span(text);
            let index = |i: Option<usize>| i.unwrap_or(0) as i32;
            Scritta {
                id,
                testo: text.text.as_str().into(),
                inizio: seconds(start),
                durata: seconds(end - start),
                riga: row as i32,
                x: text.x.into(),
                y: text.y.into(),
                grandezza: text.size.into(),
                colore: index(COLORS.iter().position(|c| *c == text.color)),
                stile: index(STYLES.iter().position(|s| *s == text.style)),
                movimento: index(MOTIONS.iter().position(|m| *m == text.motion)),
                carattere: index(FONTS.iter().position(|f| *f == text.font)),
            }
        };
        let texts: Vec<_> = edit.texts.iter().zip(rows).map(|(t, row)| shown(&t.text, t.id, row)).collect();
        if let Some(text) = texts.iter().find(|t| t.id == page.get_quale()) {
            page.set_scritta(text.clone());
        }
        show_rows(&self.montage.texts, texts);
    }

    fn show_transition(&self, page: &Montaggio, edit: &Edit) {
        if let Some(part) = edit.parts.iter().find(|p| p.id == page.get_quale()) {
            page.set_durata_transizione(part.transition.ms.max(200) as f32 / 1000.0);
        }
    }

    /// Strip and waves of a clip: starts to make them the first time.
    fn drawing(&self, w: &Finestra, source: &Source) -> Drawing {
        if let Some(drawing) = self.montage.drawings.borrow().get(&source.clip) {
            return drawing.clone();
        }
        let picture = self.clips.borrow().iter().find(|c| c.id == source.clip).map(|c| c.anteprima.clone());
        let drawing = Drawing {
            strip: Rc::new(VecModel::from(vec![picture.unwrap_or_default(); preview::STRIP])),
            game: Rc::default(),
            microphone: Rc::default(),
            voices: Rc::default(),
        };
        self.montage.drawings.borrow_mut().insert(source.clip, drawing.clone());
        if self.library.is_none() {
            let samples = w.global::<Esempi>();
            drawing.game.set_vec(samples.get_onda_gioco().iter().collect::<Vec<_>>());
            drawing.microphone.set_vec(samples.get_onda_microfono().iter().collect::<Vec<_>>());
            drawing.voices.set_vec(samples.get_onda_voci().iter().collect::<Vec<_>>());
            return drawing;
        }
        let (path, clip, closed) = (source.path.clone(), source.clip, self.montage.closed.borrow().clone());
        std::thread::spawn(move || {
            let stop = closed.clone();
            preview::timeline(&path, &stop, |part| {
                let closed = closed.clone();
                on_window(move |app| {
                    if !closed.load(Ordering::Relaxed) {
                        app.draw(clip, part);
                    }
                });
            });
        });
        drawing
    }

    fn draw(&self, clip: i32, part: Part) {
        let drawings = self.montage.drawings.borrow();
        let Some(drawing) = drawings.get(&clip) else { return };
        match part {
            Part::Strip(i, pixels) => drawing.strip.set_row_data(i, Image::from_rgb8(pixels)),
            Part::Wave(AudioTrack::Microphone, wave) => drawing.microphone.set_vec(wave),
            Part::Wave(AudioTrack::Voice, wave) => {
                drawing.voices.set_vec(wave);
                drop(drawings);
                self.show_voices();
            }
            Part::Wave(_, wave) => drawing.game.set_vec(wave),
            _ => {}
        }
    }

    /// The voices of the friends have a line when a clip has their track, grey when nobody speaks in any.
    fn show_voices(&self) {
        let (Some(w), Some((_, edit, _))) = (self.window(), self.montage.current()) else { return };
        let page = w.global::<Montaggio>();
        let drawings = self.montage.drawings.borrow();
        let mut with_voices = edit.parts.iter().filter(|p| p.source.tracks.contains(&AudioTrack::Voice)).peekable();
        page.set_voci(with_voices.peek().is_some());
        // An empty wave is still being read.
        page.set_voci_silenziose(with_voices.all(|p| {
            let wave: Vec<i32> = drawings.get(&p.source.clip).map(|d| d.voices.iter().collect()).unwrap_or_default();
            !wave.is_empty() && preview::is_silent(&wave)
        }));
        page.set_tracce_separate(edit.parts.iter().any(|p| p.source.tracks.len() > 1));
    }

    /// Opens the preview again, once the changes stop.
    fn refresh_montage(&self) {
        if self.library.is_some() {
            self.montage.refresh.start(TimerMode::SingleShot, REST, || on_window(|app| app.play_montage()));
        }
    }

    fn play_montage(&self) {
        let (Some(w), Some((_, edit, volumes)), true) = (self.window(), self.montage.current(), self.montage.is_open())
        else {
            return;
        };
        let Some(size) = App::preview_size(&w) else { return self.refresh_montage() };
        let number = self.preview_number.get() + 1;
        self.preview_number.set(number);
        let job = edit.job(1, 0, &volumes, PathBuf::new(), false);
        let part = move |part| on_window(move |app| app.preview_part(number, part));
        let playback = w.global::<Anteprima>();
        let preview = Preview::open_edit(&job, size, part);
        if let Some(player) = preview.player() {
            player.seek(preview::ticks(playback.get_testa()));
            if playback.get_in_corso() {
                player.play();
            }
        }
        *self.preview.borrow_mut() = Some(preview);
    }
}
