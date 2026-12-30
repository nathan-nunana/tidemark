//! `tm`: Tidemark from a terminal. `tm mcp` serves read-only MCP tools on
//! stdin and stdout, for AI agents, over the server's REST API.

mod api;
mod mcp;

use clap::{Parser, Subcommand};
use rmcp::ServiceExt;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "tm", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Serve read-only MCP tools on stdin and stdout: `list_changes`,
    /// `get_change`, `changes_before_alert` and `who_changed`.
    Mcp(Server),
}

#[derive(Debug, clap::Args)]
struct Server {
    /// The Tidemark server's base URL, such as <https://tidemark.example.com>.
    #[arg(long, env = "TIDEMARK_URL")]
    server_url: String,

    /// An agent token from the server's teams file. Reads are scoped to the
    /// agent's teams, and each one goes in the server's audit log. Not needed
    /// for a server without sign-in, reached on loopback.
    #[arg(long, env = "TIDEMARK_TOKEN", hide_env_values = true)]
    token: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Stdout carries the protocol, so logs go to stderr.
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();
    let Command::Mcp(server) = Cli::parse().command;
    let token = server.token.filter(|t| !t.trim().is_empty());
    let api = api::Api::new(&server.server_url, token)?;
    let running = mcp::Tools::new(api).serve(rmcp::transport::stdio()).await?;
    running.waiting().await?;
    Ok(())
}
