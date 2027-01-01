//! What the window does. Everything here runs on the window's thread.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::rc::Rc;
use std::time::Duration;

use clip_core::{AudioTrack, Command, Event, OpenTarget, SaveOrigin};
use clip_lang::{say, t};
use clip_shared::{paths, Client, ExportProgress, Library, NewClip, ServerProcess, Settings, APP_NAME};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel};

use crate::list::{select, Query};
use crate::preferences::{self, Choices};
use crate::preview::{self, Part, Preview};
use crate::thumbs::{Loader, Picture};
use crate::{export, format, montage_page, social, windows_api, Anteprima, Clip, Finestra, Preferenze, Segnalibro, Taglio};

/// Set by `dal-vivo.ps1`: sample clips, no files, no engine.
const SAMPLES: &str = "CIAK_ESEMPI";
/// Enough for the editor to be drawn once. On a busy PC it can take longer.
const LAYOUT: Duration = Duration::from_millis(50);
/// A little more than the pause after which the player rests.
const RESTING: Duration = Duration::from_secs(31);
/// Opened only when the person presses the button in the settings.
const DONATIONS: &str = "https://ko-fi.com/gabrielhulk10";

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Runs `f` on the window's thread, from any other.
pub fn on_window(f: impl FnOnce(&App) + Send + 'static) {
    // Fails only when the window is already closing.
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = APP.with_borrow(Clone::clone) {
            f(&app);
        }
    });
}

struct Export {
    child: Child,
    /// The clip it comes from.
    id: i32,
    copy: bool,
    length: Duration,
    finished: bool,
}

pub enum Question {
    /// Automatic clips in a game whose settings have to change.
    SetUp { id: String, name: String },
    /// These settings would delete `count` clips for good. They are not saved yet.
    DeleteOld { gb: u32, count: usize, bytes: u64 },
    /// Nothing to answer, only to read.
    Restart { name: String },
    Social(social::Sure),
}

pub struct App {
    window: slint::Weak<Finestra>,
    /// `None` with the sample clips.
    pub library: Option<Library>,
    pub clips: RefCell<Vec<Clip>>,
    pub records: RefCell<HashMap<i32, clip_shared::Clip>>,
    /// Saved while the window is open: marked as new.
    new: RefCell<HashSet<PathBuf>>,
    deleted: RefCell<Option<(Clip, f32)>>,
    settings: RefCell<Settings>,
    choices: RefCell<Choices>,
    saving: Timer,
    client: RefCell<Option<Client>>,
    /// The program behind `client`.
    engine: RefCell<Option<ServerProcess>>,
    /// The engine was closed while an export was running: the window follows it at the end.
    leaving: Cell<bool>,
    connecting: Timer,
    loader: RefCell<Option<Loader>>,
    /// Files without a picture, so that they are not tried again.
    no_picture: RefCell<HashSet<i32>>,
    in_view: Cell<(i32, i32)>,
    export: RefCell<Option<Export>>,
    /// The clip open in the editor.
    pub preview: RefCell<Option<Preview>>,
    /// The clip to show as soon as the editor has a size, with its number.
    to_show: Cell<Option<(i32, u32)>>,
    /// Grows with every clip opened: what was meant for the ones before is thrown away.
    pub preview_number: Cell<u32>,
    /// Audio tracks of the clip in the editor.
    tracks: RefCell<Vec<AudioTrack>>,
    volumes_waiting: Timer,
    resizing: Timer,
    /// Starts again at every picture.
    resting: Timer,
    pub montage: montage_page::Page,
    pub social: social::Page,
    /// The first one is on screen.
    questions: RefCell<VecDeque<Question>>,
    /// Games already asked about since the window opened: the engine may repeat itself.
    asked: RefCell<HashSet<String>>,
}

/// `--open library`, `--open settings` or `--open clip <path>`.
pub fn target(mut args: impl Iterator<Item = String>) -> OpenTarget {
    while let Some(arg) = args.next() {
        if arg == "--open" {
            return match (args.next().as_deref(), args.next()) {
                (Some("settings"), _) => OpenTarget::Settings,
                (Some("clip"), Some(path)) => OpenTarget::Clip(path.into()),
                _ => OpenTarget::Library,
            };
        }
    }
    OpenTarget::Library
}

pub fn program(name: &str) -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join(name)).filter(|p| p.is_file())
}

pub fn start(window: &Finestra, open: &OpenTarget) {
    let samples = std::env::var_os(SAMPLES).is_some();
    let library = if samples { None } else { Some(Library::open(&paths::library_file())) };
    let mut problem = None;
    let library = library.and_then(|l| l.map_err(|e| problem = Some(e.to_string())).ok());
    let app = Rc::new(App {
        window: window.as_weak(),
        library,
        clips: RefCell::default(),
        records: RefCell::default(),
        new: RefCell::default(),
        deleted: RefCell::default(),
        settings: RefCell::new(Settings::default()),
        choices: RefCell::default(),
        saving: Timer::default(),
        client: RefCell::default(),
        engine: RefCell::default(),
        leaving: Cell::default(),
        connecting: Timer::default(),
        loader: RefCell::default(),
        no_picture: RefCell::default(),
        in_view: Cell::new((0, 12)),
        export: RefCell::default(),
        preview: RefCell::default(),
        to_show: Cell::default(),
        preview_number: Cell::default(),
        tracks: RefCell::default(),
        volumes_waiting: Timer::default(),
        resizing: Timer::default(),
        resting: Timer::default(),
        montage: Default::default(),
        social: Default::default(),
        questions: RefCell::default(),
        asked: RefCell::default(),
    });
    APP.set(Some(app.clone()));
    connect_callbacks(window, &app, samples);
    montage_page::connect(window, &app);
    if !samples {
        social::connect(window, &app);
    }

    window.set_esempi(samples);
    if samples {
        speak("");
        *app.clips.borrow_mut() = window.get_elenco().iter().collect();
        window.set_totale(app.clips.borrow().len() as i32);
        return;
    }
    let settings = Settings::load(&paths::settings_file());
    speak(&settings.language);
    window.set_replay_attivo(settings.replay_on);
    *app.choices.borrow_mut() = preferences::show(&settings, &windows_api::monitors(), &window.global::<Preferenze>());
    *app.settings.borrow_mut() = settings;
    app.start_social();
    app.reload();
    app.show(open);
    if let Some(reason) = problem {
        app.say(&say!("Libreria non leggibile: {reason}", reason));
    }
    app.connect();
    let weak = Rc::downgrade(&app);
    app.connecting.start(TimerMode::Repeated, Duration::from_secs(2), move || {
        if let Some(app) = weak.upgrade() {
            if app.client.borrow().is_none() {
                app.connect();
            }
        }
    });
}

/// The language of the texts from here and of those in the window's own files. Empty is the language of Windows.
fn speak(language: &str) {
    let code = clip_lang::choose(language);
    // The window's files are in Italian: their own language has no name.
    if let Err(e) = slint::select_bundled_translation(if code == "it" { "" } else { code }) {
        eprintln!("language {code}: {e}");
    }
}

/// Called when the window closes: nothing may outlive it.
pub fn stop() {
    if let Some(app) = APP.take() {
        app.save_settings();
        app.stop_social();
        app.cancel_export();
        app.close_preview();
    }
}

fn connect_callbacks(window: &Finestra, app: &Rc<App>, samples: bool) {
    // Callbacks live in the window: they must not keep the app alive.
    macro_rules! on {
        ($set:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {
            window.$set({
                let weak = Rc::downgrade(app);
                move |$($arg),*| {
                    if let Some($app) = weak.upgrade() {
                        $body;
                    }
                }
            });
        };
    }
    on!(on_filtra, |app| app.refresh());
    on!(on_preferita, |app, id, on| app.set_favourite(id, on));
    on!(on_rinomina, |app, id, title| app.rename(id, title));
    on!(on_elimina, |app, id| app.delete(id));
    on!(on_annulla_elimina, |app| app.undo_delete());
    let page = window.global::<Preferenze>();
    page.on_combinazione(|text, ctrl, alt, shift| crate::shortcut::shortcut_name(&text, ctrl, alt, shift).into());
    page.on_sostieni({
        let weak = Rc::downgrade(app);
        move || {
            if let Some(app) = weak.upgrade() {
                if clip_online::open_browser(DONATIONS).is_err() {
                    app.say(&say!("Il browser non si apre. L'indirizzo è {address}", address = DONATIONS));
                }
            }
        }
    });
    if samples {
        on!(on_salva, |app| app.say(t("Prova: il motore che registra non è ancora collegato")));
        on!(on_copia, |app, _id| app.say(t("Prova: la copia per Discord arriva con il motore")));
        on!(on_esporta, |app, _cut| app.say(t("Prova: l'esportazione arriva con il motore")));
        page.on_scegli_cartella({
            let weak = Rc::downgrade(app);
            move || {
                if let Some(app) = weak.upgrade() {
                    app.say(t("Prova: con le clip vere qui si sceglie la cartella"));
                }
            }
        });
        return;
    }
    on!(on_salva, |app| app.send(&Command::SaveReplay { origin: SaveOrigin::Interface }));
    on!(on_riprova, |app| app.send(&Command::SaveReplay { origin: SaveOrigin::Interface }));
    on!(on_cambia_replay, |app, on| app.set_replay(on));
    on!(on_avvia_motore, |app| app.start_engine());
    on!(on_copia, |app, id| app.with_path(id, |path| app.send(&Command::CopyClip(path.into()))));
    on!(on_guarda, |app, id| app.with_path(id, |path| {
        if !windows_api::open(path) {
            app.say(t("Il file della clip non si apre: forse è stato spostato"));
        }
    }));
    on!(on_esporta, |app, cut| app.start_export(&cut));
    on!(on_annulla_esportazione, |app| app.cancel_export());
    on!(on_in_vista, |app, first, last| {
        app.in_view.set((first, last));
        app.load_pictures();
    });
    page.on_cambiate({
        let weak = Rc::downgrade(app);
        move || {
            let Some(app) = weak.upgrade() else { return };
            // A slider sends many changes: write once it rests.
            let weak = weak.clone();
            app.saving.start(TimerMode::SingleShot, Duration::from_millis(400), move || {
                if let Some(app) = weak.upgrade() {
                    app.save_settings();
                }
            });
        }
    });
    on!(on_risposta, |app, yes| app.answer(Some(yes)));
    on!(on_nessuna_risposta, |app| app.answer(None));
    page.on_gioco_automatico({
        let weak = Rc::downgrade(app);
        move |id, on| {
            if let Some(app) = weak.upgrade() {
                match preferences::needs_permission(&id) {
                    Some(name) if on => app.ask(Question::SetUp { id: id.into(), name: name.into() }),
                    _ => app.turn_game(&id, on),
                }
            }
        }
    });
    page.on_scegli_cartella({
        let weak = Rc::downgrade(app);
        move || {
            if let Some(app) = weak.upgrade() {
                app.pick_folder();
            }
        }
    });
    page.on_elenca_microfoni({
        let weak = Rc::downgrade(app);
        move || {
            if let Some(app) = weak.upgrade() {
                app.list_microphones();
            }
        }
    });
    let editor = window.global::<Anteprima>();
    macro_rules! editor {
        ($set:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {
            editor.$set({
                let weak = Rc::downgrade(app);
                move |$($arg),*| {
                    if let Some($app) = weak.upgrade() {
                        $body;
                    }
                }
            });
        };
    }
    editor!(on_apri, |app, id| app.open_preview(id));
    editor!(on_palco_cambiato, |app| {
        app.show_waiting();
        // A montage prepares everything again at each size: wait until the window stays still.
        app.resizing.start(TimerMode::SingleShot, Duration::from_millis(200), || {
            on_window(|app| {
                if let Some(size) = app.window().and_then(|w| App::preview_size(&w)) {
                    app.with_player(|p| p.set_size(size));
                }
            });
        });
    });
    editor!(on_chiudi, |app| app.close_preview());
    editor!(on_riproduci, |app, on| app.with_player(|p| if on { p.play() } else { p.pause() }));
    editor!(on_vai, |app, at| app.with_player(|p| p.seek(preview::ticks(at))));
    editor!(on_fino_a, |app, at| app.with_player(|p| p.set_end(Some(preview::ticks(at)))));
    editor!(on_aggiungi_segnalibro, |app, at| app.add_bookmark(at));
    editor!(on_togli_segnalibro, |app, id| app.remove_bookmark(id));
    editor!(on_volumi, |app, chosen| {
        let weak = Rc::downgrade(&app);
        // Every change opens the sound again: wait until the slider rests.
        app.volumes_waiting.start(TimerMode::SingleShot, Duration::from_millis(120), move || {
            if let Some(app) = weak.upgrade() {
                let volumes = export::volumes(&app.tracks.borrow(), &chosen);
                app.with_player(|p| p.set_volumes(&volumes));
            }
        });
    });
}

impl App {
    pub fn window(&self) -> Option<Finestra> {
        self.window.upgrade()
    }

    pub fn say(&self, text: &str) {
        if let Some(w) = self.window() {
            w.invoke_avvisa(text.into());
        }
    }

    pub fn handle(&self) -> isize {
        let Some(w) = self.window() else { return 0 };
        let window = w.window().window_handle();
        match window.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
            _ => 0,
        }
    }

    // ---- Clips

    /// Reads the library again.
    fn reload(&self) {
        let Some(library) = &self.library else { return };
        let list = match library.clips() {
            Ok(list) => list,
            Err(e) => return self.say(&say!("Libreria non leggibile: {reason}", reason = e)),
        };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let day = windows_api::local_time;
        let (today, yesterday) = (day(now), day(now - 86_400));
        let new = self.new.borrow();
        let pictures: HashMap<i32, Image> =
            self.clips.borrow_mut().drain(..).map(|c| (c.id, c.anteprima)).collect();
        let mut records = HashMap::new();
        let mut clips = Vec::with_capacity(list.len());
        for c in list {
            let Ok(id) = i32::try_from(c.id) else { continue };
            let date = match (day(c.created), today, yesterday) {
                (Some(then), Some(today), Some(yesterday)) => format::date(then, today, yesterday),
                _ => String::new(),
            };
            let (online, tone) = self.online_label(&c.path);
            clips.push(Clip {
                id,
                titolo: c.title.as_str().into(),
                gioco: c.game.as_str().into(),
                data: date.into(),
                peso: format::size(c.bytes).into(),
                mb: format::megabytes(c.bytes),
                durata: format::duration(c.duration).into(),
                secondi: c.duration.as_secs_f32().max(1.0),
                preferita: c.favorite,
                nuova: new.contains(&c.path),
                automatica: c.origin == SaveOrigin::Auto,
                segnalibri: c.bookmarks as i32,
                anteprima: pictures.get(&id).cloned().unwrap_or_default(),
                online,
                online_tono: tone,
            });
            records.insert(id, c);
        }
        drop(new);
        *self.records.borrow_mut() = records;
        *self.clips.borrow_mut() = clips;
        if let Some(w) = self.window() {
            let games = games(&self.clips.borrow());
            if !games.iter().any(|g| *g == w.get_gioco()) {
                w.set_gioco(SharedString::new());
            }
            w.set_giochi(ModelRc::new(VecModel::from(games)));
            let automatic = self.clips.borrow().iter().any(|c| c.automatica);
            w.set_ci_sono_automatiche(automatic);
            if !automatic {
                w.set_solo_automatiche(false);
            }
        }
        self.show_used();
        self.refresh();
    }

    fn show_used(&self) {
        if let (Some(w), Some(Ok(bytes))) = (self.window(), self.library.as_ref().map(Library::total_bytes)) {
            let page = w.global::<Preferenze>();
            page.set_spazio_usato(format::megabytes(bytes) / 1024.0);
            let over = self.settings.borrow().storage_limit().filter(|limit| bytes > *limit);
            let nothing_to_delete = |limit| self.old_auto_clips(limit).is_some_and(|clips| clips.is_empty());
            page.set_protette_oltre(over.is_some_and(nothing_to_delete));
        }
    }

    /// Shows what the toolbar asks for.
    fn refresh(&self) {
        let Some(w) = self.window() else { return };
        let query = Query {
            game: w.get_gioco().into(),
            favourites_only: w.get_solo_preferite(),
            automatic_only: w.get_solo_automatiche(),
            search: w.get_cerca().into(),
            order: w.get_ordine(),
        };
        let clips = self.clips.borrow();
        // The editor shows a position in the list: it has to follow its clip.
        let open = w.get_editor_aperto().then(|| w.get_elenco().row_data(w.get_aperta() as usize)).flatten();
        let list = select(&clips, &query);
        let position = open.map(|open| list.iter().position(|c| c.id == open.id));
        w.set_elenco(ModelRc::new(VecModel::from(list)));
        match position {
            Some(Some(i)) => w.set_aperta(i as i32),
            Some(None) => w.invoke_mostra_libreria(),
            None => {}
        }
        w.set_totale(clips.len() as i32);
        drop(clips);
        self.load_pictures();
    }

    fn edit(&self, id: i32, change: impl FnOnce(&mut Clip)) {
        if let Some(clip) = self.clips.borrow_mut().iter_mut().find(|c| c.id == id) {
            change(clip);
        }
    }

    /// Runs a change on the library and says when it fails. Without a library it does nothing.
    fn store(&self, change: impl FnOnce(&Library) -> clip_core::Result<()>) -> bool {
        match self.library.as_ref().map(change) {
            Some(Err(e)) => {
                self.say(&say!("Modifica non salvata: {e}", e));
                false
            }
            _ => true,
        }
    }

    fn set_favourite(&self, id: i32, on: bool) {
        if self.store(|l| l.set_favorite(id.into(), on)) {
            self.edit(id, |c| c.preferita = on);
        }
    }

    fn rename(&self, id: i32, title: SharedString) {
        if self.store(|l| l.rename(id.into(), &title)) {
            self.edit(id, |c| c.titolo = title);
        }
    }

    fn delete(&self, id: i32) {
        if !self.store(|l| l.delete(id.into())) {
            return;
        }
        let Some(w) = self.window() else { return };
        let page = w.global::<Preferenze>();
        let mut clips = self.clips.borrow_mut();
        let Some(position) = clips.iter().position(|c| c.id == id) else { return };
        let clip = clips.remove(position);
        let used = page.get_spazio_usato();
        if self.library.is_none() {
            // The samples weigh less than the space shown: with none left, show an empty disk.
            page.set_spazio_usato(if clips.is_empty() { 0.0 } else { (used - clip.mb / 1024.0).max(0.0) });
        }
        drop(clips);
        *self.deleted.borrow_mut() = Some((clip, used));
        self.show_used();
        self.refresh();
    }

    fn undo_delete(&self) {
        let Some((clip, used)) = self.deleted.borrow_mut().take() else { return };
        if !self.store(|l| l.undo_delete(clip.id.into())) {
            return;
        }
        if let Some(w) = self.window() {
            w.global::<Preferenze>().set_spazio_usato(used);
        }
        self.clips.borrow_mut().push(clip);
        self.show_used();
        self.refresh();
    }

    fn with_path(&self, id: i32, f: impl FnOnce(&Path)) {
        let path = self.records.borrow().get(&id).map(|r| r.path.clone());
        if let Some(path) = path {
            f(&path);
        }
    }

    /// What is online changed: writes it on the cards again.
    pub fn show_labels(&self) {
        for clip in self.clips.borrow_mut().iter_mut() {
            if let Some(record) = self.records.borrow().get(&clip.id) {
                (clip.online, clip.online_tono) = self.online_label(&record.path);
            }
        }
        let Some(shown) = self.window().map(|w| w.get_elenco()) else { return };
        for (i, mut clip) in shown.iter().enumerate() {
            let label = self.records.borrow().get(&clip.id).map(|r| self.online_label(&r.path));
            if let Some(label) = label.filter(|l| (&l.0, l.1) != (&clip.online, clip.online_tono)) {
                (clip.online, clip.online_tono) = label;
                shown.set_row_data(i, clip);
            }
        }
    }

    /// A friend's clip, now in a file of its own.
    pub fn add_kept(&self, clip: &NewClip, title: &str) {
        if self.store(|l| l.add(clip).and_then(|id| l.rename(id, title))) {
            self.new.borrow_mut().insert(clip.path.clone());
            self.reload();
            self.say(t("Clip salvata nella Libreria"));
        }
    }

    pub fn clips_dir(&self) -> PathBuf {
        self.settings.borrow().clips_dir.clone()
    }

    pub fn has_engine(&self) -> bool {
        self.client.borrow().is_some()
    }

    // ---- Pictures

    /// Asks for the pictures in view and forgets the ones far from it.
    fn load_pictures(&self) {
        let Some(w) = self.window() else { return };
        if self.library.is_none() {
            return;
        }
        let (first, last) = self.in_view.get();
        let margin = (last - first).max(6);
        let shown = w.get_elenco();
        let mut wanted = Vec::new();
        let mut keep = HashSet::new();
        for (i, mut clip) in shown.iter().enumerate() {
            let i = i as i32;
            let has = clip.anteprima.size().width > 0;
            if i < first - margin || i > last + margin {
                if has {
                    clip.anteprima = Image::default();
                    shown.set_row_data(i as usize, clip);
                }
                continue;
            }
            keep.insert(clip.id);
            if !has && !self.no_picture.borrow().contains(&clip.id) {
                self.with_path(clip.id, |path| wanted.push(((i - first).abs(), clip.id, path.to_path_buf())));
            }
        }
        for clip in self.clips.borrow_mut().iter_mut().filter(|c| !keep.contains(&c.id)) {
            clip.anteprima = Image::default();
        }
        if wanted.is_empty() && self.loader.borrow().is_none() {
            return;
        }
        wanted.sort_by_key(|(distance, ..)| *distance);
        let loader = &mut *self.loader.borrow_mut();
        loader
            .get_or_insert_with(|| Loader::new(|id, picture| on_window(move |app| app.picture(id, picture))))
            .load(wanted.into_iter().map(|(_, id, path)| (id, path)).collect());
    }

    fn picture(&self, id: i32, picture: Option<Picture>) {
        let Some(p) = picture else {
            self.no_picture.borrow_mut().insert(id);
            return;
        };
        let image = Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&p.rgb, p.width, p.height));
        self.edit(id, |c| c.anteprima = image.clone());
        let Some(shown) = self.window().map(|w| w.get_elenco()) else { return };
        if let Some((i, mut clip)) = shown.iter().enumerate().find(|(_, c)| c.id == id) {
            clip.anteprima = image;
            shown.set_row_data(i, clip);
        }
    }

    // ---- Editor

    fn open_preview(&self, id: i32) {
        self.close_preview();
        let Some(w) = self.window() else { return };
        // The strip shows the picture of the clip until its own arrive.
        let page = w.global::<Anteprima>();
        let picture = self.clips.borrow().iter().find(|c| c.id == id).map(|c| c.anteprima.clone());
        page.set_pellicola(ModelRc::new(VecModel::from(vec![picture.unwrap_or_default(); preview::STRIP])));
        self.with_path(id, |path| self.show_bookmarks(id, path));
        // The editor is not laid out yet, and only then the size of the picture is known.
        let number = self.preview_number.get();
        slint::Timer::single_shot(LAYOUT, move || {
            on_window(move |app| {
                app.to_show.set(Some((id, number)));
                app.show_waiting();
            });
        });
    }

    /// Without the size of the editor the picture would be small, and coarse once enlarged.
    fn show_waiting(&self) {
        let Some(w) = self.window() else { return };
        let Some(size) = Self::preview_size(&w) else { return };
        if let Some((id, number)) = self.to_show.take() {
            self.start_preview(id, number, size);
        }
    }

    /// As many pixels as the screen shows: fewer look coarse when enlarged, more only cost time and memory.
    /// `None` while the editor is not laid out yet.
    pub fn preview_size(w: &Finestra) -> Option<(u32, u32)> {
        let page = w.global::<Anteprima>();
        let pixels = |length: f32| Some((length * w.window().scale_factor()).round() as u32).filter(|n| *n > 0);
        Some((pixels(page.get_palco_largo())?.clamp(640, 2560), pixels(page.get_palco_alto())?.clamp(360, 1440)))
    }

    fn start_preview(&self, id: i32, number: u32, size: (u32, u32)) {
        if self.preview_number.get() != number {
            return;
        }
        self.with_path(id, |path| {
            let part = move |part| on_window(move |app| app.preview_part(number, part));
            *self.preview.borrow_mut() = Some(Preview::open(path, size, part));
        });
    }

    /// Plays a file that is not in the library.
    pub fn play_file(&self, path: PathBuf) {
        let number = self.preview_number.get();
        // The page may not be laid out yet.
        slint::Timer::single_shot(LAYOUT, move || {
            on_window(move |app| {
                let Some(w) = app.window().filter(|_| app.preview_number.get() == number) else { return };
                let part = move |part| on_window(move |app| app.preview_part(number, part));
                let size = Self::preview_size(&w).unwrap_or((1280, 720));
                *app.preview.borrow_mut() = Some(Preview::watch(&path, size, part));
                app.with_player(clip_media::Player::play);
                w.global::<Anteprima>().set_in_corso(true);
            });
        });
    }

    fn show_bookmarks(&self, id: i32, path: &Path) {
        let (Some(w), Some(library)) = (self.window(), &self.library) else { return };
        // Without them the editor works all the same.
        let found = library.bookmarks(path).unwrap_or_default();
        self.edit(id, |c| c.segnalibri = found.len() as i32);
        let shown = found.into_iter().filter_map(|b| {
            let id = i32::try_from(b.id).ok()?;
            Some(Segnalibro { id, secondi: b.at.as_secs_f32(), nome: b.label.unwrap_or_default().into() })
        });
        w.global::<Anteprima>().set_segnalibri(ModelRc::new(VecModel::from(shown.collect::<Vec<_>>())));
    }

    /// Runs a change on the bookmarks of the clip in the editor and shows them again.
    fn change_bookmarks(&self, change: impl FnOnce(&Library, &Path) -> clip_core::Result<()>) {
        let open = self.window().and_then(|w| w.get_elenco().row_data(w.get_aperta() as usize));
        let Some(id) = open.map(|c| c.id) else { return };
        self.with_path(id, |path| {
            if self.store(|l| change(l, path)) {
                self.show_bookmarks(id, path);
            }
        });
    }

    fn add_bookmark(&self, at: f32) {
        self.change_bookmarks(|l, path| l.add_bookmark(path, Duration::from_secs_f32(at.max(0.0)), None).map(drop));
    }

    fn remove_bookmark(&self, id: i32) {
        self.change_bookmarks(|l, _| l.remove_bookmark(id.into()));
    }

    pub fn close_preview(&self) {
        self.preview_number.set(self.preview_number.get() + 1);
        self.volumes_waiting.stop();
        self.preview.take();
        self.montage.close();
        self.tracks.borrow_mut().clear();
        let Some(w) = self.window() else { return };
        let page = w.global::<Anteprima>();
        page.set_attiva(false);
        page.set_in_corso(false);
        page.set_microfono(true);
        page.set_voci(false);
        page.set_voci_silenziose(false);
        page.set_tracce_separate(true);
        page.set_fotogramma(Image::default());
        page.set_pellicola(ModelRc::default());
        page.set_segnalibri(ModelRc::default());
        page.set_onda_gioco(ModelRc::default());
        page.set_onda_microfono(ModelRc::default());
        page.set_onda_voci(ModelRc::default());
    }

    pub fn with_player(&self, f: impl FnOnce(&clip_media::Player)) {
        if let Some(player) = self.preview.borrow().as_ref().and_then(Preview::player) {
            f(player);
        }
    }

    /// The player closes itself during a long pause, but what it frees stays with the program until someone asks.
    fn give_back_at_rest(&self) {
        self.resting.start(TimerMode::SingleShot, RESTING, || {
            on_window(|app| {
                let mut rests = None;
                app.with_player(|p| rests = Some(p.is_resting()));
                match rests {
                    Some(true) => windows_api::give_back(),
                    // Something else was asked in the meantime, such as a volume.
                    Some(false) => app.give_back_at_rest(),
                    None => {}
                }
            });
        });
    }

    pub fn preview_part(&self, number: u32, part: Part) {
        let Some(w) = self.window().filter(|_| number == self.preview_number.get()) else { return };
        let page = w.global::<Anteprima>();
        match part {
            Part::Frame => {
                let picture = self.preview.borrow().as_ref().and_then(|p| p.shown.take());
                let Some((at, pixels)) = picture else { return };
                page.set_fotogramma(Image::from_rgb8(pixels));
                page.set_attiva(true);
                self.give_back_at_rest();
                // When paused, the person is moving it and is ahead of the pictures.
                if page.get_in_corso() {
                    page.set_testa(at);
                }
            }
            Part::Ended => page.set_in_corso(false),
            Part::Failed(reason) => {
                eprintln!("preview: {reason}");
                page.set_in_corso(false);
                page.set_attiva(false);
                self.cannot_play();
                if self.montage.is_open() {
                    self.say(t("L'anteprima del montaggio non parte: controlla che le clip e la musica ci siano ancora"));
                }
            }
            Part::Tracks(tracks) => {
                page.set_microfono(preview::position(&tracks, AudioTrack::Microphone).is_some());
                page.set_voci(preview::position(&tracks, AudioTrack::Voice).is_some());
                page.set_tracce_separate(tracks.len() > 1);
                *self.tracks.borrow_mut() = tracks;
            }
            Part::Strip(i, pixels) => page.get_pellicola().set_row_data(i, Image::from_rgb8(pixels)),
            Part::Wave(kind, wave) => {
                let silent = preview::is_silent(&wave);
                let wave = ModelRc::new(VecModel::from(wave));
                match kind {
                    AudioTrack::Voice => {
                        page.set_onda_voci(wave);
                        page.set_voci_silenziose(silent);
                    }
                    AudioTrack::Microphone => page.set_onda_microfono(wave),
                    _ => page.set_onda_gioco(wave),
                }
            }
        }
    }

    // ---- Settings

    fn save_settings(&self) {
        let (Some(w), true) = (self.window(), self.library.is_some()) else { return };
        let old = self.settings.borrow().clone();
        let mut new = Settings {
            replay_on: w.get_replay_attivo(),
            ..preferences::read(&w.global::<Preferenze>(), &self.choices.borrow(), &old)
        };
        if preferences::deletes_more(&old, &new) {
            let gone = new.storage_limit().and_then(|limit| self.old_auto_clips(limit));
            // Unknown counts as some: nothing may be deleted without a yes.
            if gone.as_ref().is_none_or(|clips| !clips.is_empty()) {
                let gb = new.max_storage_gb;
                new.max_storage_gb = old.max_storage_gb;
                new.auto_clips.delete_old = old.auto_clips.delete_old;
                match gone {
                    Some(clips) => {
                        let bytes = clips.iter().map(|c| c.bytes).sum();
                        self.ask(Question::DeleteOld { gb, count: clips.len(), bytes });
                    }
                    None => preferences::show_storage(&old, &w.global::<Preferenze>()),
                }
            }
        }
        self.store_settings(new);
    }

    /// Writes the settings, if they changed, and tells the engine.
    fn store_settings(&self, new: Settings) {
        if new == *self.settings.borrow() {
            return;
        }
        if let Err(e) = new.save(&paths::settings_file()) {
            return self.say(&say!("Impostazioni non salvate: {e}", e));
        }
        let language = (self.settings.borrow().language != new.language).then(|| new.language.clone());
        *self.settings.borrow_mut() = new;
        self.show_used();
        if let Some(client) = &*self.client.borrow() {
            // When the engine is gone, it reads the file at the next start.
            let _ = client.send(&Command::ReloadConfig);
        }
        if let Some(language) = language {
            speak(&language);
            self.say_again();
        }
    }

    /// Writes again what does not follow the language by itself.
    fn say_again(&self) {
        let Some(w) = self.window() else { return };
        *self.choices.borrow_mut() =
            preferences::show(&self.settings.borrow(), &windows_api::monitors(), &w.global::<Preferenze>());
        self.list_microphones();
        self.reload();
        self.show_feed();
    }

    /// The clips that a limit of `limit` bytes would delete. `None` if the library cannot tell.
    fn old_auto_clips(&self, limit: u64) -> Option<Vec<clip_shared::Clip>> {
        match self.library.as_ref()?.old_auto_clips(limit) {
            Ok(clips) => Some(clips),
            Err(e) => {
                self.say(&say!("Libreria non leggibile: {reason}", reason = e));
                None
            }
        }
    }

    fn turn_game(&self, id: &str, on: bool) {
        // What the page still has to save goes first.
        self.save_settings();
        let mut new = self.settings.borrow().clone();
        preferences::turn_game(&mut new.auto_clips, id, on);
        self.store_settings(new);
        self.show_games();
    }

    fn show_games(&self) {
        if let Some(w) = self.window() {
            preferences::show_games(&self.settings.borrow().auto_clips, &w.global::<Preferenze>());
        }
    }

    // ---- Questions

    pub fn ask(&self, question: Question) {
        let mut questions = self.questions.borrow_mut();
        // The limit can change again while the window asks about it: only the last one counts.
        if let (Some(old @ Question::DeleteOld { .. }), Question::DeleteOld { .. }) = (questions.front_mut(), &question) {
            *old = question;
        } else {
            questions.push_back(question);
        }
        drop(questions);
        self.show_question();
    }

    fn show_question(&self) {
        let Some(w) = self.window() else { return };
        let (title, text, yes, no) = match self.questions.borrow().front() {
            None => Default::default(),
            Some(Question::SetUp { name, .. }) => (
                say!("Attivare le clip automatiche in {name}?", name),
                t("Ciak cambia una piccola impostazione del gioco. Puoi annullarla quando vuoi.").to_string(),
                t("Attiva"),
                t("No"),
            ),
            Some(Question::Restart { name }) => (
                t("Clip automatiche attivate").to_string(),
                say!("Se {name} è aperto, chiudilo e riaprilo perché funzionino.", name),
                t("Ho capito"),
                "",
            ),
            Some(Question::Social(sure)) => {
                let (title, text, yes) = sure.words();
                (title, text, yes, t("Annulla"))
            }
            Some(Question::DeleteOld { gb, count, bytes }) => (
                if *count == 1 {
                    say!("Eliminare per sempre 1 clip automatica ({size})?", size = format::size(*bytes))
                } else {
                    say!("Eliminare per sempre {count} clip automatiche ({size})?", count, size = format::size(*bytes))
                },
                if *count == 1 {
                    say!(
                        "Con un limite di {gb} GB, Ciak la elimina al prossimo salvataggio o al prossimo avvio, senza \
                         passare dal Cestino. Continuerà poi con le clip automatiche più vecchie ogni volta che si \
                         supera il limite.",
                        gb
                    )
                } else {
                    say!(
                        "Con un limite di {gb} GB, Ciak le elimina al prossimo salvataggio o al prossimo avvio, senza \
                         passare dal Cestino. Continuerà poi con le clip automatiche più vecchie ogni volta che si \
                         supera il limite.",
                        gb
                    )
                },
                t("Elimina"),
                t("Annulla"),
            ),
        };
        let serious = matches!(self.questions.borrow().front(), Some(Question::DeleteOld { .. } | Question::Social(_)));
        w.set_domanda_grave(serious);
        w.set_domanda_testo(text.into());
        w.set_domanda_si(yes.into());
        w.set_domanda_no(no.into());
        w.set_domanda(title.into());
    }

    /// `None` when the question was closed without an answer.
    fn answer(&self, yes: Option<bool>) {
        let Some(question) = self.questions.borrow_mut().pop_front() else { return };
        match question {
            Question::SetUp { id, name } => match yes {
                Some(yes) => {
                    self.turn_game(&id, yes);
                    if yes {
                        self.questions.borrow_mut().push_front(Question::Restart { name });
                    }
                }
                // The engine asks again the next time the window opens.
                None => self.show_games(),
            },
            Question::DeleteOld { gb, .. } => {
                let mut new = self.settings.borrow().clone();
                if yes == Some(true) {
                    new.max_storage_gb = gb;
                    new.auto_clips.delete_old = true;
                    self.store_settings(new);
                } else if let Some(w) = self.window() {
                    preferences::show_storage(&new, &w.global::<Preferenze>());
                }
            }
            Question::Restart { .. } => {}
            Question::Social(sure) => {
                if yes == Some(true) {
                    self.social_sure(sure);
                }
            }
        }
        self.show_question();
    }

    /// On its own thread, because Windows may take a moment to answer.
    fn list_microphones(&self) {
        std::thread::spawn(|| {
            // Without a list the page keeps the default and the chosen one.
            let Ok(found) = clip_audio::microphones() else { return };
            let found = found.into_iter().map(|m| (m.id, m.name)).collect();
            on_window(move |app| {
                if let Some(w) = app.window() {
                    preferences::show_microphones(found, &w.global::<Preferenze>(), &mut app.choices.borrow_mut());
                }
            });
        });
    }

    fn pick_folder(&self) {
        let owner = self.handle();
        // Its own thread, because the dialog waits for the person.
        std::thread::spawn(move || {
            windows_api::init_com();
            let Some(folder) = windows_api::pick_folder(owner) else { return };
            on_window(move |app| {
                if let Some(w) = app.window() {
                    w.global::<Preferenze>().set_cartella(folder.to_string_lossy().as_ref().into());
                }
            });
        });
    }

    // ---- Engine

    fn connect(&self) {
        let client = Client::connect(APP_NAME, |event| on_window(move |app| app.event(event))).ok();
        if let Some(w) = self.window() {
            w.set_motore_spento(client.is_none());
        }
        if let Some(client) = &client {
            self.leaving.set(false);
            *self.engine.borrow_mut() = client.server();
            let _ = client.send(&Command::GetStatus);
        }
        *self.client.borrow_mut() = client;
    }

    fn send(&self, command: &Command) {
        let sent = self.client.borrow().as_ref().is_some_and(|c| c.send(command).is_ok());
        if !sent {
            self.say(t("Il motore di Ciak non è acceso: avvialo dalla Libreria"));
        }
    }

    fn set_replay(&self, on: bool) {
        self.save_settings();
        if self.client.borrow().is_some() {
            self.send(&Command::SetReplay(on));
        }
    }

    fn start_engine(&self) {
        let Some(engine) = program("clip-engine.exe") else {
            return self.say(t("Il motore non è ancora installato: manca clip-engine.exe"));
        };
        match std::process::Command::new(engine).spawn() {
            // The timer connects as soon as it answers.
            Ok(_) => self.say(t("Avvio il motore...")),
            Err(e) => self.say(&say!("Il motore non parte: {e}", e)),
        }
    }

    /// "Esci" in the icon's menu closes Ciak, window included. After a crash the window stays, with its button to start
    /// the engine again.
    fn follow_engine(&self) {
        let Some(engine) = self.engine.take() else { return };
        // The pipe closes a little before the program ends.
        std::thread::spawn(move || {
            if engine.quit(Duration::from_secs(10)) {
                on_window(App::leave);
            }
        });
    }

    fn leave(&self) {
        // Started again in the meantime.
        if self.client.borrow().is_some() {
            return;
        }
        if self.export.borrow().as_ref().is_some_and(|e| !e.finished) {
            self.leaving.set(true);
            return self.say(t("Ciak è spento: la finestra si chiude quando l'esportazione è finita"));
        }
        // What is open there is not saved anywhere.
        if self.preview.borrow().is_some() || self.montage.is_open() {
            return self.say(t("Ciak è spento: chiudi tu la finestra quando hai finito qui"));
        }
        let _ = slint::quit_event_loop();
    }

    fn event(&self, event: Option<Event>) {
        let Some(w) = self.window() else { return };
        match event {
            None => {
                *self.client.borrow_mut() = None;
                w.set_motore_spento(true);
                self.follow_engine();
            }
            Some(Event::Status(status)) => {
                w.set_replay_attivo(status.replay_on);
                self.settings.borrow_mut().replay_on = status.replay_on;
            }
            Some(Event::ClipSaved { path, origin }) => {
                self.new.borrow_mut().insert(path);
                w.set_errore_salvataggio(false);
                self.reload();
                self.say(if origin == SaveOrigin::Auto { t("Clip automatica salvata") } else { t("Clip salvata") });
            }
            Some(Event::SaveFailed { .. }) => w.set_errore_salvataggio(true),
            Some(Event::Copying) => self.say(t("Riduco la clip per farla stare nel limite...")),
            Some(Event::ClipCopied { .. }) => self.say(t("Clip copiata: incollala in Discord con Ctrl+V")),
            Some(Event::CopyFailed { reason }) => self.say(&say!("Copia non riuscita: {reason}", reason)),
            Some(Event::Show(target)) => {
                self.show(&target);
                w.window().set_minimized(false);
                windows_api::bring_to_front(self.handle());
            }
            Some(Event::DeviceLost { module, .. }) => self.say(match module {
                "audio" => t("L'audio si è interrotto: provo a riprenderlo"),
                "video" => t("La cattura si è interrotta: provo a riprenderla"),
                _ => t("Un componente si è interrotto: provo a riprenderlo"),
            }),
            Some(Event::OldClipsDeleted { count }) => {
                self.reload();
                self.say(&match count {
                    1 => t("Eliminata 1 vecchia clip automatica").to_string(),
                    n => say!("Eliminate {n} vecchie clip automatiche", n),
                });
            }
            Some(Event::AutoClipsSetup { id, name }) => {
                let answered = {
                    let auto = &self.settings.borrow().auto_clips;
                    auto.off_games.contains(&id) || auto.set_up_games.contains(&id)
                };
                if !answered && self.asked.borrow_mut().insert(id.clone()) {
                    self.ask(Question::SetUp { id, name });
                }
            }
            // An automatic one says nothing: there may be many.
            Some(Event::BookmarkAdded { label: None, .. }) => self.say(t("Segnalibro aggiunto")),
            Some(Event::BookmarkFailed { reason }) => self.say(&say!("Segnalibro non aggiunto: {reason}", reason)),
            Some(
                Event::BookmarkAdded { .. }
                | Event::GameChanged(_)
                | Event::FormatChanged
                | Event::SourceClosed
                | Event::FramesDropped { .. },
            ) => {}
        }
    }

    fn show(&self, target: &OpenTarget) {
        let Some(w) = self.window() else { return };
        match target {
            OpenTarget::Library => w.invoke_mostra_libreria(),
            OpenTarget::Settings => w.invoke_mostra_impostazioni(),
            OpenTarget::Clip(path) => {
                let find = || self.records.borrow().iter().find(|(_, r)| r.path == *path).map(|(id, _)| *id);
                let id = find().or_else(|| {
                    self.reload();
                    find()
                });
                // The filters could hide it.
                w.set_gioco(SharedString::new());
                w.set_cerca(SharedString::new());
                w.set_solo_preferite(false);
                w.set_solo_automatiche(false);
                self.refresh();
                let position = w.get_elenco().iter().position(|c| Some(c.id) == id);
                match position {
                    Some(i) => w.invoke_mostra_clip(i as i32),
                    None => {
                        w.invoke_mostra_libreria();
                        self.say(t("La clip non è più nella libreria"));
                    }
                }
            }
        }
    }

    // ---- Export

    fn start_export(&self, cut: &Taglio) {
        let (Some(w), Some(record)) = (self.window(), self.records.borrow().get(&cut.id).cloned()) else { return };
        if self.export.borrow().is_some() {
            return;
        }
        let Some(program) = program("clip-export.exe") else {
            return self.say(t("L'esportazione non è ancora installata: manca clip-export.exe"));
        };
        let output = self.output(&record, cut.id, cut.copia, t("taglio"));
        let limit = self.settings.borrow().discord_limit_mb;
        let seconds = record.duration.as_secs_f32();
        let job = export::job(cut, &self.montage.tracks(cut.id).unwrap_or_else(|| self.tracks.borrow().clone()), record.path, format::megabytes(record.bytes), seconds, limit, output);
        let length = Duration::from_secs_f32((cut.fine - cut.inizio).max(0.0));
        self.run_export(&w, &program, &job, &job.output, (cut.id, cut.copia, length));
    }

    /// Where the result goes: next to the clip, or among the copies.
    fn output(&self, record: &clip_shared::Clip, id: i32, copy: bool, kind: &str) -> PathBuf {
        let dir = if copy {
            paths::data_dir().join("copie")
        } else {
            record.path.parent().map_or_else(paths::default_clips_dir, Path::to_path_buf)
        };
        let title = self.clips.borrow().iter().find(|c| c.id == id).map(|c| c.titolo.to_string());
        export::free_name(&dir, &format!("{} ({kind})", title.unwrap_or_else(|| record.title.clone())))
    }

    fn run_export(
        &self,
        w: &Finestra,
        program: &Path,
        job: &impl serde::Serialize,
        output: &Path,
        (id, copy, length): (i32, bool, Duration),
    ) {
        match export::start(program, job, output, |progress| on_window(move |app| app.export_progress(progress))) {
            Ok(child) => {
                *self.export.borrow_mut() = Some(Export { child, id, copy, length, finished: false });
                w.set_esportazione(0);
            }
            Err(e) => self.say(&say!("Esportazione non riuscita: {reason}", reason = e)),
        }
    }

    /// The montage on screen. `profile` as in `Taglio`.
    pub fn export_montage(&self, profile: i32, copy: bool) {
        let Some((id, edit, volumes)) = self.montage.current() else { return };
        let (Some(w), Some(record)) = (self.window(), self.records.borrow().get(&id).cloned()) else { return };
        if edit.is_plain() {
            // This way the picture can be copied as it is.
            let Some(part) = edit.parts.first() else { return };
            return self.start_export(&Taglio {
                id: part.source.clip,
                inizio: part.start as f32 / 1000.0,
                fine: part.end as f32 / 1000.0,
                profilo: profile,
                copia: copy,
                volumi: volumes,
            });
        }
        if self.export.borrow().is_some() {
            return;
        }
        if let Some(gone) = edit.parts.iter().find(|p| !p.source.path.is_file()) {
            return self.say(&say!("“{name}” non c'è più sul disco: togli quel pezzo", name = gone.source.name));
        }
        if edit.music.as_ref().is_some_and(|s| !s.music.path.is_file()) {
            return self.say(t("La musica non c'è più sul disco: cambiala o toglila"));
        }
        let Some(program) = program("clip-export.exe") else {
            return self.say(t("L'esportazione non è ancora installata: manca clip-export.exe"));
        };
        let output = self.output(&record, id, copy, t("montaggio"));
        let job = edit.job(profile, self.settings.borrow().discord_limit_mb, &volumes, output, copy);
        self.run_export(&w, &program, &job, &job.output, (id, copy, Duration::from_millis(edit.length())));
    }

    fn export_progress(&self, progress: Option<ExportProgress>) {
        let Some(w) = self.window() else { return };
        let mut current = self.export.borrow_mut();
        // Cancelled in the meantime.
        let Some(export) = current.as_mut() else { return };
        match progress {
            Some(ExportProgress::Percent(p)) => w.set_esportazione(p.min(100).into()),
            Some(ExportProgress::Done { path, copied, .. }) => {
                export.finished = true;
                let (id, copy, length) = (export.id, export.copy, export.length);
                drop(current);
                self.exported(id, copy.then_some(copied), length, path);
            }
            Some(ExportProgress::Failed { reason }) => {
                export.finished = true;
                self.leaving.set(false);
                self.say(&say!("Esportazione non riuscita: {reason}", reason));
            }
            None => {
                if !export.finished {
                    self.leaving.set(false);
                    self.say(t("Esportazione non riuscita: il programma si è chiuso"));
                }
                if let Some(mut export) = current.take() {
                    let _ = export.child.wait();
                }
                w.set_esportazione(-1);
                if self.leaving.get() {
                    let _ = slint::quit_event_loop();
                }
            }
        }
    }

    fn exported(&self, id: i32, copied: Option<bool>, duration: Duration, path: PathBuf) {
        if let Some(copied) = copied {
            return self.say(if copied {
                t("Clip copiata: incollala in Discord con Ctrl+V")
            } else {
                t("Il file è pronto, ma gli appunti di Windows non l'hanno accettato")
            });
        }
        let source = self.records.borrow().get(&id).cloned();
        if let Some(r) = source {
            // A montage can have another shape.
            let (width, height, fps) =
                clip_media::clip_info(&path).map_or((r.width, r.height, r.fps), |i| (i.width, i.height, i.fps));
            let clip = NewClip {
                path: path.clone(),
                game: r.game,
                duration,
                width,
                height,
                fps,
                origin: SaveOrigin::Interface,
            };
            if self.store(|l| l.add(&clip).map(drop)) {
                self.new.borrow_mut().insert(path);
                self.reload();
                self.say(t("Clip salvata nella libreria"));
            }
        }
    }

    fn cancel_export(&self) {
        if let Some(mut export) = self.export.borrow_mut().take() {
            let _ = export.child.kill();
            let _ = export.child.wait();
        }
        if let Some(w) = self.window() {
            w.set_esportazione(-1);
        }
    }
}

/// The four games with the most clips. The search finds the others.
fn games(clips: &[Clip]) -> Vec<SharedString> {
    let mut count: Vec<(SharedString, usize)> = Vec::new();
    for clip in clips {
        match count.iter_mut().find(|(game, _)| *game == clip.gioco) {
            Some((_, n)) => *n += 1,
            None => count.push((clip.gioco.clone(), 1)),
        }
    }
    count.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    count.into_iter().take(4).map(|(game, _)| game).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_choose_the_page() {
        let open = |args: &[&str]| target(args.iter().map(|a| a.to_string()));
        assert_eq!(open(&[]), OpenTarget::Library);
        assert_eq!(open(&["--open", "library"]), OpenTarget::Library);
        assert_eq!(open(&["--open", "settings"]), OpenTarget::Settings);
        assert_eq!(open(&["--open", "clip", r"C:\a b.mp4"]), OpenTarget::Clip(r"C:\a b.mp4".into()));
        assert_eq!(open(&["--open", "clip"]), OpenTarget::Library);
    }

    #[test]
    fn the_most_played_games_come_first() {
        let clip = |g: &str| Clip { gioco: g.into(), ..Default::default() };
        let clips: Vec<_> = ["A", "B", "B", "C", "D", "E", "E"].map(clip).to_vec();
        assert_eq!(games(&clips), ["B", "E", "A", "C"]);
    }
}
