//! `tm`: Tidemark from a terminal. `tm changes` and `tm causes` print what
//! changed and what likely caused an alert; `tm mcp` serves read-only MCP
//! tools on stdin and stdout, for AI agents. All of them read the server's
//! REST API.

mod api;
mod cli;
mod mcp;

use std::io::Write as _;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, parser::ValueSource};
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

/// Fewest bytes an agent token may have.
const MIN_TOKEN_BYTES: usize = 32;

/// Where `tm` looks without a token: a server without sign-in, as
/// `just server` runs it.
const LOCAL: &str = "http://127.0.0.1:7800";

/// The secret flags given on the command line, where `ps` shows them to
/// everyone on the machine, each with the variable to set instead. A secret
/// flag is one whose variable's value `--help` hides.
fn secrets_on_command_line(
    command: &clap::Command,
    matches: &clap::ArgMatches,
) -> Vec<(String, String)> {
    command
        .get_arguments()
        .filter(|arg| arg.is_hide_env_values_set())
        .filter(|arg| matches.value_source(arg.get_id().as_str()) == Some(ValueSource::CommandLine))
        .filter_map(|arg| {
            let env = arg.get_env()?.to_string_lossy().into_owned();
            Some((arg.get_long()?.to_owned(), env))
        })
        .collect()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Stdout carries the output or the MCP protocol, so logs go to stderr.
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();
    let command = Cli::command();
    let matches = command.clone().get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|err| err.exit());
    for (flag, env) in secrets_on_command_line(&command, &matches) {
        tracing::warn!(
            "--{flag} was given on the command line, where ps shows it to everyone on this \
             machine; set {env} instead"
        );
    }
    if let Err(reason) = run(cli).await {
        eprintln!("tm: {}", cli::clean(&format!("{reason:#}")));
        std::process::exit(1);
    }
    Ok(())
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let token = cli.server.token.filter(|t| !t.trim().is_empty());
    // The teams file holds the token's unsalted SHA-256, so a short one
    // could be guessed from it.
    anyhow::ensure!(
        token.as_ref().is_none_or(|t| t.len() >= MIN_TOKEN_BYTES),
        "the token must be at least {MIN_TOKEN_BYTES} bytes; generate one with `openssl rand -hex 32`"
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_given_as_a_flag_is_named_before_or_after_the_command() {
        let command = Cli::command();
        for argv in [["tm", "--token", "t", "mcp"], ["tm", "mcp", "--token", "t"]] {
            let matches = command.clone().try_get_matches_from(argv).unwrap();
            assert_eq!(
                secrets_on_command_line(&command, &matches),
                [("token".to_owned(), "TIDEMARK_TOKEN".to_owned())],
                "{argv:?}"
            );
        }
        let matches = command.clone().try_get_matches_from(["tm", "mcp"]).unwrap();
        assert!(secrets_on_command_line(&command, &matches).is_empty());
    }

    #[tokio::test]
    async fn a_short_token_is_refused_without_showing_it() {
        let cli = Cli::try_parse_from([
            "tm",
            "--token",
            "short-token",
            "--server-url",
            "https://tm.test",
            "mcp",
        ])
        .unwrap();
        let err = run(cli).await.unwrap_err().to_string();
        assert!(
            err.starts_with("the token must be at least 32 bytes"),
            "{err}"
        );
        assert!(!err.contains("short-token"), "{err}");
    }
}
