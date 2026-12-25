//! Tries sharing between two real PCs from the command line, without the window.
//!
//! prova SERVER accedi [steam]      sign in with the browser
//! prova SERVER nome NOME           choose a name
//! prova SERVER amico NOME          ask or accept a friendship
//! prova SERVER condividi FILE      share a clip and stay on
//! prova SERVER feed                list the clips
//! prova SERVER guarda ID           download one, and say how fast

use std::io::Write;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use clip_online::{open_browser, Edit, NewClip, Online, Provider, Result, Visibility};
use clip_share::{Node, Options};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Err(e) = run(&args) {
        eprintln!("Non riuscito: {e}");
        std::process::exit(1);
    }
}

fn run(args: &[&str]) -> Result<()> {
    let [server, command @ ..] = args else {
        eprintln!("prova SERVER accedi [steam] | nome NOME | amico NOME | condividi FILE | feed | guarda ID");
        return Ok(());
    };
    let online = Arc::new(Online::open("clip-share prova", server)?);
    let runtime = tokio::runtime::Runtime::new()?;
    let node = || {
        let folder = std::env::temp_dir().join("clip-share-prova");
        runtime.block_on(Node::start(online.clone(), Options { folder, cache: 2 << 30, upload_limit: 0 }))
    };
    match command {
        ["accedi", rest @ ..] => {
            let provider = if *rest == ["steam"] { Provider::Steam } else { Provider::Discord };
            online.sign_in(provider, "prova", open_browser, &AtomicBool::new(false))?;
            println!("Accesso riuscito: {}", online.me()?.handle);
        }
        ["nome", name] => {
            let me = online.edit_me(&Edit { handle: Some(name), ..Default::default() })?;
            println!("Ora sei {}", me.handle);
        }
        ["amico", name] => println!("{}", if online.befriend(name)? { "Siete amici" } else { "Richiesta inviata" }),
        ["condividi", file] => {
            let node = node()?;
            runtime.block_on(async {
                node.set_sharing(true).await?;
                let title = Path::new(file).file_stem().map(|n| n.to_string_lossy()).unwrap_or_default();
                let card = NewClip {
                    title: &title,
                    game: "",
                    visibility: Visibility::Friends,
                    duration_ms: 1000,
                    width: 1920,
                    height: 1080,
                };
                let clip = online.publish(&card)?;
                node.share(&clip.id, Path::new(file)).await?;
                println!("Condivisa: {}\nLascia aperto. Invio per smettere.", clip.id);
                let _ = tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new())).await;
                node.stop().await;
                Ok::<(), clip_online::Error>(())
            })?;
        }
        ["feed"] => {
            for clip in online.feed(None)?.items {
                let state = if clip.on_pc { "disponibile" } else { "PC spento" };
                println!("{}  {}  di {}  {state}", clip.id, clip.title, clip.owner.handle);
            }
        }
        ["guarda", id] => {
            let (node, start) = (node()?, Instant::now());
            let file = runtime.block_on(node.watch(id, |p| {
                let how = if p.indirect { "tramite relay" } else { "diretto" };
                print!("\r{}% {how}     ", p.received * 100 / p.total.max(1));
                std::io::stdout().flush().is_ok()
            }))?;
            println!("\n{} in {:.1} secondi", file.display(), start.elapsed().as_secs_f64());
        }
        _ => return run(&[]),
    }
    Ok(())
}
