mod api;
mod app;
mod demo;
mod store;
mod ui;

use std::{fmt, net::SocketAddr};

use anyhow::Context;
use clap::Parser;
use tracing_subscriber::EnvFilter;

/// Tidemark server: receives change events from agents and webhooks and
/// serves them to the web UI, the CLI and MCP clients.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Address to listen on.
    #[arg(long, env = "TIDEMARK_LISTEN", default_value = "127.0.0.1:7800")]
    listen: SocketAddr,

    /// Database to store changes in.
    #[arg(
        long,
        conflicts_with = "demo",
        env = "TIDEMARK_DATABASE_URL",
        default_value = "sqlite://tidemark.db?mode=rwc"
    )]
    database_url: String,

    /// Bearer token agents must send to POST /v1/events. Ingest is off without it.
    #[arg(long, env = "TIDEMARK_INGEST_TOKEN", hide_env_values = true)]
    ingest_token: Option<String>,

    /// Days to keep changes, counted from when each change happened.
    #[arg(
        long,
        env = "TIDEMARK_RETENTION_DAYS",
        default_value_t = 90,
        value_parser = clap::value_parser!(u16).range(1..)
    )]
    retention_days: u16,

    /// Start with a sample incident in a throwaway in-memory database, so the
    /// UI has something to show before any source is connected.
    #[arg(long, env = "TIDEMARK_DEMO")]
    demo: bool,
}

// Written by hand so the ingest token never reaches a log line.
impl fmt::Debug for Args {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Args")
            .field("listen", &self.listen)
            .field("database_url", &self.database_url)
            .field("ingest_token", &self.ingest_token.as_ref().map(|_| "***"))
            .field("retention_days", &self.retention_days)
            .field("demo", &self.demo)
            .finish()
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .json()
        .init();

    let args = Args::parse();
    check_listen(args.listen)?;
    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| {
            format!(
                "could not listen on {}; set --listen or TIDEMARK_LISTEN to a free address",
                args.listen
            )
        })?;
    let database_url = if args.demo {
        "sqlite::memory:"
    } else {
        &args.database_url
    };
    let store = store::Store::connect(database_url)
        .await
        .with_context(|| {
            format!(
                "could not open the database at {database_url}; check --database-url or TIDEMARK_DATABASE_URL"
            )
        })?;
    let mut state = app::AppState::new(store.clone(), args.ingest_token);
    if args.demo {
        let now = time::OffsetDateTime::now_utc();
        let loaded = demo::load_changes(&store, &state.redactor, now).await?;
        state.demo = Some(std::sync::Arc::new(demo::replay(now)?));
        tracing::info!(
            changes = loaded,
            "loaded the demo incident into an in-memory database"
        );
    }
    tracing::info!(addr = %args.listen, version = env!("CARGO_PKG_VERSION"), ingest = state.ingest_token.is_some(), demo = args.demo, "listening");

    tokio::spawn(expire_old_changes(
        store.clone(),
        time::Duration::days(args.retention_days.into()),
    ));

    axum::serve(listener, app::router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("server stopped unexpectedly")
}

/// The read API has no authentication until the security work lands, so the
/// server must not be reachable from other machines.
fn check_listen(addr: SocketAddr) -> anyhow::Result<()> {
    anyhow::ensure!(
        addr.ip().is_loopback(),
        "refusing to listen on {addr}: the read API has no authentication yet, so \
         Tidemark only listens on a loopback address such as 127.0.0.1"
    );
    Ok(())
}

/// Deletes changes past retention at startup and then every hour, and
/// actors held for a day without their change.
async fn expire_old_changes(store: store::Store, retention: time::Duration) {
    let mut every_hour = tokio::time::interval(std::time::Duration::from_hours(1));
    loop {
        every_hour.tick().await;
        let cutoff = time::OffsetDateTime::now_utc() - retention;
        match store.delete_older_than(cutoff).await {
            Ok(0) => {}
            Ok(deleted) => tracing::info!(deleted, "expired old changes"),
            Err(err) => tracing::error!(error = format!("{err:#}"), "could not expire old changes"),
        }
        let day_ago = time::OffsetDateTime::now_utc() - time::Duration::days(1);
        if let Err(err) = store.expire_pending_actors(day_ago).await {
            tracing::error!(error = format!("{err:#}"), "could not expire held actors");
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.ok();
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Args, check_listen};

    #[test]
    fn args_debug_hides_ingest_token() {
        let args = Args::parse_from(["tidemark", "--ingest-token", "abc"]);
        assert!(!format!("{args:?}").contains("abc"), "{args:?}");
    }

    #[test]
    fn retention_defaults_to_90_days_and_rejects_zero() {
        let args = Args::parse_from(["tidemark"]);
        assert_eq!(args.retention_days, 90);
        assert!(Args::try_parse_from(["tidemark", "--retention-days", "0"]).is_err());
    }

    #[test]
    fn demo_conflicts_with_database_url() {
        assert!(Args::parse_from(["tidemark", "--demo"]).demo);
        assert!(
            Args::try_parse_from(["tidemark", "--demo", "--database-url", "sqlite://x.db"])
                .is_err()
        );
    }

    #[test]
    fn refuses_non_loopback_listen_until_reads_are_authenticated() {
        for ok in ["127.0.0.1:7800", "[::1]:7800"] {
            assert!(check_listen(ok.parse().unwrap()).is_ok(), "{ok}");
        }
        let err = check_listen("0.0.0.0:7800".parse().unwrap()).unwrap_err();
        assert_eq!(
            err.to_string(),
            "refusing to listen on 0.0.0.0:7800: the read API has no authentication yet, so \
             Tidemark only listens on a loopback address such as 127.0.0.1"
        );
    }
}
