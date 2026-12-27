//! Tries a real upload with `clip-upload.exe`, which must be in the same folder together with
//! `clip-export.exe`. The clip can be dragged onto this program, or into its window.
//! `CLIP_SERVER` is the address of another server, for development.

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc;

use clip_online::upload::{self, Card, Job, Progress};
use clip_online::{open_browser, Error, Online, Result, Visibility, SERVER};

/// Enough to see that everything works, without using much of the free space.
const MAX_MS: u64 = 60_000;

fn ask(question: &str) -> io::Result<String> {
    print!("{question} ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

fn yes(question: &str) -> io::Result<bool> {
    Ok(ask(question)?.to_lowercase().starts_with('s'))
}

fn failed(text: impl Into<String>) -> Error {
    Error::Local(io::Error::other(text.into()))
}

fn try_it() -> Result<()> {
    let server = std::env::var("CLIP_SERVER").unwrap_or_else(|_| SERVER.to_owned());
    let folder = std::env::current_exe()?.parent().map(PathBuf::from).unwrap_or_default();
    let program = folder.join("clip-upload.exe");
    for needed in [&program, &folder.join("clip-export.exe")] {
        if !needed.exists() {
            return Err(failed(format!(
                "manca {}: estrai tutta la cartella, non solo questo programma",
                needed.display()
            )));
        }
    }
    println!("Sveglio il servizio, può volerci un minuto...");
    let online = Online::open(clip_shared::APP_NAME, &server)?;
    online.wake()?;
    println!("Collegato come {}.\n", online.me()?.display_name);

    let source = match std::env::args_os().nth(1) {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(ask("Trascina qui una clip corta e premi Invio:\n")?.trim_matches('"')),
    };
    let info = clip_media::clip_info(&source).map_err(|e| failed(format!("non riesco a leggere questa clip: {e}")))?;
    let duration_ms = (info.duration / (clip_core::TICKS_PER_SEC / 1000)) as u64;
    let shared_ms = duration_ms.min(MAX_MS);

    println!("Clip: {}", source.display());
    println!("{} secondi, {} x {}", duration_ms / 1000, info.width, info.height);
    println!("\nATTENZIONE: una copia leggera di questa clip andrà ONLINE.");
    if duration_ms > MAX_MS {
        println!("- Vanno online solo i primi {} secondi.", MAX_MS / 1000);
    }
    println!("- La vede solo chi ha il link, che compare alla fine. Chi ha il link può anche tenerne una copia.");
    println!("- Dopo 7 giorni sparisce, e alla fine puoi eliminarla subito.");
    println!("- L'originale resta sul PC e non cambia.\n");
    if !yes("Scrivi S e premi Invio per caricarla, solo Invio per annullare:")? {
        println!("\nAnnullato: non è andato online niente.");
        return Ok(());
    }

    let job = Job {
        source,
        start_ms: 0,
        end_ms: (duration_ms > MAX_MS).then_some(MAX_MS),
        card: Card::New {
            title: "Clip di prova".into(),
            game: String::new(),
            visibility: Visibility::Link,
            duration_ms: shared_ms,
            width: info.width,
            height: info.height,
        },
        picture: None,
        during_game: false,
    };
    let (tx, news) = mpsc::channel();
    let send = move |progress| {
        let _ = tx.send(progress);
    };
    let _upload = if server == SERVER {
        upload::start(&program, &job, send)?
    } else {
        upload::start_at(&program, &server, &job, send)?
    };
    let (mut clip, mut link) = (String::new(), None);
    while let Ok(Some(progress)) = news.recv() {
        match progress {
            Progress::Waiting => print!("\rC'è un gioco aperto: aspetto che lo chiudi.   "),
            Progress::Preparing(p) => print!("\rPreparo la copia leggera: {p}%   "),
            Progress::Uploading(p) => print!("\rCarico: {p}%                     "),
            Progress::Done { clip: id, share_url } => (clip, link) = (id, share_url),
            Progress::Failed { reason } => {
                println!();
                return Err(Error::Refused(reason));
            }
        }
        io::stdout().flush()?;
    }
    println!();
    let link = link.ok_or_else(|| failed("clip-upload.exe si è chiuso senza dare il link"))?;
    println!("\nCARICAMENTO RIUSCITO\n\nLink: {link}\n");
    println!("Lo apro nel browser: controlla che il video si veda e si senta.");
    if open_browser(&link).is_err() {
        println!("Il browser non si è aperto: copia il link a mano.");
    }
    if yes("\nScrivi S e premi Invio per eliminarla da internet, solo Invio per lasciarla 7 giorni:")? {
        online.delete_clip(&clip)?;
        println!("Eliminata.");
    }
    println!("\nPROVA RIUSCITA");
    Ok(())
}

fn main() -> io::Result<()> {
    match try_it() {
        Ok(()) => {}
        Err(Error::SignedOut) => println!("\nPROVA NON RIUSCITA: prima fai l'accesso con prova-accesso.exe"),
        Err(e) => println!("\nPROVA NON RIUSCITA: {} ({e})", e.code()),
    }
    ask("\nPremi Invio per chiudere.").map(|_| ())
}
