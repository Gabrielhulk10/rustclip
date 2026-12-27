//! Tries the real sign-in from a console: opens the browser, waits, says who came back.
//! The session stays in Credential Manager, where the app looks for it.

use std::io::{self, Write};
use std::sync::atomic::AtomicBool;

use clip_online::{open_browser, Error, Online, Provider, Result, SERVER};

fn ask(question: &str) -> io::Result<String> {
    print!("{question} ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_lowercase())
}

fn try_it() -> Result<()> {
    let server = std::env::args().nth(1).unwrap_or_else(|| SERVER.to_owned());
    println!("Servizio: {server}\nLo sveglio, può volerci un minuto...");
    let online = Online::open(clip_shared::APP_NAME, &server)?;
    online.wake()?;
    println!("Il servizio risponde.\n");

    let me = match online.me() {
        // Never signed in, or the session of the last time has ended.
        Err(Error::SignedOut) => {
            let steam = ask("Accedi con: D = Discord, S = Steam?")? == "s";
            println!("Si apre il browser: completa l'accesso lì, poi torna qui.");
            let provider = if steam { Provider::Steam } else { Provider::Discord };
            let new = online.sign_in(provider, "Prova accesso", open_browser, &AtomicBool::new(false))?;
            println!("Accesso riuscito: account {}.", if new { "nuovo" } else { "già esistente" });
            online.me()?
        }
        other => other?,
    };
    println!("Nome: {} (@{})\nCollegato con: {}", me.display_name, me.handle, me.logins.join(", "));
    println!("Amici: {}. Clip: {} su {}.\n", online.friends()?.len(), me.clips, me.max_clips);

    if ask("Vuoi uscire dall'account? S = sì, Invio = resta collegato")? == "s" {
        online.sign_out()?;
        println!("Uscito.");
    }
    println!("\nPROVA RIUSCITA");
    Ok(())
}

fn main() -> io::Result<()> {
    if let Err(e) = try_it() {
        println!("\nPROVA NON RIUSCITA: {} ({e})", e.code());
    }
    ask("\nPremi Invio per chiudere.").map(|_| ())
}
