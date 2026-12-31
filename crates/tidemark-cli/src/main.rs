//! `tm`: Tidemark from a terminal. `tm changes` and `tm causes` print what
//! changed and what likely caused an alert; `tm mcp` serves read-only MCP
//! tools on stdin and stdout, for AI agents. All of them read the server's
//! REST API.

mod api;
mod cli;
mod mcp;

use std::io::Write as _;

use clap::{Parser, Subcommand};
use rmcp::ServiceExt;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "tm", version, about)]
struct Cli {
    #[command(flatten)]
    server: Server,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// What changed in a time window, newest first. Times are UTC.
    Changes(cli::Changes),
    /// The changes most likely to have caused an alert, with the points each
    /// ranking rule gave and why.
    Causes(cli::Causes),
    /// Serve read-only MCP tools on stdin and stdout: `list_changes`,
    /// `get_change`, `changes_before_alert` and `who_changed`.
    Mcp,
}

#[derive(Debug, clap::Args)]
struct Server {
    /// The Tidemark server's base URL, such as <https://tidemark.example.com>.
    /// Without a token, defaults to a server without sign-in on
    /// <http://127.0.0.1:7800>; with one, it must be given, so the token only
    /// goes where it was meant to.
    #[arg(long, env = "TIDEMARK_URL", global = true)]
    server_url: Option<String>,

    /// An agent token from the server's teams file. Reads are scoped to the
    /// agent's teams, and each one goes in the server's audit log. Not needed
    /// for a server without sign-in, reached on loopback.
    #[arg(long, env = "TIDEMARK_TOKEN", hide_env_values = true, global = true)]
    token: Option<String>,
}

/// Where `tm` looks without a token: a server without sign-in, as
/// `just server` runs it.
const LOCAL: &str = "http://127.0.0.1:7800";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Stdout carries the output or the MCP protocol, so logs go to stderr.
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();
    if let Err(reason) = run(Cli::parse()).await {
        eprintln!("tm: {}", cli::clean(&format!("{reason:#}")));
        std::process::exit(1);
    }
    Ok(())
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let token = cli.server.token.filter(|t| !t.trim().is_empty());
    let url = match (cli.server.server_url, &token) {
        (Some(url), _) => url,
        (None, None) => LOCAL.to_owned(),
        (None, Some(_)) => anyhow::bail!(
            "a token is set, so name the server it is for with --server-url or TIDEMARK_URL"
        ),
    };
    let api = api::Api::new(&url, token)?;
    let text = match cli.command {
        Command::Mcp => {
            let running = mcp::Tools::new(api).serve(rmcp::transport::stdio()).await?;
            running.waiting().await?;
            return Ok(());
        }
        Command::Changes(args) => cli::changes(&api, args).await,
        Command::Causes(args) => cli::causes(&api, args).await,
    };
    std::io::stdout().write_all(text.map_err(anyhow::Error::msg)?.as_bytes())?;
    Ok(())
}
