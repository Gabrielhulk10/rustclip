//! Sign-in, friends and clips online. Nothing here runs, and nothing is asked of the network, until the person opens
//! that part. Every call to the service has its own thread, and answers on the window's one.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use clip_core::SaveOrigin;
use clip_lang::{say, t};
use clip_online::upload::{self, Card, Job, Progress, Upload};
use clip_online::{
    Cache, Edit, Error, Friend, Online, Provider, Reason, Reported, Result, Shared, SharedClips, Target, Visibility,
};
use clip_shared::{paths, NewClip, APP_NAME};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::app::{on_window, program, App, Question};
use crate::windows_api::{self, Com};
use crate::{export, format};
use crate::{
    Anteprima, Caricamento, ClipOnline, Commento, FaseAccesso, FaseCaricamento, Finestra, PaginaSocial, Persona,
    Segnalata, Social, StatoSocial,
};

/// The free service goes to sleep after 15 minutes. A little earlier, so that a call never finds it asleep.
const AWAKE_FOR: Duration = Duration::from_secs(13 * 60);
/// For the copies of friends' clips already watched.
const WATCHED_SPACE: u64 = 300_000_000;
/// How long the card of a finished upload stays.
const DONE_STAYS: Duration = Duration::from_secs(8);
const PICTURE: (u32, u32) = (480, 270);
const FACE: (u32, u32) = (72, 72);

/// Who used this part the last time: the library can show what is shared without a network.
#[derive(Clone, Serialize, Deserialize)]
struct Who {
    id: String,
    handle: String,
}

fn who_file() -> PathBuf {
    paths::data_dir().join("online").join("account.json")
}

/// Something that cannot be taken back.
pub enum Sure {
    Remove { handle: String, name: String },
    Block { handle: String, name: String },
    Unshare { clip: String },
    /// Somebody else's, for who runs the service.
    TakeDown { kind: String, target: String },
    DeleteAccount,
}

impl Sure {
    /// Question, explanation and the button for yes.
    pub fn words(&self) -> (String, String, &'static str) {
        match self {
            Self::Remove { name, .. } => (
                say!("Togliere {name} dagli amici?", name),
                t("Non vedrete più le clip l'uno dell'altro. Potrete tornare amici con una nuova richiesta.").into(),
                t("Togli"),
            ),
            Self::Block { name, .. } => (
                say!("Bloccare {name}?", name),
                t(
                    "Non potrà mandarti richieste né vedere le tue clip con «Amici», e non saprà di essere bloccato. \
                     Se ha già salvato una tua clip, quella resta sul suo PC. Puoi sbloccarlo dalla pagina Account.",
                )
                .into(),
                t("Blocca"),
            ),
            Self::Unshare { .. } => (
                t("Smettere di condividere?").into(),
                t(
                    "La copia online, il link, i mi piace e i commenti si cancellano per sempre. L'originale resta \
                     sul tuo PC. Per nasconderla senza perdere mi piace e commenti, scegli «Privata».",
                )
                .into(),
                t("Smetti"),
            ),
            Self::TakeDown { kind, .. } if kind == "clip" => (
                t("Togliere questa clip?").into(),
                t(
                    "La copia online, il link, i mi piace e i commenti si cancellano per sempre, per tutti. L'originale \
                     resta sul PC di chi l'ha fatta.",
                )
                .into(),
                t("Togli"),
            ),
            Self::TakeDown { .. } => (
                t("Togliere questo commento?").into(),
                t("Si cancella per sempre, per tutti.").into(),
                t("Togli"),
            ),
            Self::DeleteAccount => (
                t("Eliminare l'account?").into(),
                t(
                    "Si cancellano per sempre profilo, amici, commenti e copie online delle clip. I video sul tuo PC \
                     restano nella Libreria.",
                )
                .into(),
                t("Elimina account"),
            ),
        }
    }
}

/// One clip on its way online.
struct Sending {
    number: i32,
    title: String,
    job: Job,
    phase: FaseCaricamento,
    percent: i32,
    reason: String,
    link: Option<String>,
    process: Option<Upload>,
    /// The person stopped it.
    stopped: bool,
    /// Stopped only to start again, without waiting for the game.
    again: bool,
}

/// What the sharing dialog is about.
#[derive(Clone)]
struct Chosen {
    /// The original, if it is on this PC.
    path: Option<PathBuf>,
    /// Position in the library, for the editor.
    local: Option<i32>,
    online: Option<clip_online::Clip>,
}

enum Wanted {
    Clip(String),
    /// Of a clip that only a moderator can see.
    Reported(String),
    Face(String),
}

impl Wanted {
    fn key(&self) -> &str {
        match self {
            Self::Clip(key) | Self::Reported(key) | Self::Face(key) => key,
        }
    }
}

#[derive(Default)]
pub struct Page {
    online: RefCell<Option<Arc<Online>>>,
    /// When the service answered last. Held while somebody wakes it, so that the others wait.
    awake: Arc<Mutex<Option<Instant>>>,
    who: RefCell<Option<Who>>,
    shared: RefCell<HashMap<PathBuf, Shared>>,
    /// Addresses of the pictures of who is neither a friend nor the owner of a clip, by handle.
    faces: RefCell<HashMap<String, String>>,
    clips: RefCell<Vec<clip_online::Clip>>,
    next: RefCell<Option<String>>,
    friends: RefCell<Option<Vec<Friend>>>,
    comments_next: RefCell<Option<String>>,
    /// By clip id or address. Empty while they are being loaded.
    pictures: RefCell<HashMap<String, Image>>,
    loader: RefCell<Option<Sender<Wanted>>>,
    /// The page is on screen. Grows at every visit: answers to the ones before are thrown away.
    visit: Cell<u32>,
    shown: Cell<bool>,
    /// Stops the sign-in in progress.
    sign_in: RefCell<Arc<AtomicBool>>,
    steam: Cell<bool>,
    /// The browser was opened to add a provider to the account, not to sign in.
    linking: Cell<bool>,
    /// Clip of the library to share right after signing in.
    then_share: Cell<Option<i32>>,
    /// Stops the download in progress.
    watching: RefCell<Arc<AtomicBool>>,
    /// The copy on the page, once it is all here.
    watched: RefCell<Option<PathBuf>>,
    chosen: RefCell<Option<Chosen>>,
    /// What the report being written is about: a comment or a clip, by id.
    reporting: RefCell<String>,
    sending: RefCell<Vec<Sending>>,
    last_number: Cell<i32>,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Another server, for development. The session of the real one is never sent there: see [`Online::open`].
fn server() -> String {
    std::env::var("CIAK_SERVER").unwrap_or_else(|_| clip_online::SERVER.to_owned())
}

fn seen_by(v: Visibility) -> i32 {
    match v {
        Visibility::Private => 0,
        Visibility::Friends => 1,
        Visibility::Link => 2,
    }
}

fn visibility(n: i32) -> Visibility {
    match n {
        0 => Visibility::Private,
        2 => Visibility::Link,
        _ => Visibility::Friends,
    }
}

fn provider(steam: bool) -> Provider {
    if steam {
        Provider::Steam
    } else {
        Provider::Discord
    }
}

/// As the person wrote it, with or without the @.
fn clean_handle(text: &str) -> String {
    text.trim().trim_start_matches('@').to_lowercase()
}

/// What went wrong, for the person.
fn explain(code: &str) -> &'static str {
    match code {
        "offline" => t("Il servizio non risponde. Controlla la connessione e riprova tra poco."),
        "signed_out" => t("L'accesso è scaduto: accedi di nuovo."),
        "login_again" => t("Per sicurezza serve un accesso recente: accedi di nuovo e ripeti."),
        "banned" => t("Questo account è sospeso."),
        "not_found" => t("Non c'è più, oppure non è più condivisa con te."),
        "too_many_requests" => t("Troppe richieste di fila: aspetta un momento e riprova."),
        "too_many_friends" => t("Hai raggiunto il numero massimo di amici e richieste."),
        "handle_taken" => t("Questo nome utente è già preso: scegline un altro."),
        "bad_handle" => t("Il nome utente va da 3 a 20 caratteri: lettere senza accenti, numeri e _."),
        "bad_name" => t("Il nome visibile va da 1 a 32 caratteri."),
        "bad_title" => t("Scrivi un titolo, fino a 100 caratteri."),
        "bad_comment" => t("Il commento va da 1 a 500 caratteri."),
        "copy_too_large" | "too_long" => t("La clip è troppo lunga: online si arriva a 3 minuti."),
        "your_space_is_full" => t("Il tuo spazio online è pieno: smetti di condividere qualche clip e riprova."),
        "too_many_clips" => t("Hai raggiunto il numero massimo di clip online: togline qualcuna e riprova."),
        "server_is_full" => t("Lo spazio gratuito di tutti è pieno: riprova più tardi."),
        "too_many_uploads" | "upload_in_progress" => t("C'è già un caricamento in corso: riprova quando ha finito."),
        "too_many_uploads_today" => t("Hai raggiunto i caricamenti di oggi: riprova domani."),
        "server_uploads_finished_today" => t("I caricamenti gratuiti di oggi sono finiti: riprova domani."),
        "too_many_views_today" | "server_views_finished_today" => t("Le visioni gratuite di oggi sono finite: torna domani."),
        "expired" => t("La copia online è scaduta."),
        "bad_note" => t("La nota può avere fino a 500 caratteri."),
        "export" | "not_a_clip" => t("Non riesco a preparare la copia leggera di questa clip."),
        "file" => t("Un file su questo PC non si legge o non si scrive."),
        _ => t("Qualcosa non ha funzionato. Riprova tra poco."),
    }
}

/// In the order of the window.
const REASONS: [Reason; 6] =
    [Reason::Illegal, Reason::MinorSafety, Reason::Harassment, Reason::Copyright, Reason::Spam, Reason::Other];

fn reason(code: &str) -> &'static str {
    match code {
        "illegal" => t("Contenuto illegale"),
        "minor_safety" => t("Mette in pericolo un minore"),
        "harassment" => t("Insulti, minacce o molestie"),
        "copyright" => t("Usa materiale di altri senza permesso"),
        "spam" => t("Spam o truffa"),
        _ => t("Altro"),
    }
}

/// One line for each reason with how many gave it, each followed by what they wrote.
fn reasons(reports: &[clip_online::Report]) -> String {
    let mut lines: Vec<(&str, usize, Vec<&str>)> = Vec::new();
    for r in reports {
        let at = lines.iter().position(|l| l.0 == r.reason).unwrap_or_else(|| {
            lines.push((&r.reason, 0, Vec::new()));
            lines.len() - 1
        });
        lines[at].1 += 1;
        lines[at].2.extend(Some(r.note.as_str()).filter(|n| !n.is_empty()));
    }
    let line = |(code, n, notes): &(&str, usize, Vec<&str>)| {
        let times = if *n > 1 { format!(" × {n}") } else { String::new() };
        let notes: String = notes.iter().map(|n| format!("\n«{n}»")).collect();
        format!("{}{times}{notes}", reason(code))
    };
    lines.iter().map(line).collect::<Vec<_>>().join("\n")
}

fn friends_who_see(friends: Option<&[Friend]>) -> String {
    let Some(friends) = friends else { return t("La possono guardare solo i tuoi amici confermati.").into() };
    let names: Vec<&str> = friends.iter().filter(|f| f.relation == "friends").map(|f| f.display_name.as_str()).collect();
    let listed = names.iter().take(6).copied().collect::<Vec<_>>().join(", ");
    match names.len() {
        0 => t("Per ora non la vede nessuno: non hai ancora amici confermati. Chi lo diventa potrà guardarla.").into(),
        1 => say!("La può guardare il tuo unico amico: {listed}. Anche chi diventa tuo amico più avanti.", listed),
        n if n > 6 => say!(
            "La possono guardare i tuoi {n} amici: {listed} e altri {more}. Anche chi diventa tuo amico più avanti.",
            n,
            listed,
            more = n - 6
        ),
        n => say!("La possono guardare i tuoi {n} amici: {listed}. Anche chi diventa tuo amico più avanti.", n, listed),
    }
}

/// Text and colour of the label in the library.
fn label(shared: &Shared, now: i64) -> (String, i32) {
    let expiry = format::expiry(shared.expires_at, now);
    match (shared.visibility, expiry.over) {
        (_, true) => (t("Scaduta").into(), 4),
        (Visibility::Private, _) => (t("Privata").into(), 4),
        (v, _) => {
            let who = if v == Visibility::Link { t("Con link") } else { t("Amici") };
            (format!("{who} · {}", expiry.text), if expiry.soon { 3 } else { seen_by(v) })
        }
    }
}

/// Wakes the service if it may be asleep, and says so to the window meanwhile.
fn wake(online: &Online, awake: &Mutex<Option<Instant>>) -> Result<()> {
    let mut last = awake.lock().unwrap_or_else(PoisonError::into_inner);
    if last.is_some_and(|at| at.elapsed() < AWAKE_FOR) {
        return Ok(());
    }
    let waking = |on| {
        on_window(move |app| {
            if let Some(w) = app.window() {
                let page = w.global::<Social>();
                page.set_attesa(0);
                page.set_sveglio(on);
            }
        });
    };
    waking(true);
    // While it starts, its host can also answer at once that it is not ready.
    let end = Instant::now() + Duration::from_secs(90);
    let answer = loop {
        let start = Instant::now();
        match online.wake() {
            // A computer without a network fails at once every time: a few tries are enough.
            Err(e) if Instant::now() < end && start.elapsed() < Duration::from_secs(20) && !no_network(&e) => {
                std::thread::sleep(Duration::from_secs(3));
            }
            other => break other,
        }
    };
    waking(false);
    answer?;
    *last = Some(Instant::now());
    Ok(())
}

/// The answer never came from a server, so there is nothing to wait for.
fn no_network(e: &Error) -> bool {
    matches!(e, Error::Offline(why) if !why.starts_with("status"))
}

pub fn connect(window: &Finestra, app: &Rc<App>) {
    let page = window.global::<Social>();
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
    on!(on_apri, |app| app.open_social());
    on!(on_lascia, |app| app.leave_social());
    on!(on_filtra, |app| app.show_feed());
    on!(on_carica_altre, |app| app.more_clips());
    on!(on_piace, |app, id| app.like(&id));
    on!(on_accedi, |app, steam| app.sign_in(steam, false));
    on!(on_riapri_browser, |app| app.sign_in(app.social.steam.get(), app.social.linking.get()));
    on!(on_annulla_accesso, |app| app.stop_sign_in());
    on!(on_salva_nome, |app| app.save_names());
    on!(on_salva_profilo, |app| app.save_names());
    on!(on_guarda, |app, id| app.watch(&id));
    on!(on_riprova_guarda, |app| app.download());
    on!(on_apri_fuori, |app| app.open_outside());
    on!(on_torna, |app| app.back_to_feed());
    on!(on_salva, |app, id| app.keep(&id));
    on!(on_commenta, |app| app.comment());
    on!(on_carica_altri_commenti, |app| app.load_comments(true));
    on!(on_elimina_commento, |app, id| app.delete_comment(&id));
    on!(on_apri_amici, |app| app.request(Online::friends, |app, friends| match friends {
        Ok(friends) => app.show_friends(friends),
        Err(e) => app.refused(&e),
    }));
    on!(on_chiedi_amicizia, |app| app.ask_friend());
    on!(on_accetta, |app, who| app.change_friends(move |o| o.befriend(&who).map(drop)));
    on!(on_rifiuta, |app, who| app.change_friends(move |o| o.unfriend(&who)));
    on!(on_sblocca, |app, who| app.change_friends(move |o| o.unblock(&who)));
    on!(on_rimuovi, |app, who, name| app.ask(Question::Social(Sure::Remove { handle: who.into(), name: name.into() })));
    on!(on_blocca, |app, who, name| app.ask(Question::Social(Sure::Block { handle: who.into(), name: name.into() })));
    on!(on_copia_nome, |app| app.copy_handle());
    on!(on_segnala_clip, |app, id| app.write_report(&id, false));
    on!(on_segnala_un_commento, |app, id| app.write_report(&id, true));
    on!(on_invia_segnalazione, |app| app.send_report());
    on!(on_apri_segnalazioni, |app| app.load_reported());
    on!(on_guarda_segnalata, |app, id| app.watch_reported(&id));
    on!(on_va_bene, |app, kind, target| app.judge(kind.into(), target.into(), false));
    on!(on_togli_segnalata, |app, kind, target| {
        app.ask(Question::Social(Sure::TakeDown { kind: kind.into(), target: target.into() }))
    });
    on!(on_condividi_clip, |app, id| app.share_local(id));
    on!(on_condividi_online, |app, id| app.share_online(&id));
    on!(on_conferma, |app| app.confirm_share());
    on!(on_di_nuovo, |app| app.share_again());
    on!(on_copia_link, |app, id| app.copy_link(&id));
    on!(on_smetti, |app| app.ask_unshare());
    on!(on_taglia, |app| app.cut_first());
    on!(on_annulla_caricamento, |app, n| app.stop_sending(n));
    on!(on_subito, |app, n| app.send_during_game(n));
    on!(on_link_caricamento, |app, n| app.copy_sent_link(n));
    on!(on_togli_caricamento, |app, n| app.forget_sending(n));
    on!(on_esci, |app| app.sign_out());
    on!(on_esci_altrove, |app| app.request(Online::sign_out_elsewhere, |app, done| match done {
        Ok(()) => app.say(t("Accesso chiuso su tutti gli altri dispositivi")),
        Err(e) => app.refused(&e),
    }));
    on!(on_collega, |app, steam| app.sign_in(steam, true));
    on!(on_scollega, |app, steam| app.unlink(steam));
    on!(on_scarica_dati, |app| app.export_data());
    on!(on_elimina_account, |app| app.ask(Question::Social(Sure::DeleteAccount)));
}

type Everything = (clip_online::Account, Vec<Friend>, Vec<clip_online::Blocked>, clip_online::Page<clip_online::Clip>);

fn everything(o: &Online) -> Result<Everything> {
    Ok((o.me()?, o.friends()?, o.blocks()?, o.feed(None)?))
}

impl App {
    /// What the library shows without asking anybody.
    pub fn start_social(&self) {
        let who = std::fs::read(who_file()).ok().and_then(|b| serde_json::from_slice::<Who>(&b).ok());
        *self.social.who.borrow_mut() = who;
        self.read_shared();
    }

    /// The window closes: what was waiting its turn goes on without it.
    pub fn stop_social(&self) {
        self.social.sign_in.borrow().store(true, Ordering::Relaxed);
        self.social.watching.borrow().store(true, Ordering::Relaxed);
        if !self.has_engine() {
            return;
        }
        if let Some(program) = program("clip-upload.exe") {
            for waiting in self.social.sending.borrow().iter().filter(|s| s.phase == FaseCaricamento::InCoda) {
                let _ = upload::start(&program, &server(), &waiting.job, |_| {});
            }
        }
    }

    /// `None`, and said to the person, if Windows does not give the session back.
    fn online(&self) -> Option<Arc<Online>> {
        let mut online = self.social.online.borrow_mut();
        if online.is_none() {
            match Online::open(APP_NAME, &server()) {
                Ok(o) => *online = Some(Arc::new(o)),
                Err(e) => {
                    eprintln!("online: {e}");
                    drop(online);
                    self.say(explain(e.code()));
                    return None;
                }
            }
        }
        online.clone()
    }

    /// Asks the service something on another thread, and gives the answer to `done` on this one.
    fn request<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Online) -> Result<T> + Send + 'static,
        done: impl FnOnce(&App, Result<T>) + Send + 'static,
    ) {
        let Some(online) = self.online() else { return };
        let awake = self.social.awake.clone();
        std::thread::spawn(move || {
            let answer = wake(&online, &awake).and_then(|()| work(&online));
            match &answer {
                Err(Error::Offline(why)) => {
                    eprintln!("online: {why}");
                    *awake.lock().unwrap_or_else(PoisonError::into_inner) = None;
                }
                Ok(_) | Err(Error::Refused(_)) => {
                    *awake.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
                }
                _ => {}
            }
            on_window(move |app| {
                if matches!(answer, Err(Error::SignedOut)) {
                    app.signed_out();
                }
                done(app, answer);
            });
        });
    }

    fn refused(&self, e: &Error) {
        self.say(explain(e.code()));
        if matches!(e, Error::LoginAgain | Error::SignedOut) {
            if let Some(w) = self.window() {
                w.global::<Social>().set_accesso(FaseAccesso::Scelta);
            }
        }
    }

    // ---- The page

    fn open_social(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let social = &self.social;
        social.shown.set(true);
        let Some(online) = self.online() else {
            page.set_errore(t("Windows non mi restituisce l'accesso salvato.").into());
            return page.set_stato(StatoSocial::Errore);
        };
        if !online.signed_in() {
            self.signed_out();
            return;
        }
        if page.get_aggiorno() {
            return;
        }
        if page.get_stato() != StatoSocial::Pronto {
            page.set_stato(StatoSocial::Carico);
        }
        page.set_aggiorno(true);
        let visit = social.visit.get();
        self.request(everything, move |app, answer| {
            let Some(w) = app.window().filter(|_| app.social.visit.get() == visit) else { return };
            let page = w.global::<Social>();
            page.set_aggiorno(false);
            match answer {
                Ok((me, friends, blocked, feed)) => {
                    page.set_stato(StatoSocial::Pronto);
                    app.show_account(&me);
                    app.show_friends(friends);
                    app.show_blocked(blocked);
                    app.note_shared(&feed.items, me.clips);
                    *app.social.clips.borrow_mut() = feed.items;
                    app.set_next(feed.next);
                    app.show_feed();
                }
                Err(Error::SignedOut) => {}
                Err(e) if page.get_stato() == StatoSocial::Pronto => app.say(explain(e.code())),
                Err(e) => {
                    page.set_errore(explain(e.code()).into());
                    page.set_stato(StatoSocial::Errore);
                }
            }
        });
    }

    /// Lets go of everything the page used. Uploads go on.
    fn leave_social(&self) {
        let social = &self.social;
        if !social.shown.replace(false) {
            return;
        }
        social.visit.set(social.visit.get() + 1);
        social.watching.borrow().store(true, Ordering::Relaxed);
        *social.watched.borrow_mut() = None;
        self.forget_feed();
        windows_api::give_back();
    }

    fn forget_feed(&self) {
        let social = &self.social;
        social.loader.take();
        social.pictures.borrow_mut().clear();
        social.clips.borrow_mut().clear();
        social.next.take();
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        page.set_stato(StatoSocial::Chiuso);
        page.set_pagina(PaginaSocial::Clip);
        page.set_aggiorno(false);
        page.set_elenco(ModelRc::default());
        page.set_commenti(ModelRc::default());
        page.set_amici(ModelRc::default());
        page.set_ricevute(ModelRc::default());
        page.set_inviate(ModelRc::default());
        page.set_bloccati(ModelRc::default());
        page.set_segnalate(ModelRc::default());
        page.set_aperta(ClipOnline::default());
        page.set_mia_foto(Image::default());
        page.set_cerca_esito(SharedString::new());
    }

    fn set_next(&self, next: Option<String>) {
        if let Some(w) = self.window() {
            w.global::<Social>().set_altre(next.is_some());
        }
        *self.social.next.borrow_mut() = next;
    }

    fn more_clips(&self) {
        let (Some(w), Some(after)) = (self.window(), self.social.next.borrow().clone()) else { return };
        w.global::<Social>().set_aggiorno(true);
        let visit = self.social.visit.get();
        self.request(move |o| o.feed(Some(&after)), move |app, answer| {
            let Some(w) = app.window().filter(|_| app.social.visit.get() == visit) else { return };
            w.global::<Social>().set_aggiorno(false);
            match answer {
                Ok(more) => {
                    app.note_shared(&more.items, u64::MAX);
                    let mut clips = app.social.clips.borrow_mut();
                    let known: HashSet<String> = clips.iter().map(|c| c.id.clone()).collect();
                    clips.extend(more.items.into_iter().filter(|c| !known.contains(&c.id)));
                    drop(clips);
                    app.set_next(more.next);
                    app.show_feed();
                }
                Err(e) => app.refused(&e),
            }
        });
    }

    fn mine(&self, clip: &clip_online::Clip) -> bool {
        self.social.who.borrow().as_ref().is_some_and(|w| w.handle == clip.owner.handle)
    }

    fn card(&self, c: &clip_online::Clip) -> ClipOnline {
        let expiry = format::expiry(c.expires_at, now());
        ClipOnline {
            id: c.id.as_str().into(),
            titolo: c.title.as_str().into(),
            gioco: c.game.as_str().into(),
            autore: c.owner.display_name.as_str().into(),
            chi: c.owner.handle.as_str().into(),
            iniziali: format::initials(&c.owner.display_name).into(),
            foto: self.face(c.owner.avatar_url.as_deref()),
            quando: format::ago(c.created_at, now()).into(),
            durata: format::duration(Duration::from_millis(c.duration_ms)).into(),
            secondi: c.duration_ms as f32 / 1000.0,
            scadenza: expiry.text.into(),
            scade_oggi: expiry.soon,
            scaduta: expiry.over,
            visibile: seen_by(c.visibility),
            mia: self.mine(c),
            mi_piace: c.liked,
            piace: c.likes as i32,
            commenti: c.comments as i32,
            anteprima: if c.has_thumbnail { self.wanted(Wanted::Clip(c.id.clone())) } else { Image::default() },
        }
    }

    pub fn show_feed(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let clips = self.social.clips.borrow();
        let filter = page.get_filtro();
        let cards = clips.iter().map(|c| self.card(c)).filter(|c| match filter {
            1 => !c.scaduta,
            2 => c.mia,
            _ => true,
        });
        page.set_elenco(ModelRc::new(VecModel::from(cards.collect::<Vec<_>>())));
        let open = page.get_aperta().id;
        if let Some(c) = clips.iter().find(|c| c.id == open.as_str()) {
            page.set_aperta(self.card(c));
        }
    }

    /// Changes one clip wherever it is shown.
    fn edit_card(&self, id: &str, change: impl FnOnce(&mut clip_online::Clip)) {
        let mut clips = self.social.clips.borrow_mut();
        let Some(clip) = clips.iter_mut().find(|c| c.id == id) else { return };
        change(clip);
        let card = self.card(clip);
        drop(clips);
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        if page.get_aperta().id == id {
            page.set_aperta(card.clone());
        }
        update(&page.get_elenco(), |c| c.id == id, |c| *c = card.clone());
    }

    fn like(&self, id: &str) {
        let Some(on) = self.social.clips.borrow().iter().find(|c| c.id == id).map(|c| !c.liked) else { return };
        let set = |on: bool| {
            move |c: &mut clip_online::Clip| {
                c.liked = on;
                c.likes = if on { c.likes + 1 } else { c.likes.saturating_sub(1) };
            }
        };
        self.edit_card(id, set(on));
        let id = id.to_owned();
        let asked = id.clone();
        self.request(move |o| o.like(&asked, on), move |app, answer| {
            if let Err(e) = answer {
                app.edit_card(&id, set(!on));
                app.refused(&e);
            }
        });
    }

    // ---- Pictures

    fn face(&self, address: Option<&str>) -> Image {
        address.map(|a| self.wanted(Wanted::Face(a.to_owned()))).unwrap_or_default()
    }

    /// The picture, if it is here already. Otherwise it comes later, through [`App::online_picture`].
    fn wanted(&self, what: Wanted) -> Image {
        if let Some(here) = self.social.pictures.borrow().get(what.key()) {
            return here.clone();
        }
        // Faces are also asked for when the page is closed, by the dialogs that do not show them.
        let Some(online) = self.social.online.borrow().clone().filter(|_| self.social.shown.get()) else {
            return Image::default();
        };
        self.social.pictures.borrow_mut().insert(what.key().to_owned(), Image::default());
        let mut loader = self.social.loader.borrow_mut();
        let loader = loader.get_or_insert_with(|| {
            let (tx, asked) = channel::<Wanted>();
            let visit = self.social.visit.get();
            // It ends when the page closes and lets go of the sender.
            std::thread::spawn(move || {
                let _com = Com::new();
                for what in asked {
                    let (bytes, max) = match &what {
                        Wanted::Clip(id) => (online.thumbnail(id), PICTURE),
                        Wanted::Reported(id) => (online.reported_thumbnail(id), PICTURE),
                        Wanted::Face(address) => (online.picture(address), FACE),
                    };
                    let Some((w, h, rgb)) = bytes.ok().and_then(|b| windows_api::decode_picture(&b, max)) else { continue };
                    on_window(move |app| {
                        if app.social.visit.get() == visit {
                            let pixels = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&rgb, w, h);
                            app.online_picture(&what, Image::from_rgb8(pixels));
                        }
                    });
                }
            });
            tx
        });
        let _ = loader.send(what);
        Image::default()
    }

    fn online_picture(&self, what: &Wanted, picture: Image) {
        self.social.pictures.borrow_mut().insert(what.key().to_owned(), picture.clone());
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let mut open = page.get_aperta();
        match what {
            Wanted::Clip(id) => {
                update(&page.get_elenco(), |c| c.id == id.as_str(), |c| c.anteprima = picture.clone());
                if open.id == id.as_str() {
                    open.anteprima = picture;
                    page.set_aperta(open);
                }
            }
            Wanted::Reported(id) => {
                update(&page.get_segnalate(), |s| s.id == id.as_str(), |s| s.anteprima = picture.clone());
            }
            Wanted::Face(address) => {
                let whose = self.handles_with(address);
                let theirs = |handle: &SharedString| whose.contains(handle.as_str());
                update(&page.get_elenco(), |c| theirs(&c.chi), |c| c.foto = picture.clone());
                update(&page.get_commenti(), |c| theirs(&c.chi), |c| c.foto = picture.clone());
                for people in [page.get_amici(), page.get_ricevute(), page.get_inviate()] {
                    update(&people, |p| theirs(&p.chi), |p| p.foto = picture.clone());
                }
                if theirs(&page.get_mio_chi()) {
                    page.set_mia_foto(picture.clone());
                }
                if theirs(&open.chi) {
                    open.foto = picture;
                    page.set_aperta(open);
                }
            }
        }
    }

    fn handles_with(&self, address: &str) -> HashSet<String> {
        let social = &self.social;
        let clips = social.clips.borrow();
        let friends = social.friends.borrow();
        let owners = clips.iter().map(|c| (&c.owner.handle, &c.owner.avatar_url));
        let people = friends.iter().flatten().map(|f| (&f.handle, &f.avatar_url));
        let mut found: HashSet<String> =
            owners.chain(people).filter(|(_, a)| a.as_deref() == Some(address)).map(|(h, _)| h.clone()).collect();
        found.extend(social.faces.borrow().iter().filter(|(_, a)| *a == address).map(|(h, _)| h.clone()));
        found
    }

    // ---- Account

    fn sign_in(&self, steam: bool, linking: bool) {
        let Some(w) = self.window() else { return };
        let social = &self.social;
        social.steam.set(steam);
        social.linking.set(linking);
        // The one before, when the browser is opened again.
        social.sign_in.borrow().store(true, Ordering::Relaxed);
        let stop = Arc::<AtomicBool>::default();
        *social.sign_in.borrow_mut() = stop.clone();
        w.global::<Social>().set_accesso(FaseAccesso::Sveglio);

        let current = stop.clone();
        let work = move |o: &Online| {
            if stop.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let shown = stop.clone();
            let open = move |url: &str| {
                on_window(move |app| {
                    if let Some(w) = app.window().filter(|_| !shown.load(Ordering::Relaxed)) {
                        w.global::<Social>().set_accesso(FaseAccesso::Browser);
                    }
                });
                clip_online::open_browser(url)
            };
            let new = if linking {
                o.link(provider(steam), open, &stop).map(|()| false)
            } else {
                let device = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
                o.sign_in(provider(steam), &device, open, &stop)
            }?;
            Ok((new, o.me()?))
        };
        self.request(work, move |app, answer| {
            // Cancelled, or started again.
            if current.load(Ordering::Relaxed) {
                return;
            }
            let Some(w) = app.window() else { return };
            let page = w.global::<Social>();
            match answer {
                Ok((new, me)) => {
                    app.show_account(&me);
                    page.set_accesso(if new { FaseAccesso::Nome } else { FaseAccesso::Chiuso });
                    windows_api::bring_to_front(app.handle());
                    if !new {
                        app.after_sign_in();
                    }
                }
                Err(e) => {
                    let text = match &e {
                        Error::Cancelled => t("La conferma nel browser non è arrivata in tempo. Puoi riprovare quando vuoi."),
                        Error::Refused(code) if code == "already_linked" || code == "login_taken" => {
                            t("Questo accesso appartiene già a un altro account.")
                        }
                        Error::Refused(code) if code != "banned" && code != "too_many_requests" => {
                            t("Il browser non ha confermato l'accesso. Riprova, oppure usa l'altro servizio.")
                        }
                        e => explain(e.code()),
                    };
                    page.set_accesso_errore(text.into());
                    page.set_accesso(FaseAccesso::Errore);
                }
            }
        });
    }

    fn after_sign_in(&self) {
        self.read_shared();
        if self.social.shown.get() {
            self.open_social();
        }
        if let Some(clip) = self.social.then_share.take() {
            self.share_local(clip);
        } else if !self.social.linking.get() {
            self.say(t("Accesso riuscito"));
        }
    }

    fn stop_sign_in(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        self.social.sign_in.borrow().store(true, Ordering::Relaxed);
        // The account exists already, with the name it was given.
        let named = page.get_accesso() == FaseAccesso::Nome;
        page.set_accesso(FaseAccesso::Chiuso);
        if named {
            self.after_sign_in();
        } else {
            self.social.then_share.set(None);
        }
    }

    fn show_account(&self, me: &clip_online::Account) {
        let who = Who { id: me.id.clone(), handle: me.handle.clone() };
        let file = who_file();
        let write = || {
            std::fs::create_dir_all(file.parent().unwrap_or(&file))?;
            std::fs::write(&file, serde_json::to_vec(&who)?)
        };
        // Without it only the labels of the library are missing, until the next visit.
        let _: std::io::Result<()> = write();
        let other = self.social.who.borrow().as_ref().is_none_or(|w| w.id != who.id);
        *self.social.who.borrow_mut() = Some(who);
        if other {
            self.read_shared();
        }
        if let Some(address) = &me.avatar_url {
            self.social.faces.borrow_mut().insert(me.handle.clone(), address.clone());
        }
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        page.set_mio_nome(me.display_name.as_str().into());
        page.set_mio_chi(me.handle.as_str().into());
        page.set_nuovo_nome(me.display_name.as_str().into());
        page.set_nuovo_chi(me.handle.as_str().into());
        page.set_nome_errore(SharedString::new());
        page.set_mie_iniziali(format::initials(&me.display_name).into());
        page.set_mia_foto(self.face(me.avatar_url.as_deref()));
        page.set_con_discord(me.logins.iter().any(|l| l == "discord"));
        page.set_con_steam(me.logins.iter().any(|l| l == "steam"));
        page.set_gestore(me.moderator);
        page.set_da_decidere(me.open_reports as i32);
    }

    fn save_names(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        if page.get_nome_occupato() {
            return;
        }
        page.set_nome_errore(SharedString::new());
        page.set_nome_occupato(true);
        let (handle, name) = (clean_handle(&page.get_nuovo_chi()), page.get_nuovo_nome().trim().to_owned());
        let edit = move |o: &Online| {
            o.edit_me(&Edit { handle: Some(&handle), display_name: Some(&name), ..Default::default() })
        };
        self.request(edit, |app, answer| {
            let Some(w) = app.window() else { return };
            let page = w.global::<Social>();
            page.set_nome_occupato(false);
            match answer {
                Ok(me) => {
                    app.show_account(&me);
                    if page.get_accesso() == FaseAccesso::Nome {
                        page.set_accesso(FaseAccesso::Chiuso);
                        app.after_sign_in();
                    } else {
                        app.say(t("Profilo salvato"));
                        app.open_social();
                    }
                }
                Err(e) => page.set_nome_errore(explain(e.code()).into()),
            }
        });
    }

    fn unlink(&self, steam: bool) {
        self.request(move |o| o.unlink(provider(steam)).and_then(|()| o.me()), |app, answer| match answer {
            Ok(me) => app.show_account(&me),
            Err(e) => app.refused(&e),
        });
    }

    fn copy_handle(&self) {
        let Some(handle) = self.social.who.borrow().as_ref().map(|w| w.handle.clone()) else { return };
        if windows_api::copy_text(self.handle(), &handle) {
            self.say(t("Nome utente copiato: mandalo a chi vuoi come amico"));
        }
    }

    fn sign_out(&self) {
        self.stop_all_sending();
        self.request(
            // Also without a network this PC forgets the session.
            |o| Ok(o.sign_out().is_ok()),
            |app, told| {
                if let Some(online) = app.social.online.borrow().as_ref().filter(|_| told.is_err()) {
                    let _ = online.sign_out();
                }
                app.signed_out();
                app.say(t("Sei uscito dall'account su questo PC"));
            },
        );
    }

    /// The session is over: nothing of the account stays on screen.
    fn signed_out(&self) {
        let social = &self.social;
        let had = social.who.take().is_some();
        let _ = std::fs::remove_file(who_file());
        social.friends.take();
        social.faces.borrow_mut().clear();
        if had {
            let _ = std::fs::remove_dir_all(watched_dir());
        }
        self.read_shared();
        self.forget_feed();
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        page.set_mio_chi(SharedString::new());
        page.set_gestore(false);
        page.set_condividi(false);
        page.set_segnala(false);
        if social.shown.get() {
            page.set_stato(StatoSocial::Fuori);
        }
    }

    fn export_data(&self) {
        let folder = self.clips_dir();
        self.request(
            move |o| {
                let data = o.export()?;
                std::fs::create_dir_all(&folder)?;
                let file = folder.join(t("I miei dati online.json"));
                std::fs::write(&file, data)?;
                Ok(file)
            },
            |app, answer| match answer {
                Ok(file) => app.say(&say!("Dati salvati in {file}", file = file.display())),
                Err(e) => app.refused(&e),
            },
        );
    }

    /// The person said yes.
    pub fn social_sure(&self, sure: Sure) {
        match sure {
            Sure::Remove { handle, .. } => self.change_friends(move |o| o.unfriend(&handle)),
            Sure::Block { handle, .. } => self.change_friends(move |o| o.block(&handle)),
            Sure::Unshare { clip } => self.unshare(clip),
            Sure::TakeDown { kind, target } => self.judge(kind, target, true),
            Sure::DeleteAccount => {
                self.stop_all_sending();
                self.request(Online::delete_account, |app, answer| match answer {
                    Ok(()) => {
                        app.signed_out();
                        app.say(t("Account eliminato. Le clip sul PC sono rimaste"));
                    }
                    Err(e) => app.refused(&e),
                });
            }
        }
    }

    // ---- Friends

    fn show_friends(&self, friends: Vec<Friend>) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let list = |relation: &str| {
            let people = friends.iter().filter(|f| f.relation == relation).map(|f| Persona {
                chi: f.handle.as_str().into(),
                nome: f.display_name.as_str().into(),
                iniziali: format::initials(&f.display_name).into(),
                foto: self.face(f.avatar_url.as_deref()),
            });
            ModelRc::new(VecModel::from(people.collect::<Vec<_>>()))
        };
        if self.social.shown.get() {
            page.set_amici(list("friends"));
            page.set_ricevute(list("incoming"));
            page.set_inviate(list("requested"));
        }
        page.set_vedono_amici(friends_who_see(Some(&friends)).into());
        *self.social.friends.borrow_mut() = Some(friends);
    }

    fn show_blocked(&self, blocked: Vec<clip_online::Blocked>) {
        let Some(w) = self.window() else { return };
        let people = blocked.into_iter().map(|b| Persona {
            iniziali: format::initials(&b.display_name).into(),
            chi: b.handle.into(),
            nome: b.display_name.into(),
            foto: Image::default(),
        });
        w.global::<Social>().set_bloccati(ModelRc::new(VecModel::from(people.collect::<Vec<_>>())));
    }

    /// A change among friends also changes whose clips are seen.
    fn change_friends(&self, change: impl FnOnce(&Online) -> Result<()> + Send + 'static) {
        self.request(change, |app, answer| match answer {
            Ok(()) => app.open_social(),
            Err(e) => app.refused(&e),
        });
    }

    fn ask_friend(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let handle = clean_handle(&page.get_cerca_chi());
        if handle.is_empty() || page.get_cerco() {
            return;
        }
        page.set_cerco(true);
        page.set_cerca_esito(SharedString::new());
        let asked = handle.clone();
        self.request(move |o| Ok((o.befriend(&asked)?, o.friends()?)), move |app, answer| {
            let Some(w) = app.window() else { return };
            let page = w.global::<Social>();
            page.set_cerco(false);
            page.set_cerca_errore(answer.is_err());
            page.set_cerca_esito(match &answer {
                Ok((true, _)) => say!("Ora tu e @{handle} siete amici", handle).into(),
                Ok((false, _)) => say!("Richiesta inviata a @{handle}", handle).into(),
                Err(e) => match e.code() {
                    "not_found" => t("Nessuna persona con questo nome utente").into(),
                    "yourself" => t("Questo è il tuo nome utente").into(),
                    code => explain(code).into(),
                },
            });
            if let Ok((now_friends, friends)) = answer {
                page.set_cerca_chi(SharedString::new());
                app.show_friends(friends);
                if now_friends {
                    app.open_social();
                }
            }
        });
    }

    // ---- Watching

    fn watch(&self, id: &str) {
        let Some(w) = self.window() else { return };
        let Some(card) = self.social.clips.borrow().iter().find(|c| c.id == id).map(|c| self.card(c)) else { return };
        let page = w.global::<Social>();
        page.set_aperta(card);
        page.set_commenti(ModelRc::default());
        page.set_altri_commenti(false);
        page.set_nuovo_commento(SharedString::new());
        page.set_pagina(PaginaSocial::Guarda);
        w.global::<Anteprima>().set_testa(0.0);
        self.download();
        self.load_comments(false);
    }

    /// The clip on the page, to play it.
    fn download(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let clip = page.get_aperta();
        self.close_preview();
        self.social.watching.borrow().store(true, Ordering::Relaxed);
        page.set_scaricata(-1);
        page.set_solo_fuori(false);
        *self.social.watched.borrow_mut() = None;
        if clip.scaduta {
            return page.set_non_si_vede(if clip.mia {
                t("La copia online è scaduta. Con «Gestisci» puoi condividerla di nuovo.").into()
            } else {
                t("La copia online è scaduta.").into()
            });
        }
        page.set_non_si_vede(SharedString::new());
        let stop = Arc::<AtomicBool>::default();
        *self.social.watching.borrow_mut() = stop.clone();
        let (current, id) = (stop.clone(), clip.id.to_string());
        let work = move |o: &Online| {
            let mut last = None;
            fetch(o, &id, &mut |have, total| {
                let percent = (have * 100 / total.max(1)) as i32;
                if last != Some(percent) {
                    last = Some(percent);
                    let stop = stop.clone();
                    on_window(move |app| {
                        if let Some(w) = app.window().filter(|_| !stop.load(Ordering::Relaxed)) {
                            w.global::<Social>().set_scaricata(percent);
                        }
                    });
                }
                !stop.load(Ordering::Relaxed)
            })
        };
        self.request(work, move |app, answer| {
            if current.load(Ordering::Relaxed) {
                return;
            }
            let Some(w) = app.window() else { return };
            let page = w.global::<Social>();
            match answer {
                Ok(path) => {
                    *app.social.watched.borrow_mut() = Some(path.clone());
                    app.play_file(path);
                }
                Err(e) => {
                    page.set_scaricata(-1);
                    page.set_non_si_vede(explain(e.code()).into());
                    if e.code() == "expired" {
                        app.edit_card(&page.get_aperta().id, |c| c.expires_at = None);
                    }
                }
            }
        });
    }

    /// The preview could not open the clip: it stays possible to see it in the PC's own player.
    pub fn cannot_play(&self) {
        let Some(w) = self.window().filter(|_| self.social.watched.borrow().is_some()) else { return };
        let page = w.global::<Social>();
        page.set_scaricata(-1);
        page.set_solo_fuori(true);
        page.set_non_si_vede(t("Questa clip non si vede qui dentro.").into());
    }

    fn open_outside(&self) {
        if let Some(path) = &*self.social.watched.borrow() {
            if !windows_api::open(path) {
                self.say(t("Il video non si apre"));
            }
        }
    }

    fn back_to_feed(&self) {
        *self.social.watched.borrow_mut() = None;
        let Some(w) = self.window() else { return };
        self.social.watching.borrow().store(true, Ordering::Relaxed);
        self.close_preview();
        let page = w.global::<Social>();
        page.set_pagina(PaginaSocial::Clip);
        page.set_aperta(ClipOnline::default());
        page.set_commenti(ModelRc::default());
    }

    /// Puts a friend's clip in the library, for good.
    fn keep(&self, id: &str) {
        let Some(clip) = self.social.clips.borrow().iter().find(|c| c.id == id).cloned() else { return };
        self.say(t("Salvo la clip sul tuo PC…"));
        let folder = self.clips_dir().join(paths::safe_name(&clip.game));
        let title = clip.title.clone();
        let work = move |o: &Online| {
            let copy = fetch(o, &clip.id, &mut |_, _| true)?;
            std::fs::create_dir_all(&folder)?;
            let to = export::free_name(&folder, &clip.title);
            std::fs::copy(copy, &to)?;
            let (width, height, fps) =
                clip_media::clip_info(&to).map_or((clip.width, clip.height, 30), |i| (i.width, i.height, i.fps));
            Ok(NewClip {
                path: to,
                game: clip.game,
                duration: Duration::from_millis(clip.duration_ms),
                width,
                height,
                fps,
                origin: SaveOrigin::Interface,
            })
        };
        self.request(work, move |app, answer| match answer {
            Ok(clip) => app.add_kept(&clip, &title),
            Err(e) => app.refused(&e),
        });
    }

    fn load_comments(&self, more: bool) {
        let Some(w) = self.window() else { return };
        let id = w.global::<Social>().get_aperta().id.to_string();
        let after = self.social.comments_next.take().filter(|_| more);
        let asked = id.clone();
        self.request(move |o| o.comments(&asked, after.as_deref()), move |app, answer| {
            let Some(w) = app.window() else { return };
            let page = w.global::<Social>();
            // Another clip is open now.
            if page.get_aperta().id != id.as_str() {
                return;
            }
            // Without them the clip can be watched all the same.
            let Ok(found) = answer else { return };
            let day = windows_api::local_time;
            let (today, yesterday) = (day(now()), day(now() - 86_400));
            let mut all: Vec<Commento> = if more { page.get_commenti().iter().collect() } else { Vec::new() };
            for c in found.items {
                if let Some(address) = &c.avatar_url {
                    app.social.faces.borrow_mut().insert(c.handle.clone(), address.clone());
                }
                let when = match (day(c.created_at), today, yesterday) {
                    (Some(then), Some(today), Some(yesterday)) => format::date(then, today, yesterday),
                    _ => String::new(),
                };
                all.push(Commento {
                    id: c.id.into(),
                    iniziali: format::initials(&c.display_name).into(),
                    foto: app.face(c.avatar_url.as_deref()),
                    chi: c.handle.into(),
                    nome: c.display_name.into(),
                    quando: when.into(),
                    testo: c.body.into(),
                    si_elimina: c.can_delete,
                });
            }
            page.set_commenti(ModelRc::new(VecModel::from(all)));
            page.set_altri_commenti(found.next.is_some());
            *app.social.comments_next.borrow_mut() = found.next;
        });
    }

    fn comment(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let (id, body) = (page.get_aperta().id.to_string(), page.get_nuovo_commento().trim().to_owned());
        if body.is_empty() || page.get_commento_in_invio() {
            return;
        }
        page.set_commento_in_invio(true);
        let asked = id.clone();
        self.request(move |o| o.comment(&asked, &body), move |app, answer| {
            let Some(w) = app.window() else { return };
            let page = w.global::<Social>();
            page.set_commento_in_invio(false);
            match answer {
                Ok(()) => {
                    app.edit_card(&id, |c| c.comments += 1);
                    if page.get_aperta().id == id.as_str() {
                        page.set_nuovo_commento(SharedString::new());
                        app.load_comments(false);
                    }
                }
                Err(e) => app.refused(&e),
            }
        });
    }

    fn delete_comment(&self, id: &str) {
        let Some(w) = self.window() else { return };
        let clip = w.global::<Social>().get_aperta().id.to_string();
        let id = id.to_owned();
        self.request(move |o| o.delete_comment(&id), move |app, answer| match answer {
            Ok(()) => {
                app.edit_card(&clip, |c| c.comments = c.comments.saturating_sub(1));
                app.load_comments(false);
            }
            Err(e) => app.refused(&e),
        });
    }

    // ---- Reports

    fn write_report(&self, id: &str, comment: bool) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let what = if comment {
            let Some(c) = page.get_commenti().iter().find(|c| c.id == id) else { return };
            format!("{}: {}", c.nome, c.testo.replace('\n', " ")).into()
        } else {
            page.get_aperta().titolo
        };
        *self.social.reporting.borrow_mut() = id.to_owned();
        page.set_segnala_commento(comment);
        page.set_segnala_cosa(what);
        page.set_motivo(-1);
        page.set_nota(SharedString::new());
        page.set_segnala_errore(SharedString::new());
        page.set_segnala_occupato(false);
        page.set_segnala(true);
    }

    fn send_report(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let Some(reason) = usize::try_from(page.get_motivo()).ok().and_then(|n| REASONS.get(n)).copied() else { return };
        if page.get_segnala_occupato() {
            return;
        }
        page.set_segnala_errore(SharedString::new());
        page.set_segnala_occupato(true);
        let (id, comment, note) = (self.social.reporting.borrow().clone(), page.get_segnala_commento(), page.get_nota());
        let (asked, note) = (id.clone(), note.trim().to_owned());
        let work = move |o: &Online| {
            o.report(if comment { Target::Comment(&asked) } else { Target::Clip(&asked) }, reason, &note)
        };
        self.request(work, move |app, answer| {
            let Some(w) = app.window() else { return };
            let page = w.global::<Social>();
            // The person may have closed the dialog, or be reporting something else now.
            let here = page.get_segnala() && *app.social.reporting.borrow() == id;
            if here {
                page.set_segnala_occupato(false);
            }
            match answer {
                Ok(()) => {
                    if here {
                        page.set_segnala(false);
                    }
                    app.say(t("Segnalazione inviata. Grazie: la guarderemo appena possibile"));
                }
                Err(e) if here => page.set_segnala_errore(explain(e.code()).into()),
                Err(e) => app.refused(&e),
            }
        });
    }

    fn load_reported(&self) {
        let Some(w) = self.window() else { return };
        w.global::<Social>().set_leggo_segnalate(true);
        let visit = self.social.visit.get();
        self.request(Online::reports, move |app, answer| {
            let Some(w) = app.window() else { return };
            w.global::<Social>().set_leggo_segnalate(false);
            if app.social.visit.get() != visit {
                return;
            }
            match answer {
                Ok(list) => app.show_reported(&list),
                Err(e) => app.refused(&e),
            }
        });
    }

    fn show_reported(&self, list: &[Reported]) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let rows = list.iter().map(|r| {
            let by = format!("{} (@{})", r.display_name, r.handle);
            let clip = r.title.as_deref().unwrap_or_default();
            let (title, of) = match (r.kind.as_str(), r.game.as_deref().unwrap_or_default()) {
                ("clip", "") => (clip.to_owned(), by),
                ("clip", game) => (clip.to_owned(), format!("{by} · {game}")),
                ("comment", _) => (say!("Commento di {name}", name = r.display_name), say!("@{handle}, sotto «{clip}»", handle = r.handle, clip)),
                _ => (say!("Profilo di {name}", name = r.display_name), format!("@{}", r.handle)),
            };
            Segnalata {
                tipo: r.kind.as_str().into(),
                id: r.target.as_str().into(),
                titolo: title.into(),
                di: of.into(),
                testo: r.text.as_deref().unwrap_or_default().into(),
                motivi: reasons(&r.reports).into(),
                grave: r.reports.iter().any(|r| r.reason == "illegal" || r.reason == "minor_safety"),
                anteprima: if r.has_thumbnail { self.wanted(Wanted::Reported(r.target.clone())) } else { Image::default() },
                si_guarda: r.online,
            }
        });
        page.set_segnalate(ModelRc::new(VecModel::from(rows.collect::<Vec<_>>())));
        page.set_da_decidere(list.len() as i32);
    }

    /// In the browser, so that no copy stays on this PC.
    fn watch_reported(&self, id: &str) {
        let id = id.to_owned();
        self.request(move |o| Ok(clip_online::open_browser(&o.reported_video(&id)?)?), |app, answer| {
            if let Err(e) = answer {
                app.refused(&e);
            }
        });
    }

    fn judge(&self, kind: String, target: String, remove: bool) {
        let asked = target.clone();
        self.request(move |o| o.judge(&kind, &asked, remove).and_then(|()| o.reports()), move |app, answer| match answer {
            Ok(list) => {
                if remove {
                    app.social.clips.borrow_mut().retain(|c| c.id != target);
                    app.show_feed();
                }
                app.show_reported(&list);
                app.say(if remove { t("Tolto: non lo vede più nessuno") } else { t("Segnalazione chiusa: resta online") });
            }
            Err(e) => {
                app.refused(&e);
                // Somebody decided already, or its owner removed it.
                if e.code() == "not_found" {
                    app.load_reported();
                }
            }
        });
    }

    // ---- Sharing

    fn shared_list(&self) -> Option<SharedClips> {
        let who = self.social.who.borrow();
        SharedClips::open(&paths::data_dir(), &who.as_ref()?.id)
    }

    /// `clip-upload.exe` writes there too.
    fn read_shared(&self) {
        let all = self.shared_list().map(|l| l.all()).unwrap_or_default();
        *self.social.shared.borrow_mut() = all.into_iter().map(|s| (s.path.clone(), s)).collect();
        self.show_labels();
    }

    /// For the card of a clip in the library.
    pub fn online_label(&self, path: &Path) -> (SharedString, i32) {
        let shared = self.social.shared.borrow();
        let found = shared.get(path).map(|s| label(s, now()));
        found.map_or_else(Default::default, |(text, tone)| (text.into(), tone))
    }

    /// Brings what this PC knows up to date with clips just read from the service. `mine` is how many the person has
    /// online: when all of them are here, one that is missing no longer exists.
    fn note_shared(&self, clips: &[clip_online::Clip], mine: u64) {
        let Some(list) = self.shared_list() else { return };
        let here: HashMap<&str, &clip_online::Clip> =
            clips.iter().filter(|c| self.mine(c)).map(|c| (c.id.as_str(), c)).collect();
        let complete = here.len() as u64 >= mine;
        let known: Vec<Shared> = self.social.shared.borrow().values().cloned().collect();
        let mut changed = false;
        for old in known {
            match here.get(old.clip.as_str()) {
                Some(clip) => {
                    let new = Shared::new(&old.path, clip);
                    if new != old {
                        changed = true;
                        let _ = list.put(&new);
                    }
                }
                None if complete => {
                    changed = true;
                    let _ = list.remove(&old.path);
                }
                None => {}
            }
        }
        if changed {
            self.read_shared();
        }
    }

    fn share_local(&self, id: i32) {
        let (Some(w), Some(record)) = (self.window(), self.records.borrow().get(&id).cloned()) else {
            return self.say(t("Prova: con le clip vere qui si condivide"));
        };
        let Some(online) = self.online() else { return };
        let page = w.global::<Social>();
        if !online.signed_in() {
            self.signed_out();
            self.social.then_share.set(Some(id));
            return page.set_accesso(FaseAccesso::Scelta);
        }
        if self.social.who.borrow().is_none() {
            // What was shared is kept by account: first find out whose it is.
            return self.request(|o| o.me(), move |app, answer| match answer {
                Ok(me) => {
                    app.show_account(&me);
                    app.share_local(id);
                }
                Err(e) => app.refused(&e),
            });
        }
        if self.social.sending.borrow().iter().any(|s| s.job.source == record.path && !finished(s.phase)) {
            return self.say(t("Questa clip si sta già caricando"));
        }
        let known = self.social.shared.borrow().get(&record.path).cloned();
        let shown = self.clips.borrow().iter().find(|c| c.id == id).cloned().unwrap_or_default();
        let mut card = ClipOnline {
            titolo: shown.titolo.clone(),
            gioco: shown.gioco,
            durata: shown.durata,
            anteprima: shown.anteprima,
            ..Default::default()
        };
        if let Some(known) = &known {
            let expiry = format::expiry(known.expires_at, now());
            card.id = known.clip.as_str().into();
            card.visibile = seen_by(known.visibility);
            card.scadenza = expiry.text.into();
            card.scade_oggi = expiry.soon;
            card.scaduta = expiry.over;
        }
        *self.social.chosen.borrow_mut() = Some(Chosen { path: Some(record.path.clone()), local: Some(id), online: None });
        page.set_troppo_lunga(record.duration.as_millis() as u64 > upload::MAX_MS);
        self.show_choice(&page, card, known.is_some());
        if let Some(known) = known {
            // It may have changed elsewhere.
            self.request(move |o| o.clip(&known.clip), move |app, answer| {
                let same = app.social.chosen.borrow().as_ref().is_some_and(|c| c.path.as_ref() == Some(&known.path));
                let Some(w) = app.window().filter(|_| same) else { return };
                let page = w.global::<Social>();
                match answer {
                    Ok(clip) => {
                        app.put_shared(&known.path, &clip);
                        if page.get_condividi() {
                            let mut card = page.get_scelta();
                            let fresh = app.card(&clip);
                            card.titolo = fresh.titolo;
                            card.visibile = fresh.visibile;
                            card.scadenza = fresh.scadenza;
                            card.scade_oggi = fresh.scade_oggi;
                            card.scaduta = fresh.scaduta;
                            if let Some(chosen) = &mut *app.social.chosen.borrow_mut() {
                                chosen.online = Some(clip);
                            }
                            // What the person is writing stays.
                            let (title, who) = (page.get_titolo(), page.get_visibile());
                            let before = page.get_scelta();
                            app.show_choice(&page, card, true);
                            if title != before.titolo {
                                page.set_titolo(title);
                            }
                            if who != before.visibile {
                                page.set_visibile(who);
                            }
                        }
                    }
                    Err(Error::Refused(code)) if code == "not_found" => {
                        app.drop_shared(&known.path);
                        if page.get_condividi() {
                            let card = ClipOnline { id: SharedString::new(), ..page.get_scelta() };
                            app.show_choice(&page, card, false);
                        }
                    }
                    Err(e) => page.set_condividi_errore(explain(e.code()).into()),
                }
            });
        }
    }

    fn share_online(&self, id: &str) {
        let Some(clip) = self.social.clips.borrow().iter().find(|c| c.id == id).cloned() else { return };
        let Some(w) = self.window() else { return };
        let path = self.social.shared.borrow().values().find(|s| s.clip == id).map(|s| s.path.clone());
        let card = self.card(&clip);
        *self.social.chosen.borrow_mut() = Some(Chosen { path, local: None, online: Some(clip) });
        let page = w.global::<Social>();
        page.set_troppo_lunga(false);
        self.show_choice(&page, card, true);
    }

    fn show_choice(&self, page: &Social, card: ClipOnline, online: bool) {
        let there = self.social.chosen.borrow().as_ref().and_then(|c| c.path.clone()).is_some_and(|p| p.is_file());
        page.set_titolo(card.titolo.clone());
        page.set_visibile(if online { card.visibile } else { 1 });
        page.set_scelta(card);
        page.set_gia_online(online);
        page.set_file_presente(there);
        page.set_condividi_errore(SharedString::new());
        page.set_condividi_occupato(false);
        page.set_vedono_amici(friends_who_see(self.social.friends.borrow().as_deref()).into());
        page.set_condividi(true);
        // Who will see it, by name. Asked every time: a friend may have accepted a moment ago.
        self.request(Online::friends, |app, answer| {
            if let Ok(friends) = answer {
                app.show_friends(friends);
            }
        });
    }

    fn put_shared(&self, path: &Path, clip: &clip_online::Clip) {
        if let Some(list) = self.shared_list() {
            let _ = list.put(&Shared::new(path, clip));
            self.read_shared();
        }
        self.forget_sent(path);
    }

    fn drop_shared(&self, path: &Path) {
        if let Some(list) = self.shared_list() {
            let _ = list.remove(path);
            self.read_shared();
        }
        self.forget_sent(path);
    }

    /// What the card of a finished upload says, and its link, may no longer be true.
    fn forget_sent(&self, path: &Path) {
        self.social.sending.borrow_mut().retain(|s| s.job.source != path || !finished(s.phase) || s.process.is_some());
        self.show_sending();
    }

    fn confirm_share(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let title = page.get_titolo().trim().to_owned();
        if title.is_empty() {
            return page.set_condividi_errore(explain("bad_title").into());
        }
        if page.get_gia_online() {
            return self.edit_shared(false);
        }
        let chosen = self.social.chosen.borrow().clone();
        let Some(path) = chosen.and_then(|c| c.path) else { return };
        let Some(record) = self.records.borrow().values().find(|r| r.path == path).cloned() else { return };
        let card = Card::New {
            title: title.clone(),
            game: record.game.chars().take(100).collect(),
            visibility: visibility(page.get_visibile()),
            duration_ms: (record.duration.as_millis() as u64).clamp(1, upload::MAX_MS),
            width: record.width.clamp(16, 8192),
            height: record.height.clamp(16, 8192),
        };
        page.set_condividi(false);
        self.send_clip(title, path, card);
    }

    fn share_again(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        if page.get_visibile() == 0 {
            return page.set_condividi_errore(t("Scegli prima chi può vederla: «Amici» o «Con link».").into());
        }
        self.edit_shared(true);
    }

    /// Saves title and visibility. With `again` it then puts a fresh copy online.
    fn edit_shared(&self, again: bool) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let (id, title) = (page.get_scelta().id.to_string(), page.get_titolo().trim().to_owned());
        let Some(path) = self.social.chosen.borrow().as_ref().map(|c| c.path.clone()) else { return };
        if title.is_empty() {
            return page.set_condividi_errore(explain("bad_title").into());
        }
        let who = visibility(page.get_visibile());
        page.set_condividi_errore(SharedString::new());
        page.set_condividi_occupato(true);
        self.request(move |o| o.edit_clip(&id, Some(&title), None, Some(who)), move |app, answer| {
            let Some(w) = app.window() else { return };
            let page = w.global::<Social>();
            page.set_condividi_occupato(false);
            match answer {
                Ok(clip) => {
                    page.set_condividi(false);
                    if let Some(path) = &path {
                        app.put_shared(path, &clip);
                    }
                    let fresh = clip.clone();
                    app.edit_card(&clip.id, move |c| *c = fresh);
                    match path.filter(|_| again) {
                        Some(path) => app.send_clip(clip.title.clone(), path, Card::Again { clip: clip.id }),
                        None => app.say(match clip.visibility {
                            Visibility::Private => t("Ora la vedi solo tu"),
                            Visibility::Friends => t("Ora la vedono i tuoi amici"),
                            Visibility::Link => t("Ora la vede chi ha il link"),
                        }),
                    }
                }
                Err(e) => page.set_condividi_errore(explain(e.code()).into()),
            }
        });
    }

    fn ask_unshare(&self) {
        let Some(w) = self.window() else { return };
        let clip = w.global::<Social>().get_scelta().id.to_string();
        self.ask(Question::Social(Sure::Unshare { clip }));
    }

    fn unshare(&self, id: String) {
        let asked = id.clone();
        self.request(move |o| o.delete_clip(&asked), move |app, answer| match answer {
            Ok(()) => app.unshared(&id),
            Err(Error::Refused(code)) if code == "not_found" => app.unshared(&id),
            Err(e) => app.refused(&e),
        });
    }

    fn unshared(&self, id: &str) {
        let path = self.social.shared.borrow().values().find(|s| s.clip == id).map(|s| s.path.clone());
        if let Some(path) = path {
            self.drop_shared(&path);
        }
        self.social.clips.borrow_mut().retain(|c| c.id != id);
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        page.set_condividi(false);
        if page.get_aperta().id == id {
            self.back_to_feed();
        }
        if self.social.shown.get() {
            self.show_feed();
        }
        self.say(t("Non è più online. L'originale è ancora sul tuo PC"));
    }

    fn copy_link(&self, id: &str) {
        let shared = self.social.shared.borrow().values().find(|s| s.clip == id).and_then(|s| s.share_url.clone());
        let feed = || self.social.clips.borrow().iter().find(|c| c.id == id).and_then(|c| c.share_url.clone());
        self.copy_address(feed().or(shared));
    }

    fn copy_address(&self, address: Option<String>) {
        self.say(match address {
            Some(address) if windows_api::copy_text(self.handle(), &address) => t("Link copiato: chi lo riceve può guardare la clip"),
            Some(_) => t("Gli appunti di Windows non hanno accettato il link: riprova"),
            None => t("Questa clip non ha un link"),
        });
    }

    /// Too long: the editor can save the good part as a new clip.
    fn cut_first(&self) {
        let Some(w) = self.window() else { return };
        w.global::<Social>().set_condividi(false);
        let local = self.social.chosen.borrow().as_ref().and_then(|c| c.local);
        if let Some(i) = w.get_elenco().iter().position(|c| Some(c.id) == local) {
            w.invoke_mostra_clip(i as i32);
        }
    }

    // ---- Uploads

    fn send_clip(&self, title: String, source: PathBuf, card: Card) {
        let Some(account) = self.social.who.borrow().as_ref().map(|w| w.id.clone()) else { return };
        let number = self.social.last_number.get() + 1;
        self.social.last_number.set(number);
        let folder = paths::data_dir().join("uploads");
        std::thread::spawn(move || {
            let picture = folder.join(format!("{}-{number}.jpg", std::process::id()));
            let made = Com::new().and_then(|_com| {
                let jpeg = windows_api::encode_jpeg(&windows_api::thumbnail(&source, 480, 270)?)?;
                std::fs::create_dir_all(&folder).ok()?;
                std::fs::write(&picture, jpeg).ok()
            });
            let job = Job {
                source,
                start_ms: 0,
                end_ms: None,
                card,
                account,
                picture: made.map(|()| picture),
                during_game: false,
            };
            on_window(move |app| {
                app.social.sending.borrow_mut().push(Sending {
                    number,
                    title,
                    job,
                    phase: FaseCaricamento::InCoda,
                    percent: 0,
                    reason: String::new(),
                    link: None,
                    process: None,
                    stopped: false,
                    again: false,
                });
                app.send_next();
            });
        });
    }

    /// One at a time: making the copies together would slow the PC down.
    fn send_next(&self) {
        let mut sending = self.social.sending.borrow_mut();
        if !sending.iter().any(|s| s.process.is_some()) {
            if let Some(next) = sending.iter_mut().find(|s| s.phase == FaseCaricamento::InCoda) {
                let number = next.number;
                let started = program("clip-upload.exe").ok_or(None).and_then(|program| {
                    let tell = move |progress| on_window(move |app| app.sending_progress(number, progress));
                    upload::start(&program, &server(), &next.job, tell).map_err(Some)
                });
                match started {
                    Ok(process) => {
                        next.process = Some(process);
                        next.phase = FaseCaricamento::Preparo;
                    }
                    Err(e) => {
                        next.phase = FaseCaricamento::Fallito;
                        next.reason = match e {
                            None => t("Manca clip-upload.exe: reinstalla Ciak.").into(),
                            Some(e) => say!("Il caricamento non parte: {e}", e),
                        };
                    }
                }
            }
        }
        drop(sending);
        self.show_sending();
    }

    fn sending_progress(&self, number: i32, progress: Option<Progress>) {
        let mut sending = self.social.sending.borrow_mut();
        let Some(position) = sending.iter().position(|s| s.number == number) else { return };
        let one = &mut sending[position];
        let (mut online, mut with_link) = (false, false);
        match progress {
            Some(Progress::Waiting) => one.phase = FaseCaricamento::Gioco,
            Some(Progress::Preparing(p)) => (one.phase, one.percent) = (FaseCaricamento::Preparo, p.into()),
            Some(Progress::Uploading(p)) => (one.phase, one.percent) = (FaseCaricamento::Carico, p.into()),
            Some(Progress::Done { share_url, .. }) => {
                one.phase = FaseCaricamento::Fatto;
                with_link = share_url.is_some();
                one.link = share_url;
                online = true;
            }
            Some(Progress::Failed { reason }) => {
                one.phase = FaseCaricamento::Fallito;
                one.reason = match reason.as_str() {
                    "cancelled" => t("Ciak si è chiuso prima della fine: condividila di nuovo."),
                    code => explain(code),
                }
                .into();
            }
            None => {
                one.process = None;
                if one.again {
                    // Finished just before it was stopped: nothing to do again.
                    one.again = false;
                    if one.phase != FaseCaricamento::Fatto {
                        one.job.during_game = true;
                        one.phase = FaseCaricamento::InCoda;
                    }
                } else if one.stopped && one.phase != FaseCaricamento::Fatto {
                    forget_picture(&one.job);
                    sending.remove(position);
                } else if !finished(one.phase) {
                    one.phase = FaseCaricamento::Fallito;
                    one.reason = t("Il caricamento si è interrotto: riprova.").into();
                }
                drop(sending);
                return self.send_next();
            }
        }
        drop(sending);
        self.show_sending();
        if online {
            // With nothing left to press, the card goes away by itself.
            if !with_link {
                slint::Timer::single_shot(DONE_STAYS, move || on_window(move |app| app.forget_sending(number)));
            }
            self.read_shared();
            if self.social.shown.get() {
                self.open_social();
            }
        }
    }

    fn show_sending(&self) {
        let Some(w) = self.window() else { return };
        let page = w.global::<Social>();
        let rows: Vec<Caricamento> = self
            .social
            .sending
            .borrow()
            .iter()
            .map(|s| Caricamento {
                numero: s.number,
                titolo: s.title.as_str().into(),
                fase: s.phase,
                percento: s.percent,
                motivo: s.reason.as_str().into(),
                link: s.link.is_some(),
            })
            .collect();
        let shown = page.get_caricamenti();
        // The same rows: only what changed is drawn again, and a button keeps the focus.
        if shown.row_count() == rows.len() && shown.iter().zip(&rows).all(|(a, b)| a.numero == b.numero) {
            for (i, row) in rows.into_iter().enumerate() {
                shown.set_row_data(i, row);
            }
        } else {
            page.set_caricamenti(ModelRc::new(VecModel::from(rows)));
        }
    }

    fn stop_sending(&self, number: i32) {
        let mut sending = self.social.sending.borrow_mut();
        let Some(position) = sending.iter().position(|s| s.number == number) else { return };
        match &mut sending[position] {
            Sending { process: Some(process), stopped, .. } => {
                *stopped = true;
                process.cancel();
            }
            waiting => {
                forget_picture(&waiting.job);
                sending.remove(position);
            }
        }
        drop(sending);
        self.show_sending();
    }

    fn stop_all_sending(&self) {
        let all: Vec<i32> = self.social.sending.borrow().iter().map(|s| s.number).collect();
        all.into_iter().for_each(|n| self.stop_sending(n));
    }

    fn send_during_game(&self, number: i32) {
        let mut sending = self.social.sending.borrow_mut();
        if let Some(one) = sending.iter_mut().find(|s| s.number == number) {
            if let Some(process) = &mut one.process {
                one.again = true;
                process.cancel();
            }
        }
    }

    fn copy_sent_link(&self, number: i32) {
        let link = self.social.sending.borrow().iter().find(|s| s.number == number).and_then(|s| s.link.clone());
        self.copy_address(link);
        self.forget_sending(number);
    }

    fn forget_sending(&self, number: i32) {
        self.social.sending.borrow_mut().retain(|s| s.number != number || s.process.is_some());
        self.show_sending();
    }
}

fn finished(phase: FaseCaricamento) -> bool {
    matches!(phase, FaseCaricamento::Fatto | FaseCaricamento::Fallito)
}

fn forget_picture(job: &Job) {
    if let Some(picture) = &job.picture {
        let _ = std::fs::remove_file(picture);
    }
}

fn watched_dir() -> PathBuf {
    paths::data_dir().join("online").join("watched")
}

/// The copy of a clip, downloaded unless it is here from the last time.
fn fetch(o: &Online, id: &str, progress: clip_online::Watching) -> Result<PathBuf> {
    o.watch(id, &Cache::open(watched_dir(), WATCHED_SPACE)?, progress)
}

/// Changes the rows that match, in place.
fn update<T: Clone + 'static>(model: &ModelRc<T>, matches: impl Fn(&T) -> bool, change: impl Fn(&mut T)) {
    for i in 0..model.row_count() {
        if let Some(mut row) = model.row_data(i).filter(&matches) {
            change(&mut row);
            model.set_row_data(i, row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn friend(name: &str, relation: &str) -> Friend {
        Friend { handle: name.into(), display_name: name.into(), avatar_url: None, relation: relation.into(), since: 0 }
    }

    #[test]
    fn says_who_will_watch() {
        assert!(friends_who_see(None).contains("solo i tuoi amici confermati"));
        assert!(friends_who_see(Some(&[friend("Ugo", "incoming")])).contains("non la vede nessuno"));
        let two = [friend("Marta", "friends"), friend("Ugo", "requested"), friend("Luca", "friends")];
        let text = friends_who_see(Some(&two));
        assert!(text.contains("2 amici: Marta, Luca.") && !text.contains("Ugo"), "{text}");
        let many: Vec<_> = (0..9).map(|i| friend(&format!("A{i}"), "friends")).collect();
        assert!(friends_who_see(Some(&many)).contains("A5 e altri 3."));
    }

    #[test]
    fn labels_of_the_library() {
        let shared = |visibility, expires_at| Shared {
            path: "a".into(),
            clip: "x".into(),
            visibility,
            expires_at,
            share_url: None,
        };
        let day = 86_400;
        assert_eq!(label(&shared(Visibility::Friends, Some(5 * day)), 0), ("Amici · Scade tra 5 giorni".into(), 1));
        assert_eq!(label(&shared(Visibility::Link, Some(7200)), 0), ("Con link · Scade tra 2 ore".into(), 3));
        assert_eq!(label(&shared(Visibility::Link, Some(5)), 9), ("Scaduta".into(), 4));
        assert_eq!(label(&shared(Visibility::Private, Some(day)), 0).0, "Privata");
    }

    #[test]
    fn reasons_are_counted_with_their_notes() {
        let report = |reason: &str, note: &str| clip_online::Report { reason: reason.into(), note: note.into(), created_at: 0 };
        let all = [report("spam", "link strani"), report("illegal", ""), report("spam", ""), report("new_one", "boh")];
        assert_eq!(reasons(&all), "Spam o truffa × 2\n«link strani»\nContenuto illegale\nAltro\n«boh»");
    }

    #[test]
    fn names_as_people_write_them() {
        assert_eq!(clean_handle("  @Marta_V94 "), "marta_v94");
    }
}
