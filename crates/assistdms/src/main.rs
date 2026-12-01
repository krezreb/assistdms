use std::io::{BufRead, IsTerminal};

use anyhow::Context;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str =
    "usage: assistdms serve | worker | filer | migrate | create-user <username> [--admin]
       | set-password <username> [--admin]
  create-user and set-password read the password from the first line of stdin;
  set-password creates the user if needed and signs out its sessions
  env: DATABASE_URL, DATABASE_PASSWORD_FILE, LISTEN (default 127.0.0.1:8080), STATIC_DIR,
       MOUNTS (name=/path,...), SETTLE_SECONDS, MISSING_GRACE_SECONDS, MAX_FILE_MIB, MAX_PAGES,
       CACHE_DIR, OLLAMA_URL, EMBED_MODEL, CHAT_MODEL, ASK_MODEL, ASK_CONTEXT_TOKENS";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(std::io::stdout().is_terminal())
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["serve"] => serve().await,
        ["worker"] => {
            let cfg = assistdms::Config::from_env()?;
            let db = connect().await?;
            assistdms::MIGRATOR
                .run(&db)
                .await
                .context("database migration failed")?;
            tracing::info!("worker started");
            tokio::select! {
                result = assistdms::jobs::run_worker(db, cfg) => result,
                _ = shutdown() => Ok(()),
            }
        }
        ["filer"] => {
            let cfg = assistdms::Config::from_env()?;
            let db = connect().await?;
            assistdms::MIGRATOR
                .run(&db)
                .await
                .context("database migration failed")?;
            tracing::info!("filer started");
            tokio::select! {
                result = assistdms::jobs::run_filer(db, cfg) => result,
                _ = shutdown() => Ok(()),
            }
        }
        ["migrate"] => {
            assistdms::MIGRATOR.run(&connect().await?).await?;
            Ok(())
        }
        ["create-user", username, flags @ ..] if flags.is_empty() || flags == ["--admin"] => {
            let mut password = String::new();
            std::io::stdin().lock().read_line(&mut password)?;
            let password = password.trim_end_matches(['\r', '\n']);
            let db = connect().await?;
            let id = assistdms::create_user(&db, username, password, !flags.is_empty()).await?;
            println!("created user {username} ({id})");
            Ok(())
        }
        ["set-password", username, flags @ ..] if flags.is_empty() || flags == ["--admin"] => {
            let mut password = String::new();
            std::io::stdin().lock().read_line(&mut password)?;
            let password = password.trim_end_matches(['\r', '\n']);
            let db = connect().await?;
            let (id, created) =
                assistdms::set_password(&db, username, password, !flags.is_empty()).await?;
            let what = if created {
                "created user"
            } else {
                "set password for"
            };
            println!("{what} {username} ({id})");
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2)
        }
    }
}

async fn serve() -> anyhow::Result<()> {
    let cfg = assistdms::Config::from_env()?;
    let db = connect().await?;
    assistdms::MIGRATOR
        .run(&db)
        .await
        .context("database migration failed")?;
    let listen = std::env::var("LISTEN").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let listener = tokio::net::TcpListener::bind(&listen)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    tracing::info!("listening on {listen}");
    axum::serve(listener, assistdms::app(db, cfg))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn shutdown() {
    let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

async fn connect() -> anyhow::Result<PgPool> {
    let url = std::env::var("DATABASE_URL").context("DATABASE_URL is not set")?;
    let mut options: PgConnectOptions = url.parse().context("invalid DATABASE_URL")?;
    if let Some(file) = std::env::var_os("DATABASE_PASSWORD_FILE") {
        let password =
            std::fs::read_to_string(&file).context("cannot read DATABASE_PASSWORD_FILE")?;
        options = options.password(password.trim_end());
    }
    PgPoolOptions::new()
        .max_connections(10)
        .connect_with(options)
        .await
        .context("cannot connect to PostgreSQL")
}
