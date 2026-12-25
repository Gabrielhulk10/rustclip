use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clip_server::{State, admin, auth, config, copies, db, jobs, rate, share, storage, web};

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt().with_target(false).with_ansi(false).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["serve"] => serve().await,
        ["migrate"] => match database("DATABASE_OWNER_URL") {
            Ok(url) => db::migrate(&url).await,
            Err(e) => Err(e),
        },
        ["admin", rest @ ..] => moderate(rest).await,
        _ => Err(format!("serve\nmigrate\n{}", admin::HELP)),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn moderate(args: &[&str]) -> Result<(), String> {
    let pool = db::connect(&database("DATABASE_URL")?).await?;
    println!("{}", admin::run(&pool, args).await?);
    Ok(())
}

/// The address of the database, refused if the connection could be read on the way.
fn database(name: &str) -> Result<String, String> {
    let url = config::required(name)?;
    if !db::is_protected(&url) && config::read("INSECURE_DEV")?.as_deref() != Some("true") {
        return Err(format!("{name} must end with ?sslmode=verify-full"));
    }
    Ok(url)
}

async fn serve() -> Result<(), String> {
    let config = config::Config::from_env()?;
    let http = reqwest::Client::builder()
        .https_only(!config.insecure)
        // Nobody we talk to has a reason to send us elsewhere.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    if config.discord.is_none() {
        tracing::warn!("DISCORD_CLIENT_ID is missing: only Steam sign-in works");
    }
    let listen = config.listen;
    let app = Arc::new(State {
        db: db::connect(&database("DATABASE_URL")?).await?,
        storage: storage::Storage::new(&config.storage, http.clone())?,
        views: copies::Views::default(),
        http,
        limiter: rate::Limiter::default(),
        presence: share::Presence::default(),
        providers: auth::Providers::default(),
        config,
    });
    tokio::spawn(jobs::run(app.clone()));
    let listener = tokio::net::TcpListener::bind(listen).await.map_err(|e| format!("{listen}: {e}"))?;
    tracing::info!(%listen, "ready");
    axum::serve(listener, web::router(app).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(stop())
        .await
        .map_err(|e| e.to_string())
}

async fn stop() {
    let mut term = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(term) => term,
        Err(_) => return std::future::pending().await,
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
