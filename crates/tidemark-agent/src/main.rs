mod argocd;
mod audit;
mod audit_source;
mod configmap;
mod diff;
mod flux;
mod health;
mod helm;
mod object;
mod permissions;
mod push;
mod watch;

use std::{fmt, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;
use axum_server::tls_rustls::RustlsConfig;
use clap::{CommandFactory, FromArgMatches, Parser, parser::ValueSource};
use k8s_openapi::api::{
    apps::v1::{DaemonSet, Deployment, StatefulSet},
    autoscaling::v2::HorizontalPodAutoscaler,
    core::v1::{ConfigMap, Node, Service},
};
use time::OffsetDateTime;
use tokio::task::JoinSet;
use tracing_subscriber::EnvFilter;

use crate::{
    audit::Attribution,
    configmap::Hasher,
    health::{Health, HealthReport},
    object::Watched,
    push::{Beat, Buffer, SendError},
};

/// How often the agent tells the server it is running. The server counts
/// two minutes without one as a gap.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);

/// Tidemark agent: watches one Kubernetes cluster and pushes its changes to
/// the Tidemark server. It only reads, and it reads no Secrets except Helm's
/// release Secrets in the namespaces --helm-namespaces names. With an audit
/// log it also names who made each change.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Base URL of the Tidemark server's intake. Must be https://, or http:// to
    /// this pod or a Service in this cluster (<service>.<namespace>.svc, or .svc.cluster.local).
    #[arg(long, env = "TIDEMARK_SERVER_URL")]
    server_url: String,

    /// Bearer token the server expects on POST /v1/events.
    #[arg(long, env = "TIDEMARK_INGEST_TOKEN", hide_env_values = true)]
    ingest_token: String,

    /// Name this cluster is shown under.
    #[arg(long, env = "TIDEMARK_CLUSTER")]
    cluster: String,

    /// Key for the keyed hashes of `ConfigMap` values, at least 32 bytes. The
    /// hashes stay in memory, so a new key takes effect at the next restart
    /// without marking anything changed.
    #[arg(long, env = "TIDEMARK_HMAC_KEY", hide_env_values = true)]
    hmac_key: String,

    /// Address to receive Kubernetes audit events on over HTTPS, as the API
    /// server's audit webhook, such as 0.0.0.0:7900. Needs --audit-token and
    /// a certificate, because the API server sends the token only over TLS.
    #[arg(
        long,
        env = "TIDEMARK_AUDIT_LISTEN",
        requires_all = ["audit_token", "audit_tls_cert", "audit_tls_key"]
    )]
    audit_listen: Option<SocketAddr>,

    /// Bearer token the audit webhook must send.
    #[arg(
        long,
        env = "TIDEMARK_AUDIT_TOKEN",
        hide_env_values = true,
        requires = "audit_listen"
    )]
    audit_token: Option<String>,

    /// PEM certificate chain the audit intake serves. The webhook config's
    /// certificate-authority must trust it.
    #[arg(long, env = "TIDEMARK_AUDIT_TLS_CERT", requires = "audit_listen")]
    audit_tls_cert: Option<PathBuf>,

    /// PEM private key for --audit-tls-cert.
    #[arg(long, env = "TIDEMARK_AUDIT_TLS_KEY", requires = "audit_listen")]
    audit_tls_key: Option<PathBuf>,

    /// CloudWatch Logs group of an EKS cluster's audit log, such as
    /// /aws/eks/prod/cluster. Needs logs:FilterLogEvents on the group.
    #[arg(long, env = "TIDEMARK_AUDIT_LOG_GROUP")]
    audit_log_group: Option<String>,

    /// Namespaces whose Helm release Secrets to read for values diffs, comma
    /// separated. Off when empty. Needs get, list and watch on Secrets there,
    /// which lets the agent read every Secret in them; it decodes only
    /// Helm's, and sends values only as the paths that changed.
    #[arg(long, env = "TIDEMARK_HELM_NAMESPACES", value_delimiter = ',')]
    helm_namespaces: Vec<String>,

    /// File to write once the server has accepted the first heartbeat, for
    /// a readiness probe. Removed at startup, so a restart starts unready.
    #[arg(long, env = "TIDEMARK_READY_FILE")]
    ready_file: Option<PathBuf>,

    /// Exits 0 if this file exists and 1 if not, then stops: the readiness
    /// probe for --ready-file, since the image has no shell. Give it alone.
    #[arg(long, value_name = "READY_FILE")]
    check_ready: Option<PathBuf>,
}

// Written by hand so the token and the key never reach a log line.
impl fmt::Debug for Args {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Args")
            .field("server_url", &self.server_url)
            .field("ingest_token", &"***")
            .field("cluster", &self.cluster)
            .field("hmac_key", &"***")
            .field("audit_listen", &self.audit_listen)
            .field("audit_token", &self.audit_token.as_ref().map(|_| "***"))
            .field("audit_tls_cert", &self.audit_tls_cert)
            .field("audit_tls_key", &self.audit_tls_key)
            .field("audit_log_group", &self.audit_log_group)
            .field("helm_namespaces", &self.helm_namespaces)
            .field("ready_file", &self.ready_file)
            .field("check_ready", &self.check_ready)
            .finish()
    }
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

/// Parses the command line, warning about each secret given on it, and
/// checks what it can before connecting to anything.
fn parse_args() -> anyhow::Result<Args> {
    if let Some(file) = ready_check(std::env::args_os().skip(1)) {
        std::process::exit(i32::from(!file.exists()));
    }
    let command = Args::command();
    let matches = command.clone().get_matches();
    let args = Args::from_arg_matches(&matches).unwrap_or_else(|err| err.exit());
    for (flag, env) in secrets_on_command_line(&command, &matches) {
        tracing::warn!(
            "--{flag} was given on the command line, where ps shows it to everyone on this \
             machine; set {env} instead"
        );
    }
    anyhow::ensure!(
        !args.cluster.trim().is_empty(),
        "--cluster must not be blank"
    );
    check_token_lengths(&args)?;
    Ok(args)
}

/// The file `--check-ready` names, when it is the only flag. Read before
/// clap, which would count the pod's environment as other flags given.
fn ready_check(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<PathBuf> {
    let first = args.next()?;
    let file = match first.to_str()? {
        "--check-ready" => PathBuf::from(args.next()?),
        flag => PathBuf::from(flag.strip_prefix("--check-ready=")?),
    };
    args.next().is_none().then_some(file)
}

/// Refuses an ingest or audit token shorter than the HMAC key's minimum,
/// naming the flag but not the value. The server's senders file holds the
/// ingest token's unsalted SHA-256, so a short one could be guessed from it.
fn check_token_lengths(args: &Args) -> anyhow::Result<()> {
    let tokens = [
        ("--ingest-token", Some(&args.ingest_token)),
        ("--audit-token", args.audit_token.as_ref()),
    ];
    for (flag, token) in tokens {
        anyhow::ensure!(
            token.is_none_or(|t| t.len() >= configmap::MIN_KEY_BYTES),
            "{flag} must be at least {} bytes; generate one with `openssl rand -hex 32`",
            configmap::MIN_KEY_BYTES
        );
    }
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .json()
        .init();

    let args = parse_args()?;
    let hasher = Hasher::new(args.hmac_key.as_bytes())?;
    let audit_token: Option<Arc<str>> = args.audit_token.as_deref().map(Into::into);
    anyhow::ensure!(
        audit_token.as_deref().is_none_or(|t| !t.trim().is_empty()),
        "--audit-token must not be blank"
    );
    if let Some(file) = &args.ready_file {
        match std::fs::remove_file(file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error).context(format!("could not remove {}", file.display()));
            }
            _ => {}
        }
    }
    let intake = bind_intake(&args).await?;
    let server = push::Server::new(&args.server_url, &args.ingest_token)?;
    let client = kube::Client::try_default().await.context(
        "could not reach the Kubernetes API; run in a cluster with a service account, or set KUBECONFIG",
    )?;
    tracing::info!(
        cluster = args.cluster,
        server = args.server_url,
        version = env!("CARGO_PKG_VERSION"),
        "watching"
    );

    let cluster: Arc<str> = args.cluster.as_str().into();
    let beat = Beat {
        cluster: args.cluster.clone(),
        audit: audit_readers(&args, intake.is_some()),
        extra_permissions: permissions::check(&client, &args.helm_namespaces).await,
    };
    // Wait for the server before watching: its answer says which changes
    // this agent may have missed.
    let offline_since = tokio::select! {
        previous = first_heartbeat(&server, &beat) => previous?,
        _ = tokio::signal::ctrl_c() => return Ok(()),
    };
    tracing::info!(
        offline_since = offline_since.map(|t| t.to_string()),
        "reached the server"
    );
    if let Some(file) = &args.ready_file {
        std::fs::write(file, b"").with_context(|| format!("could not write {}", file.display()))?;
    }

    let buffer = Buffer::default();
    let mut tasks = JoinSet::new();
    let health = spawn_health(&mut tasks, &client, &server, &cluster);
    let syncs = spawn_argocd(&mut tasks, &client, &cluster, offline_since, &buffer).await;
    let base = Watch {
        client: client.clone(),
        cluster: cluster.clone(),
        hasher,
        offline_since,
        syncs,
        buffer: buffer.clone(),
        health,
    };
    spawn_watchers(&mut tasks, &base, &args.helm_namespaces);
    let actors = Buffer::<Attribution>::default();
    if let (Some((listener, tls)), Some(token)) = (intake, audit_token) {
        tasks.spawn(audit_source::serve_intake(
            listener,
            tls,
            token,
            cluster.clone(),
            buffer.clone(),
            actors.clone(),
        ));
    }
    if let Some(group) = args.audit_log_group {
        tasks.spawn(audit_source::poll_cloudwatch(
            group,
            offline_since.unwrap_or_else(OffsetDateTime::now_utc),
            cluster.clone(),
            buffer.clone(),
            actors.clone(),
        ));
    }
    tasks.spawn(heartbeats(server.clone(), beat));
    let attributing = server.clone();
    tasks.spawn(push::run(actors, move |batch| {
        let server = attributing.clone();
        async move { server.attribute(batch).await }
    }));
    tasks.spawn(push::run(buffer, move |batch| {
        let server = server.clone();
        async move { server.send(batch).await }
    }));

    tokio::select! {
        _ = tokio::signal::ctrl_c() => tracing::info!("shutting down"),
        Some(result) = tasks.join_next() => {
            result.context("a watcher stopped unexpectedly")?;
            anyhow::bail!("a watcher stopped unexpectedly");
        }
    }
    Ok(())
}

/// Watches Warning Events for health and sends health reports. Returns the
/// health board the workload watchers report their counts to.
fn spawn_health(
    tasks: &mut JoinSet<()>,
    client: &kube::Client,
    server: &push::Server,
    cluster: &Arc<str>,
) -> Health {
    let reports = Buffer::<HealthReport>::default();
    let health = Health::new(cluster.clone(), reports.clone());
    tasks.spawn(health::watch_warnings(client.clone(), health.clone()));
    let server = server.clone();
    tasks.spawn(push::run(reports, move |batch| {
        let server = server.clone();
        async move { server.report_health(batch).await }
    }));
    health
}

/// Watches Argo CD's Applications and Flux's Kustomizations, when the cluster
/// serves them. Returns the syncs and reconciles the workload watchers join
/// their changes to.
async fn spawn_argocd(
    tasks: &mut JoinSet<()>,
    client: &kube::Client,
    cluster: &Arc<str>,
    offline_since: Option<OffsetDateTime>,
    buffer: &Buffer,
) -> argocd::Syncs {
    let syncs = argocd::Syncs::default();
    if argocd::installed(client).await {
        tasks.spawn(argocd::run(
            client.clone(),
            cluster.clone(),
            offline_since,
            syncs.clone(),
            buffer.clone(),
        ));
    } else {
        tracing::info!("Argo CD's Applications aren't served here; not watching syncs");
    }
    if flux::installed(client).await {
        tasks.spawn(flux::run(
            client.clone(),
            cluster.clone(),
            offline_since,
            syncs.clone(),
            buffer.clone(),
        ));
    } else {
        tracing::info!("Flux's Kustomizations aren't served here; not watching reconciles");
    }
    syncs
}

/// Watches the seven workload and config types, and Helm's release Secrets
/// in each namespace named.
fn spawn_watchers(tasks: &mut JoinSet<()>, base: &Watch, helm_namespaces: &[String]) {
    let mut watch = |task: fn(Watch) -> _| {
        tasks.spawn(task(base.clone()));
    };
    watch(watch_type::<Deployment>);
    watch(watch_type::<StatefulSet>);
    watch(watch_type::<DaemonSet>);
    watch(watch_type::<Service>);
    watch(watch_type::<ConfigMap>);
    watch(watch_type::<HorizontalPodAutoscaler>);
    watch(watch_type::<Node>);
    for namespace in helm_namespaces.iter().map(|ns| ns.trim()) {
        if !namespace.is_empty() {
            tracing::info!(namespace, "reading Helm release Secrets for values diffs");
            tasks.spawn(helm::run(namespace.to_owned(), base.clone()));
        }
    }
}

/// The audit log readers that are on, by the names heartbeats use.
fn audit_readers(args: &Args, intake: bool) -> Vec<&'static str> {
    [
        args.audit_log_group.as_ref().map(|_| "cloudwatch"),
        intake.then_some("webhook"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Loads the audit intake's certificate and binds its address, before
/// watching, so a bad certificate or a taken port stops the agent at once.
async fn bind_intake(
    args: &Args,
) -> anyhow::Result<Option<(tokio::net::TcpListener, RustlsConfig)>> {
    Ok(
        match (args.audit_listen, &args.audit_tls_cert, &args.audit_tls_key) {
            (Some(addr), Some(cert), Some(key)) => {
                let tls = RustlsConfig::from_pem_file(cert, key)
                    .await
                    .with_context(|| {
                        format!(
                            "could not load the audit intake's certificate {} and key {}",
                            cert.display(),
                            key.display()
                        )
                    })?;
                let listener = tokio::net::TcpListener::bind(addr)
                    .await
                    .with_context(|| format!("could not listen for audit events on {addr}"))?;
                Some((listener, tls))
            }
            _ => None,
        },
    )
}

/// Sends the first heartbeat, retrying with backoff until the server
/// answers, and returns when the server last heard from this cluster's agent.
async fn first_heartbeat(
    server: &push::Server,
    beat: &Beat,
) -> anyhow::Result<Option<OffsetDateTime>> {
    let mut delay = Duration::from_secs(1);
    loop {
        match server.heartbeat(beat).await {
            Ok(previous) => return Ok(previous),
            Err(SendError::Rejected(reason)) => {
                anyhow::bail!("the server refused this agent's heartbeat: {reason}")
            }
            Err(SendError::Retry(reason)) => {
                tracing::warn!(retry_in = ?delay, reason, "could not reach the server");
                tokio::time::sleep(delay).await;
                delay = push::next_retry(delay);
            }
        }
    }
}

/// Sends a heartbeat every 30 seconds after the first, so the server can
/// tell when this agent stops.
async fn heartbeats(server: push::Server, beat: Beat) {
    let mut every = tokio::time::interval(HEARTBEAT_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    every.tick().await;
    loop {
        every.tick().await;
        if let Err(SendError::Retry(reason) | SendError::Rejected(reason)) =
            server.heartbeat(&beat).await
        {
            tracing::warn!(reason, "could not send a heartbeat");
        }
    }
}

/// What each type's watcher shares.
#[derive(Clone)]
struct Watch {
    client: kube::Client,
    cluster: Arc<str>,
    hasher: Hasher,
    offline_since: Option<OffsetDateTime>,
    syncs: argocd::Syncs,
    buffer: Buffer,
    health: Health,
}

fn watch_type<K: Watched>(w: Watch) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(watch::run::<K>(
        w.client,
        w.cluster,
        w.hasher,
        w.offline_since,
        w.syncs,
        w.buffer,
        w.health,
    ))
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    #[test]
    fn the_readiness_check_is_taken_only_alone() {
        let check = |args: &[&str]| super::ready_check(args.iter().map(Into::into));
        assert_eq!(check(&["--check-ready", "/run/r"]), Some("/run/r".into()));
        assert_eq!(check(&["--check-ready=/run/r"]), Some("/run/r".into()));
        assert_eq!(check(&["--check-ready"]), None);
        assert_eq!(check(&["--check-ready", "/run/r", "--cluster=c"]), None);
        assert_eq!(check(&["--cluster=c", "--check-ready=/run/r"]), None);
        assert_eq!(check(&[]), None);
    }

    #[test]
    fn short_tokens_are_refused_without_showing_them() {
        let long = "x".repeat(crate::configmap::MIN_KEY_BYTES);
        let check = |extra: &[&str]| {
            let base = [
                "tidemark-agent",
                "--server-url",
                "https://tm.test",
                "--cluster",
                "prod",
                "--hmac-key",
                &long,
            ];
            let args = <Args as clap::Parser>::try_parse_from([&base[..], extra].concat()).unwrap();
            super::check_token_lengths(&args).map_err(|err| err.to_string())
        };
        let err = check(&["--ingest-token", "short-ingest"]).unwrap_err();
        assert!(
            err.starts_with("--ingest-token must be at least 32 bytes"),
            "{err}"
        );
        assert!(!err.contains("short-ingest"), "{err}");
        let audit = [
            "--ingest-token",
            &long,
            "--audit-listen",
            "0.0.0.0:7900",
            "--audit-tls-cert",
            "cert.pem",
            "--audit-tls-key",
            "key.pem",
        ];
        let err = check(&[&audit[..], &["--audit-token", "a"]].concat()).unwrap_err();
        assert!(err.starts_with("--audit-token"), "{err}");
        assert!(check(&[&audit[..], &["--audit-token", &long]].concat()).is_ok());
    }

    #[test]
    fn secrets_given_as_flags_are_named_with_their_variable() {
        let command = <Args as clap::CommandFactory>::command();
        let matches = command
            .clone()
            .try_get_matches_from([
                "tidemark-agent",
                "--server-url",
                "https://tm.test",
                "--cluster",
                "prod",
                "--ingest-token",
                "t",
                "--hmac-key",
                "k",
            ])
            .unwrap();
        let named: Vec<_> = super::secrets_on_command_line(&command, &matches)
            .into_iter()
            .map(|(flag, env)| format!("--{flag} {env}"))
            .collect();
        assert_eq!(
            named,
            [
                "--ingest-token TIDEMARK_INGEST_TOKEN",
                "--hmac-key TIDEMARK_HMAC_KEY"
            ]
        );
    }

    use super::Args;

    #[test]
    fn args_debug_hides_token_and_key() {
        let args = Args::parse_from([
            "tidemark-agent",
            "--server-url",
            "http://127.0.0.1:7800",
            "--ingest-token",
            "s3cr3t-token",
            "--cluster",
            "kind",
            "--hmac-key",
            "k3y-k3y-k3y-k3y-k3y-k3y-k3y-k3y-k3y",
            "--audit-listen",
            "127.0.0.1:7900",
            "--audit-token",
            "aud1t-token",
            "--audit-tls-cert",
            "/etc/tidemark/tls.crt",
            "--audit-tls-key",
            "/etc/tidemark/tls.key",
        ]);
        let debug = format!("{args:?}");
        assert!(
            !debug.contains("s3cr3t") && !debug.contains("k3y") && !debug.contains("aud1t"),
            "{debug}"
        );
    }

    #[test]
    fn audit_intake_needs_a_token_and_a_certificate() {
        let base = [
            "tidemark-agent",
            "--server-url",
            "http://127.0.0.1:7800",
            "--ingest-token",
            "t",
            "--cluster",
            "kind",
            "--hmac-key",
            "k",
        ];
        let with = |extra: &[&'static str]| {
            Args::try_parse_from(base.iter().chain(extra).copied().collect::<Vec<_>>())
        };
        assert!(with(&["--audit-listen", "0.0.0.0:7900", "--audit-token", "a"]).is_err());
        assert!(with(&["--audit-tls-cert", "c", "--audit-tls-key", "k"]).is_err());
        assert!(
            with(&[
                "--audit-listen",
                "0.0.0.0:7900",
                "--audit-token",
                "a",
                "--audit-tls-cert",
                "c",
                "--audit-tls-key",
                "k"
            ])
            .is_ok()
        );
    }
}
