mod api;
mod app;
// Queries and retention are wired in by later changes; until then only
// their tests use them.
#[cfg_attr(not(test), expect(dead_code))]
mod store;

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
        env = "TIDEMARK_DATABASE_URL",
        default_value = "sqlite://tidemark.db?mode=rwc"
    )]
    database_url: String,

    /// Bearer token agents must send to POST /v1/events. Ingest is off without it.
    #[arg(long, env = "TIDEMARK_INGEST_TOKEN", hide_env_values = true)]
    ingest_token: Option<String>,
}

// Written by hand so the ingest token never reaches a log line.
impl fmt::Debug for Args {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Args")
            .field("listen", &self.listen)
            .field("database_url", &self.database_url)
            .field("ingest_token", &self.ingest_token.as_ref().map(|_| "***"))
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
    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| {
            format!(
                "could not listen on {}; set --listen or TIDEMARK_LISTEN to a free address",
                args.listen
            )
        })?;
    let store = store::Store::connect(&args.database_url)
        .await
        .with_context(|| {
            format!(
                "could not open the database at {}; check --database-url or TIDEMARK_DATABASE_URL",
                args.database_url
            )
        })?;
    tracing::info!(addr = %args.listen, version = env!("CARGO_PKG_VERSION"), ingest = args.ingest_token.is_some(), "listening");

    axum::serve(
        listener,
        app::router(app::AppState::new(store, args.ingest_token)),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .context("server stopped unexpectedly")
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

    use super::Args;

    #[test]
    fn args_debug_hides_ingest_token() {
        let args = Args::parse_from(["tidemark", "--ingest-token", "abc"]);
        assert!(!format!("{args:?}").contains("abc"), "{args:?}");
    }
}
