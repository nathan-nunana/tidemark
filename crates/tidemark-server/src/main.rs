mod api;
mod app;
mod auth;
mod cloudtrail;
mod cloudtrail_backfill;
mod cloudtrail_source;
mod demo;
mod github;
mod gitlab;
mod limits;
mod notify;
mod ranking;
mod retention;
mod senders;
mod services;
mod store;
mod teams;
mod terraform;
mod ui;

use std::{fmt, net::SocketAddr, sync::Arc};

use anyhow::Context;
use clap::{CommandFactory, FromArgMatches, Parser, parser::ValueSource};
use tracing_subscriber::EnvFilter;

/// Tidemark server: receives change events from agents and webhooks and
/// serves them to the web UI, the CLI and MCP clients.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Address to listen on.
    #[arg(long, env = "TIDEMARK_LISTEN", default_value = "127.0.0.1:7800")]
    listen: SocketAddr,

    /// Database to store changes in: a sqlite: URL, or a postgres: URL such
    /// as `postgres://tidemark:<password>@db.example.com/tidemark?sslmode=verify-full`.
    #[arg(
        long,
        conflicts_with = "demo",
        env = "TIDEMARK_DATABASE_URL",
        hide_env_values = true,
        default_value = "sqlite://tidemark.db?mode=rwc"
    )]
    database_url: String,

    /// Bearer token every cluster's agent may send to POST /v1/events. It
    /// writes for any cluster, so give each cluster its own token in
    /// --senders-file instead. Ingest is off without one of them.
    #[arg(long, env = "TIDEMARK_INGEST_TOKEN", hide_env_values = true)]
    ingest_token: Option<String>,

    /// YAML file listing the SHA-256 of each cluster's agent token, each CI
    /// job's Terraform token and each GitLab webhook's secret, with the
    /// cluster, AWS accounts or GitLab paths each writes for. See
    /// deploy/senders.example.yaml.
    #[arg(long, env = "TIDEMARK_SENDERS_FILE")]
    senders_file: Option<std::path::PathBuf>,

    /// Address for what agents, GitLab and GitHub send: POST /v1/events,
    /// /v1/actors, /v1/heartbeat and /v1/webhooks/gitlab and github. Nothing there reads
    /// changes, so unlike --listen it may be reachable from other machines.
    #[arg(long, env = "TIDEMARK_INTAKE_LISTEN")]
    intake_listen: Option<SocketAddr>,

    /// Secret token GitLab sends with each webhook, as set in the webhook's
    /// settings.
    #[arg(
        long,
        env = "TIDEMARK_GITLAB_WEBHOOK_SECRET",
        hide_env_values = true,
        requires = "intake_listen"
    )]
    gitlab_webhook_secret: Option<String>,

    /// Secret of the GitHub webhook, which GitHub signs each delivery with.
    /// GitHub webhooks are off without it.
    #[arg(
        long,
        env = "TIDEMARK_GITHUB_WEBHOOK_SECRET",
        hide_env_values = true,
        requires = "intake_listen"
    )]
    github_webhook_secret: Option<String>,

    /// Secret of the PagerDuty webhook subscription, which PagerDuty signs
    /// each delivery with. PagerDuty webhooks are off without it.
    #[arg(
        long,
        env = "TIDEMARK_PAGERDUTY_WEBHOOK_SECRET",
        hide_env_values = true,
        requires = "intake_listen"
    )]
    pagerduty_webhook_secret: Option<String>,

    /// Bearer token Alertmanager and Grafana send with alerts to /v1/alerts.
    /// Alerts are off without it.
    #[arg(long, env = "TIDEMARK_ALERT_TOKEN", hide_env_values = true)]
    alert_token: Option<String>,

    /// Bearer token CI sends with Terraform applies to /v1/terraform/applies.
    /// It writes for any AWS account, so give each CI job its own token in
    /// --senders-file instead. Terraform applies are off without one of them.
    #[arg(long, env = "TIDEMARK_TERRAFORM_TOKEN", hide_env_values = true)]
    terraform_token: Option<String>,

    /// Slack incoming webhook URL. Each firing alert's likely causes are
    /// posted there, and again at 5 and 15 minutes when they change.
    #[arg(long, env = "TIDEMARK_SLACK_WEBHOOK_URL", hide_env_values = true)]
    slack_webhook_url: Option<String>,

    /// PagerDuty REST API token. PagerDuty incidents get a note with their
    /// likely causes, and again at 5 and 15 minutes when they change.
    #[arg(
        long,
        env = "TIDEMARK_PAGERDUTY_API_TOKEN",
        hide_env_values = true,
        requires = "pagerduty_from"
    )]
    pagerduty_api_token: Option<String>,

    /// Email of the PagerDuty user that notes are written as.
    #[arg(
        long,
        env = "TIDEMARK_PAGERDUTY_FROM",
        requires = "pagerduty_api_token"
    )]
    pagerduty_from: Option<String>,

    /// PagerDuty's REST API: <https://api.eu.pagerduty.com> for an EU account.
    #[arg(
        long,
        env = "TIDEMARK_PAGERDUTY_API_URL",
        default_value = "https://api.pagerduty.com"
    )]
    pagerduty_api_url: String,

    /// SQS queue that EventBridge sends CloudTrail write calls to, as the
    /// Terraform module in deploy/terraform/cloudtrail sets up. Credentials
    /// come from the default AWS chain and need only receive and delete.
    #[arg(long, env = "TIDEMARK_CLOUDTRAIL_QUEUE_URL", conflicts_with = "demo")]
    cloudtrail_queue_url: Option<String>,

    /// Regions to load past CloudTrail write calls from at startup, from the
    /// event history. Needs cloudtrail:LookupEvents. Off without it.
    #[arg(
        long,
        env = "TIDEMARK_CLOUDTRAIL_BACKFILL_REGIONS",
        value_delimiter = ',',
        conflicts_with = "demo"
    )]
    cloudtrail_backfill_regions: Vec<String>,

    /// How many days back the first backfill of a region reaches. CloudTrail
    /// keeps 90.
    #[arg(
        long,
        env = "TIDEMARK_CLOUDTRAIL_BACKFILL_DAYS",
        default_value_t = cloudtrail_backfill::MAX_DAYS,
        value_parser = clap::value_parser!(u16).range(1..=90)
    )]
    cloudtrail_backfill_days: u16,

    /// Days to keep changes, counted from when each change happened.
    #[arg(
        long,
        env = "TIDEMARK_RETENTION_DAYS",
        default_value_t = 90,
        value_parser = clap::value_parser!(u16).range(1..)
    )]
    retention_days: u16,

    /// Days to keep changes from particular sources, overriding
    /// --retention-days for them, such as kubernetes=30,cloudtrail=180.
    #[arg(long, env = "TIDEMARK_SOURCE_RETENTION", value_delimiter = ',')]
    source_retention: Vec<retention::SourceDays>,

    /// Hours after which an open Alertmanager or Grafana alert that hasn't
    /// been sent again ends, at when it was last sent. Both resend a firing
    /// alert every repeat interval, so set this well above that interval.
    #[arg(
        long,
        env = "TIDEMARK_ALERT_STALE_HOURS",
        value_parser = clap::value_parser!(u16).range(1..=720)
    )]
    alert_stale_hours: Option<u16>,

    /// OIDC issuer URL. With the other --oidc flags, --public-url and
    /// --teams-file, reads need a sign-in and --listen may be any address.
    #[arg(
        long,
        env = "TIDEMARK_OIDC_ISSUER",
        requires_all = ["oidc_client_id", "oidc_client_secret", "public_url", "teams_file"],
        conflicts_with = "demo"
    )]
    oidc_issuer: Option<String>,

    /// Client ID registered with the OIDC provider.
    #[arg(long, env = "TIDEMARK_OIDC_CLIENT_ID", requires = "oidc_issuer")]
    oidc_client_id: Option<String>,

    /// Client secret registered with the OIDC provider.
    #[arg(
        long,
        env = "TIDEMARK_OIDC_CLIENT_SECRET",
        hide_env_values = true,
        requires = "oidc_issuer"
    )]
    oidc_client_secret: Option<String>,

    /// Scopes to ask the OIDC provider for. Okta and Dex only send groups
    /// when asked for `groups`.
    #[arg(
        long,
        env = "TIDEMARK_OIDC_SCOPES",
        value_delimiter = ',',
        default_value = "openid,email,profile"
    )]
    oidc_scopes: Vec<String>,

    /// The URL users reach Tidemark at, ending in /. The provider sends them
    /// back to <public-url>auth/callback. Must be HTTPS beyond loopback.
    #[arg(long, env = "TIDEMARK_PUBLIC_URL", requires = "oidc_issuer")]
    public_url: Option<openidconnect::url::Url>,

    /// YAML file mapping OIDC groups to the clusters, namespaces, AWS
    /// accounts and GitLab paths they may read. See deploy/teams.example.yaml.
    #[arg(long, env = "TIDEMARK_TEAMS_FILE", requires = "oidc_issuer")]
    teams_file: Option<std::path::PathBuf>,

    /// YAML file naming what each service depends on, drawn as links on the
    /// Replay map. See deploy/services.example.yaml.
    #[arg(long, env = "TIDEMARK_SERVICES_FILE")]
    services_file: Option<std::path::PathBuf>,

    /// YAML file with the ranking rules' weights and windows. See
    /// deploy/ranking.example.yaml. Without it, the defaults there apply.
    #[arg(long, env = "TIDEMARK_RANKING_FILE")]
    ranking_file: Option<std::path::PathBuf>,

    /// Start with a sample incident in a throwaway in-memory database, so the
    /// UI has something to show before any source is connected. It takes no
    /// changes, so without a services or ranking file it may listen beyond
    /// loopback, as in a container.
    #[arg(
        long,
        env = "TIDEMARK_DEMO",
        conflicts_with_all = ["intake_listen", "ingest_token", "senders_file", "terraform_token", "alert_token"]
    )]
    demo: bool,
}

/// A database URL with its password, if any, masked for logs and errors.
fn without_password(url: &str) -> String {
    if url.starts_with("sqlite:") {
        return url.to_owned();
    }
    let hidden = || "<database URL hidden>".to_owned();
    let Some((scheme, rest)) = url.split_once("://") else {
        return hidden();
    };
    // The credentials end at the last `@` of the authority. An `@` after it
    // means a password holds `/`, `?` or `#` unencoded, or the query holds
    // one, and then nothing can be shown safely.
    let (authority, after) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    if after.contains('@') {
        return hidden();
    }
    let (credentials, host) = match authority.rsplit_once('@') {
        Some((_, host)) => ("***@", host),
        None => ("", authority),
    };
    // The query may hold `password=`.
    let path = after.split(['?', '#']).next().unwrap_or("");
    format!("{scheme}://{credentials}{host}{path}")
}

/// Whether the server checks a Postgres database's certificate, judged from
/// the options sqlx itself parses, `PGSSLMODE` and the rest included. Off
/// loopback only `verify-full` counts: `verify-ca` takes any certificate a
/// public CA signed, for any host.
fn verifies_tls(url: &str) -> bool {
    use sqlx::{
        ConnectOptions,
        postgres::{PgConnectOptions, PgSslMode},
    };
    let Ok(options) = url.parse::<PgConnectOptions>() else {
        return false;
    };
    if matches!(options.get_ssl_mode(), PgSslMode::VerifyFull) {
        return true;
    }
    // `hostaddr` sends the connection somewhere other than the host.
    let elsewhere = options
        .to_url_lossy()
        .query_pairs()
        .any(|(key, _)| key == "hostaddr");
    options.get_socket().is_some()
        || (!elsewhere
            && matches!(
                options.get_host(),
                "localhost" | "127.0.0.1" | "::1" | "[::1]"
            ))
}

/// Fewest bytes a token or secret someone chooses may have, as
/// `openssl rand -hex 32` gives twice over. Senders and agents send them in
/// full, and the senders and teams files hold their unsalted SHA-256, so a
/// short one could be guessed from the hash.
const MIN_SECRET_BYTES: usize = 32;

/// Refuses a token or secret shorter than [`MIN_SECRET_BYTES`], naming the
/// flag but not the value. PagerDuty and the OIDC provider make their own
/// secrets, so theirs aren't checked.
fn check_secret_lengths(args: &Args) -> anyhow::Result<()> {
    let chosen = [
        ("--ingest-token", &args.ingest_token),
        ("--alert-token", &args.alert_token),
        ("--terraform-token", &args.terraform_token),
        ("--gitlab-webhook-secret", &args.gitlab_webhook_secret),
        ("--github-webhook-secret", &args.github_webhook_secret),
    ];
    for (flag, value) in chosen {
        if value.as_ref().is_some_and(|v| v.len() < MIN_SECRET_BYTES) {
            anyhow::bail!(
                "{flag} must be at least {MIN_SECRET_BYTES} bytes; generate one with \
                 `openssl rand -hex 32`"
            );
        }
    }
    Ok(())
}

/// Parses the command line, warning about each secret given on it.
fn parse_args() -> Args {
    let command = Args::command();
    let matches = command.clone().get_matches();
    let args = Args::from_arg_matches(&matches).unwrap_or_else(|err| err.exit());
    for (flag, env) in secrets_on_command_line(&command, &matches)
        .into_iter()
        // A SQLite path or a URL without a password is no secret.
        .filter(|(flag, _)| {
            flag != "database-url" || without_password(&args.database_url) != args.database_url
        })
    {
        tracing::warn!(
            "--{flag} was given on the command line, where ps shows it to everyone on this \
             machine; set {env} instead"
        );
    }
    args
}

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

// Written by hand so the ingest token never reaches a log line.
impl fmt::Debug for Args {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Args")
            .field("listen", &self.listen)
            .field("database_url", &without_password(&self.database_url))
            .field("ingest_token", &self.ingest_token.as_ref().map(|_| "***"))
            .field("senders_file", &self.senders_file)
            .field("intake_listen", &self.intake_listen)
            .field(
                "gitlab_webhook_secret",
                &self.gitlab_webhook_secret.as_ref().map(|_| "***"),
            )
            .field(
                "github_webhook_secret",
                &self.github_webhook_secret.as_ref().map(|_| "***"),
            )
            .field(
                "pagerduty_webhook_secret",
                &self.pagerduty_webhook_secret.as_ref().map(|_| "***"),
            )
            .field("alert_token", &self.alert_token.as_ref().map(|_| "***"))
            .field(
                "terraform_token",
                &self.terraform_token.as_ref().map(|_| "***"),
            )
            .field(
                "slack_webhook_url",
                &self.slack_webhook_url.as_ref().map(|_| "***"),
            )
            .field(
                "pagerduty_api_token",
                &self.pagerduty_api_token.as_ref().map(|_| "***"),
            )
            .field("pagerduty_from", &self.pagerduty_from)
            .field("pagerduty_api_url", &self.pagerduty_api_url)
            .field("cloudtrail_queue_url", &self.cloudtrail_queue_url)
            .field(
                "cloudtrail_backfill_regions",
                &self.cloudtrail_backfill_regions,
            )
            .field("cloudtrail_backfill_days", &self.cloudtrail_backfill_days)
            .field("retention_days", &self.retention_days)
            .field("source_retention", &self.source_retention)
            .field("alert_stale_hours", &self.alert_stale_hours)
            .field("oidc_issuer", &self.oidc_issuer)
            .field("oidc_client_id", &self.oidc_client_id)
            .field(
                "oidc_client_secret",
                &self.oidc_client_secret.as_ref().map(|_| "***"),
            )
            .field("oidc_scopes", &self.oidc_scopes)
            .field("public_url", &self.public_url)
            .field("teams_file", &self.teams_file)
            .field("services_file", &self.services_file)
            .field("ranking_file", &self.ranking_file)
            .field("demo", &self.demo)
            .finish()
    }
}

/// Loads the demo and keeps its agents beating. Without a services file,
/// the demo's map says what depends on what.
async fn load_demo(
    store: &store::Store,
    state: &mut app::AppState,
    own_services: bool,
) -> anyhow::Result<()> {
    let loaded = demo::load(state, own_services, time::OffsetDateTime::now_utc()).await?;
    tokio::spawn(demo::keep_agents_running(store.clone()));
    tracing::info!(
        changes = loaded,
        "loaded the demo into an in-memory database"
    );
    Ok(())
}

/// A token or webhook secret from `flag`. A blank one would let a blank
/// header through, so it is refused.
fn secret(value: Option<String>, flag: &str) -> anyhow::Result<Option<Arc<str>>> {
    value
        .map(|value| {
            anyhow::ensure!(!value.trim().is_empty(), "{flag} must not be blank");
            Ok(value.into())
        })
        .transpose()
}

/// Reads the senders file, refusing one that lists no one.
fn senders(path: Option<&std::path::Path>) -> anyhow::Result<Option<Arc<senders::Senders>>> {
    let Some(path) = path else { return Ok(None) };
    let senders = senders::Senders::load(path)?;
    anyhow::ensure!(
        !senders.is_empty(),
        "the senders file {} lists no one",
        path.display()
    );
    Ok(Some(Arc::new(senders)))
}

/// Warns about each shared token or secret still set, which writes for anyone.
fn warn_about_shared(state: &app::AppState) {
    for (set, flag, what) in [
        (
            state.ingest_token.is_some(),
            "--ingest-token",
            "changes for any cluster",
        ),
        (
            state.terraform_token.is_some(),
            "--terraform-token",
            "applies for any AWS account",
        ),
        (
            state.gitlab_secret.is_some(),
            "--gitlab-webhook-secret",
            "changes for any GitLab project",
        ),
    ] {
        if set {
            tracing::warn!(
                "{flag} writes {what}; give each sender its own token in --senders-file and \
                 drop the shared one"
            );
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .json()
        .init();

    let mut args = parse_args();
    check_secret_lengths(&args)?;
    let oidc = args
        .oidc_issuer
        .as_deref()
        .map(|issuer| oidc_settings(&args, issuer))
        .transpose()?;
    check_listen(args.listen, oidc.is_some() || args.holds_only_the_demo())?;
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
    if database_url.starts_with("postgres") && !verifies_tls(database_url) {
        tracing::warn!(
            "the Postgres URL doesn't verify the server's certificate; add sslmode=verify-full"
        );
    }
    let store = store::Store::connect(database_url).await.with_context(|| {
        format!(
            "could not open the database at {}; check --database-url or TIDEMARK_DATABASE_URL",
            without_password(database_url)
        )
    })?;
    let mut state = app::AppState::new(store.clone(), args.ingest_token.take());
    state.senders = senders(args.senders_file.as_deref())?;
    state.retention = Arc::new(retention::Retention::new(
        args.retention_days,
        &args.source_retention,
    )?);
    if let Some(settings) = oidc {
        let oidc = auth::Oidc::discover(settings).await?;
        state.oidc = Some(std::sync::Arc::new(oidc));
    }
    if let Some(path) = &args.services_file {
        state.services = Arc::new(services::Services::load(path)?);
    }
    if let Some(path) = &args.ranking_file {
        state.ranking = Arc::new(ranking::Rules::load(path)?);
    }
    state.alert_token = secret(args.alert_token.take(), "--alert-token")?;
    state.terraform_token = secret(args.terraform_token.take(), "--terraform-token")?;
    state.gitlab_secret = secret(args.gitlab_webhook_secret.take(), "--gitlab-webhook-secret")?;
    state.github_secret = secret(args.github_webhook_secret.take(), "--github-webhook-secret")?;
    state.pagerduty_secret = secret(
        args.pagerduty_webhook_secret.take(),
        "--pagerduty-webhook-secret",
    )?;
    warn_about_shared(&state);
    let intake_listener = match args.intake_listen {
        Some(addr) => {
            let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| {
                format!(
                    "could not listen for intake on {addr}; set --intake-listen or \
                     TIDEMARK_INTAKE_LISTEN to a free address"
                )
            })?;
            tracing::info!(addr = %addr, gitlab = state.gitlab_secret.is_some() || state.senders.as_ref().is_some_and(|s| s.has_gitlab()), github = state.github_secret.is_some(), "listening for agents and webhooks");
            Some(listener)
        }
        None => None,
    };
    if args.demo {
        load_demo(&store, &mut state, args.services_file.is_none()).await?;
    }
    tracing::info!(addr = %args.listen, version = env!("CARGO_PKG_VERSION"), ingest = state.ingest_token.is_some() || state.senders.as_ref().is_some_and(|s| s.has_clusters()), sign_in = state.oidc.is_some(), demo = args.demo, "listening");

    state.cloudtrail = spawn_cloudtrail(&args, &store, &state.redactor);

    tokio::spawn(expire_old_changes(
        store.clone(),
        state.retention.clone(),
        args.alert_stale_hours,
    ));
    state.notifier = notifier(&mut args)?;
    if state.notifier.is_some() {
        tokio::spawn(notify::run(state.clone()));
    }

    serve(listener, intake_listener, state).await
}

/// Serves the read listener, and the intake listener when there is one,
/// until the server is told to stop.
async fn serve(
    listener: tokio::net::TcpListener,
    intake_listener: Option<tokio::net::TcpListener>,
    state: app::AppState,
) -> anyhow::Result<()> {
    let (reads_handle, intake_handle) = (axum_server::Handle::new(), axum_server::Handle::new());
    tokio::spawn(limits::stop_on_signal(
        vec![reads_handle.clone(), intake_handle.clone()],
        shutdown_signal(),
    ));
    let reads = limits::serve(
        listener,
        app::router(state.clone()),
        limits::HEADER_TIMEOUT,
        reads_handle,
    );
    match intake_listener {
        None => reads.await,
        Some(listener) => {
            let intake = limits::serve(
                listener,
                app::intake_router(state),
                limits::HEADER_TIMEOUT,
                intake_handle,
            );
            tokio::try_join!(reads, intake).map(|_| ())
        }
    }
    .context("server stopped unexpectedly")
}

/// Starts the CloudTrail queue reader and backfill, when they are set up,
/// and says whether either is.
fn spawn_cloudtrail(
    args: &Args,
    store: &store::Store,
    redactor: &Arc<tidemark_core::Redactor>,
) -> bool {
    if let Some(queue_url) = args.cloudtrail_queue_url.clone() {
        tokio::spawn(cloudtrail_source::poll(
            queue_url,
            store.clone(),
            redactor.clone(),
        ));
    }

    let backfill_regions: Vec<String> = args
        .cloudtrail_backfill_regions
        .iter()
        .map(|region| region.trim().to_owned())
        .filter(|region| !region.is_empty())
        .collect();
    let backfill = !backfill_regions.is_empty();
    if backfill {
        tokio::spawn(cloudtrail_backfill::run(
            backfill_regions,
            args.cloudtrail_backfill_days,
            store.clone(),
            redactor.clone(),
        ));
    }
    args.cloudtrail_queue_url.is_some() || backfill
}

impl Args {
    /// A demo given none of your own services or ranking, so all it serves
    /// is its sample incident. It can't take changes: `--demo` refuses every
    /// write token.
    fn holds_only_the_demo(&self) -> bool {
        self.demo && self.services_file.is_none() && self.ranking_file.is_none()
    }
}

/// Without sign-in anyone who can reach the server reads every change, so it
/// must not be reachable from other machines. `open` is true with sign-in,
/// and for a demo that holds only its sample incident.
fn check_listen(addr: SocketAddr, open: bool) -> anyhow::Result<()> {
    anyhow::ensure!(
        open || addr.ip().is_loopback(),
        "refusing to listen on {addr}: reads need no sign-in until OIDC is set up, so \
         Tidemark only listens on a loopback address such as 127.0.0.1"
    );
    Ok(())
}

fn oidc_settings(args: &Args, issuer: &str) -> anyhow::Result<auth::OidcSettings> {
    // clap's requires_all guarantees these are present with --oidc-issuer.
    let required = |value: Option<&str>, flag: &str| {
        value
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
            .with_context(|| format!("{flag} must not be blank"))
    };
    let teams_file = args
        .teams_file
        .as_deref()
        .context("--teams-file is required")?;
    anyhow::ensure!(
        args.oidc_scopes.iter().any(|scope| scope == "openid"),
        "--oidc-scopes must include openid"
    );
    Ok(auth::OidcSettings {
        issuer: required(Some(issuer), "--oidc-issuer")?,
        client_id: required(args.oidc_client_id.as_deref(), "--oidc-client-id")?,
        client_secret: required(args.oidc_client_secret.as_deref(), "--oidc-client-secret")?,
        public_url: args
            .public_url
            .clone()
            .context("--public-url is required")?,
        scopes: args.oidc_scopes.clone(),
        teams: teams::Teams::load(teams_file)?,
    })
}

/// Deletes changes past retention at startup and then every hour, and
/// actors held for a day without their change.
/// The notification channels the flags turn on, if any.
fn notifier(args: &mut Args) -> anyhow::Result<Option<Arc<notify::Notifier>>> {
    let slack = secret(args.slack_webhook_url.take(), "--slack-webhook-url")?;
    let token = secret(args.pagerduty_api_token.take(), "--pagerduty-api-token")?;
    let pagerduty = token.map(|token| notify::PagerdutyNotes {
        api_url: args.pagerduty_api_url.clone(),
        token: token.to_string(),
        from: args.pagerduty_from.clone().unwrap_or_default(),
    });
    if slack.is_none() && pagerduty.is_none() {
        return Ok(None);
    }
    let notifier = notify::Notifier::new(slack.map(|url| url.to_string()), pagerduty)?;
    tracing::info!(?notifier, "posting alerts' likely causes");
    Ok(Some(Arc::new(notifier)))
}

async fn expire_old_changes(
    store: store::Store,
    retention: Arc<retention::Retention>,
    alert_stale_hours: Option<u16>,
) {
    let mut every_hour = tokio::time::interval(std::time::Duration::from_hours(1));
    loop {
        every_hour.tick().await;
        let cutoffs = retention.cutoffs(time::OffsetDateTime::now_utc());
        match store.delete_older_than(&cutoffs).await {
            Ok(0) => {}
            Ok(deleted) => tracing::info!(deleted, "expired old changes"),
            Err(err) => tracing::error!(error = format!("{err:#}"), "could not expire old changes"),
        }
        let day_ago = time::OffsetDateTime::now_utc() - time::Duration::days(1);
        if let Err(err) = store.expire_pending_actors(day_ago).await {
            tracing::error!(error = format!("{err:#}"), "could not expire held actors");
        }
        let now = time::OffsetDateTime::now_utc();
        if let Err(err) = store.expire_sessions(now, now - auth::SESSION_IDLE).await {
            tracing::error!(error = format!("{err:#}"), "could not expire sessions");
        }
        if let Some(hours) = alert_stale_hours {
            let cutoff = now - time::Duration::hours(i64::from(hours));
            match store.end_silent_alerts(cutoff).await {
                Ok(0) => {}
                Ok(ended) => tracing::info!(ended, "ended alerts no longer sent"),
                Err(err) => {
                    tracing::error!(error = format!("{err:#}"), "could not end stale alerts");
                }
            }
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
    #[test]
    fn database_passwords_stay_out_of_logs() {
        use super::without_password;
        for (url, shown) in [
            (
                "postgres://tidemark:s3cr%40t@db.example.com:5432/tidemark?sslmode=require",
                "postgres://***@db.example.com:5432/tidemark",
            ),
            (
                "postgres://tidemark:p@ss@db/tidemark",
                "postgres://***@db/tidemark",
            ),
            (
                "postgres://tidemark:pa/ss?w@rd@db/tidemark",
                "<database URL hidden>",
            ),
            (
                "postgres://tidemark:123/x@db/tidemark",
                "<database URL hidden>",
            ),
            (
                "postgres://db/tidemark?password=s3cr@t",
                "<database URL hidden>",
            ),
            (
                "postgres://db/tidemark?user=tidemark&password=s3cret",
                "postgres://db/tidemark",
            ),
            ("postgres://db/tidemark", "postgres://db/tidemark"),
            ("tidemark:s3cret", "<database URL hidden>"),
            (
                "sqlite://tidemark.db?mode=rwc",
                "sqlite://tidemark.db?mode=rwc",
            ),
        ] {
            assert_eq!(without_password(url), shown, "{url}");
        }
    }

    #[test]
    fn short_chosen_secrets_are_refused_without_showing_them() {
        let long = "x".repeat(super::MIN_SECRET_BYTES);
        let check = |argv: &[&str]| {
            let args = <Args as clap::Parser>::try_parse_from(argv).unwrap();
            super::check_secret_lengths(&args).map_err(|err| err.to_string())
        };
        let err = check(&["tidemark", "--alert-token", "short-alert"]).unwrap_err();
        assert!(
            err.starts_with("--alert-token must be at least 32 bytes"),
            "{err}"
        );
        assert!(!err.contains("short-alert"), "{err}");
        let intake = ["tidemark", "--intake-listen", "0.0.0.0:7801"];
        let err = check(&[&intake[..], &["--github-webhook-secret", "s3"]].concat()).unwrap_err();
        assert!(err.starts_with("--github-webhook-secret"), "{err}");
        assert!(
            check(&[
                "tidemark",
                "--ingest-token",
                &long,
                "--terraform-token",
                &long
            ])
            .is_ok()
        );
        // PagerDuty makes its own signing secret.
        assert!(check(&[&intake[..], &["--pagerduty-webhook-secret", "s3"]].concat()).is_ok());
    }

    #[test]
    fn secrets_given_as_flags_are_named_with_their_variable() {
        let command = <Args as clap::CommandFactory>::command();
        let matches = command
            .clone()
            .try_get_matches_from([
                "tidemark",
                "--intake-listen",
                "0.0.0.0:7801",
                "--alert-token",
                "a",
            ])
            .unwrap();
        assert_eq!(
            super::secrets_on_command_line(&command, &matches),
            [("alert-token".to_owned(), "TIDEMARK_ALERT_TOKEN".to_owned())]
        );
    }

    #[test]
    fn database_urls_stay_out_of_help() {
        use clap::CommandFactory;
        let command = super::Args::command();
        let database = command
            .get_arguments()
            .find(|arg| arg.get_id() == "database_url")
            .unwrap();
        assert!(database.is_hide_env_values_set());
    }

    #[test]
    fn postgres_urls_off_loopback_must_verify_certificates() {
        use super::verifies_tls;
        assert!(verifies_tls(
            "postgres://u:p@db.example.com/t?sslmode=verify-full"
        ));
        assert!(verifies_tls("postgres://u:p@127.0.0.1:5432/t"));
        assert!(verifies_tls("postgres://u:p@localhost/t"));
        assert!(verifies_tls("postgres://u:p@[::1]:5432/t"));
        assert!(!verifies_tls("postgres://u:p@db/t?a=b&sslmode=verify-ca"));
        assert!(!verifies_tls(
            "postgres://u:p@db.example.com/t?sslmode=require"
        ));
        assert!(!verifies_tls("postgres://u:p@db.example.com/t"));
        assert!(!verifies_tls("postgres://u:p@localhost.evil.com/t"));
        assert!(!verifies_tls(
            "postgres://u:p@localhost/t?hostaddr=10.0.0.9"
        ));
    }

    use clap::Parser;

    use super::{Args, check_listen};

    #[test]
    fn args_debug_hides_ingest_token() {
        let args = Args::parse_from(["tidemark", "--ingest-token", "abc"]);
        assert!(!format!("{args:?}").contains("abc"), "{args:?}");
    }

    #[test]
    fn gitlab_secret_needs_the_intake_listener_and_is_hidden() {
        assert!(Args::try_parse_from(["tidemark", "--intake-listen", "0.0.0.0:7801"]).is_ok());
        assert!(Args::try_parse_from(["tidemark", "--gitlab-webhook-secret", "s3"]).is_err());
        let args = Args::parse_from([
            "tidemark",
            "--intake-listen",
            "0.0.0.0:7801",
            "--gitlab-webhook-secret",
            "s3cret-value",
        ]);
        assert!(!format!("{args:?}").contains("s3cret-value"), "{args:?}");
    }

    #[test]
    fn github_secret_needs_the_intake_listener_and_is_hidden() {
        assert!(Args::try_parse_from(["tidemark", "--github-webhook-secret", "s3"]).is_err());
        let args = Args::parse_from([
            "tidemark",
            "--intake-listen",
            "0.0.0.0:7801",
            "--github-webhook-secret",
            "gh-s3cret-value",
        ]);
        assert!(!format!("{args:?}").contains("gh-s3cret-value"), "{args:?}");
    }

    #[test]
    fn pagerduty_secret_needs_the_intake_listener_and_is_hidden() {
        assert!(Args::try_parse_from(["tidemark", "--pagerduty-webhook-secret", "s3"]).is_err());
        let args = Args::parse_from([
            "tidemark",
            "--intake-listen",
            "0.0.0.0:7801",
            "--pagerduty-webhook-secret",
            "pd-s3cret-value",
        ]);
        assert!(!format!("{args:?}").contains("pd-s3cret-value"), "{args:?}");
    }

    #[test]
    fn backfill_takes_a_region_list_and_at_most_90_days() {
        let args = Args::parse_from([
            "tidemark",
            "--cloudtrail-backfill-regions",
            "eu-west-1,us-east-1",
        ]);
        assert_eq!(args.cloudtrail_backfill_regions, ["eu-west-1", "us-east-1"]);
        assert_eq!(args.cloudtrail_backfill_days, 90);
        assert!(Args::try_parse_from(["tidemark", "--cloudtrail-backfill-days", "91"]).is_err());
        assert!(Args::try_parse_from(["tidemark", "--cloudtrail-backfill-days", "0"]).is_err());
    }

    #[test]
    fn source_retention_overrides_parse() {
        let args = Args::parse_from(["tidemark", "--source-retention", "kubernetes=30,gitlab=7"]);
        let retention =
            super::retention::Retention::new(args.retention_days, &args.source_retention).unwrap();
        assert_eq!(retention.days(tidemark_core::Source::Kubernetes), 30);
        assert_eq!(retention.days(tidemark_core::Source::Gitlab), 7);
        assert_eq!(retention.days(tidemark_core::Source::Cloudtrail), 90);
        assert!(Args::try_parse_from(["tidemark", "--source-retention", "kubernetes"]).is_err());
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
        // The demo may listen beyond loopback because nothing can write to it.
        let secret = "x".repeat(32);
        for flag in [
            "--intake-listen",
            "--ingest-token",
            "--senders-file",
            "--terraform-token",
            "--alert-token",
        ] {
            let value = if flag == "--intake-listen" {
                "0.0.0.0:7801"
            } else {
                secret.as_str()
            };
            assert!(
                Args::try_parse_from(["tidemark", "--demo", flag, value]).is_err(),
                "{flag}"
            );
        }
        // Nor may it serve your own services or ranking beyond loopback.
        assert!(Args::parse_from(["tidemark", "--demo"]).holds_only_the_demo());
        for flag in ["--services-file", "--ranking-file"] {
            assert!(
                !Args::parse_from(["tidemark", "--demo", flag, "f.yaml"]).holds_only_the_demo()
            );
        }
    }

    #[test]
    fn refuses_non_loopback_listen_without_sign_in() {
        for ok in ["127.0.0.1:7800", "[::1]:7800"] {
            assert!(check_listen(ok.parse().unwrap(), false).is_ok(), "{ok}");
        }
        let err = check_listen("0.0.0.0:7800".parse().unwrap(), false).unwrap_err();
        assert_eq!(
            err.to_string(),
            "refusing to listen on 0.0.0.0:7800: reads need no sign-in until OIDC is set up, so \
             Tidemark only listens on a loopback address such as 127.0.0.1"
        );
        assert!(check_listen("0.0.0.0:7800".parse().unwrap(), true).is_ok());
    }

    #[test]
    fn oidc_needs_its_other_settings() {
        let err = Args::try_parse_from(["tidemark", "--oidc-issuer", "https://idp.test"])
            .err()
            .unwrap();
        assert!(err.to_string().contains("--oidc-client-id"), "{err}");
        let err = Args::try_parse_from([
            "tidemark",
            "--demo",
            "--oidc-issuer",
            "https://idp.test",
            "--oidc-client-id",
            "a",
            "--oidc-client-secret",
            "b",
            "--public-url",
            "https://tm.test/",
            "--teams-file",
            "teams.yaml",
        ])
        .err()
        .unwrap();
        assert!(err.to_string().contains("cannot be used with"), "{err}");
    }

    #[test]
    fn args_debug_hides_oidc_client_secret() {
        let args = Args::parse_from([
            "tidemark",
            "--oidc-issuer",
            "https://idp.test",
            "--oidc-client-id",
            "a",
            "--oidc-client-secret",
            "hunter2",
            "--public-url",
            "https://tm.test/",
            "--teams-file",
            "teams.yaml",
        ]);
        let debug = format!("{args:?}");
        assert!(!debug.contains("hunter2"), "{debug}");
    }
}
