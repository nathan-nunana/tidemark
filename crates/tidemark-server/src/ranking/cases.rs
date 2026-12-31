//! The ranking test suite: past incidents in `ranking-cases/`, each with the
//! change that really caused it, ranked as the server ranks them.
//!
//! The v0.2 gate is that the cause ranks in the top 3 in at least 4 of 5
//! real incidents. Sample cases don't count towards it; each must put its
//! cause in the top 3 on its own. In CI the scores go to the job summary.

use std::{collections::BTreeMap, fmt::Write as _, path::Path};

use serde::Deserialize;
use tidemark_core::{IncomingChange, Kind, Redactor, Source, Target};
use time::{Duration, OffsetDateTime};

use super::Rules;
use crate::{
    services::Services,
    store::{Alert, HealthReport, tests::memory_store},
    teams::Scope,
};

const CASES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ranking-cases");
/// How far down the cause may rank and still count.
const TOP: usize = 3;
/// How long after a change a case's change arrives, unless it says.
const DEFAULT_DELAY: Duration = Duration::seconds(5);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    origin: Origin,
    alert: CaseAlert,
    /// The services file as it was, without its `services:` key.
    #[serde(default)]
    services: serde_norway::Value,
    /// The id of the change that caused the incident.
    cause: String,
    changes: Vec<CaseChange>,
    /// What the agents reported of workloads' health, if the case kept it.
    #[serde(default)]
    health: Vec<CaseHealth>,
}

/// A health report as an agent sends it, in the alert's cluster and
/// namespace unless it says.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseHealth {
    workload: String,
    status: String,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    cluster: Option<String>,
    namespace: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Origin {
    /// A real past incident. Only these count towards the gate.
    Incident,
    /// Made up to show or guard a rule.
    Sample,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseAlert {
    name: String,
    service: Option<String>,
    cluster: Option<String>,
    namespace: Option<String>,
    aws_account: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
}

/// A change as written in a case: what a collector would send, with
/// defaults for what ranking doesn't read.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseChange {
    id: String,
    #[serde(with = "time::serde::rfc3339")]
    occurred_at: OffsetDateTime,
    /// When Tidemark heard of it. A CloudTrail event often comes minutes
    /// later.
    #[serde(default, with = "time::serde::rfc3339::option")]
    received_at: Option<OffsetDateTime>,
    source: Source,
    kind: Kind,
    #[serde(default = "update")]
    action: String,
    #[serde(default = "unknown")]
    actor: String,
    #[serde(default)]
    target: Target,
    service: Option<String>,
    summary: String,
    #[serde(default)]
    revisions: Vec<String>,
}

fn update() -> String {
    "update".to_owned()
}

fn unknown() -> String {
    "unknown".to_owned()
}

/// Where a case's cause ranked, from 1, if it ranked at all.
struct Scored {
    file: String,
    name: String,
    origin: Origin,
    rank: Option<usize>,
}

impl Scored {
    fn hit(&self) -> bool {
        self.rank.is_some_and(|rank| rank <= TOP)
    }
}

fn load(path: &Path) -> Case {
    let text = std::fs::read_to_string(path).unwrap();
    let case: Case = serde_norway::from_str(&text)
        .unwrap_or_else(|err| panic!("{} is not a valid case: {err}", path.display()));
    assert!(
        case.changes.iter().any(|change| change.id == case.cause),
        "{}: no change has the cause's id {}",
        path.display(),
        case.cause
    );
    case
}

/// Ranks one case the way the server ranks an alert, and finds its cause.
async fn score(file: String, case: Case, rules: &Rules) -> Scored {
    let services = if case.services.is_null() {
        Services::default()
    } else {
        let mut file = serde_norway::Mapping::new();
        file.insert("services".into(), case.services.clone());
        Services::parse(&serde_norway::to_string(&file).unwrap())
            .unwrap_or_else(|err| panic!("{}: its services are not valid: {err:#}", case.name))
    };
    let store = memory_store().await;
    let redactor = Redactor::builtin();
    // Stored one at a time, each when it arrived, so change sets form as
    // they did.
    let mut changes = case.changes;
    changes.sort_by_key(|change| change.received_at.unwrap_or(change.occurred_at));
    for change in changes {
        let received = change
            .received_at
            .unwrap_or(change.occurred_at + DEFAULT_DELAY);
        let mut incoming = IncomingChange {
            occurred_at: change.occurred_at,
            source: change.source,
            kind: change.kind,
            action: change.action,
            actor: change.actor,
            target: change.target,
            service: change.service,
            summary: change.summary,
            diff: None,
            risk: change.kind.risk(),
            links: vec![],
            raw_ref: change.id,
            revisions: change.revisions,
            found_late: false,
        };
        redactor.redact(&mut incoming).unwrap();
        store.ingest(vec![incoming], received).await.unwrap();
    }
    let reports: Vec<HealthReport> = case
        .health
        .into_iter()
        .map(|h| HealthReport {
            cluster: h
                .cluster
                .or_else(|| case.alert.cluster.clone())
                .unwrap_or_default(),
            namespace: h
                .namespace
                .or_else(|| case.alert.namespace.clone())
                .unwrap_or_default(),
            workload_kind: "Deployment".to_owned(),
            service: h.workload.clone(),
            workload: h.workload,
            project: None,
            status: h.status,
            text: String::new(),
            at: h.at,
        })
        .collect();
    store.record_health(&reports).await.unwrap();
    let alert = Alert {
        source: "case".to_owned(),
        fingerprint: file.clone(),
        name: case.alert.name,
        summary: String::new(),
        severity: None,
        cluster: case.alert.cluster,
        namespace: case.alert.namespace,
        service: case.alert.service,
        aws_account: case.alert.aws_account,
        url: None,
        started_at: case.alert.started_at,
        ended_at: None,
    };
    let causes = rules
        .rank_stored(&store, &alert, &Scope::All, &services)
        .await
        .unwrap();
    let rank = causes
        .iter()
        .position(|cause| {
            cause
                .changes
                .iter()
                .any(|change| change.raw_ref == case.cause)
        })
        .map(|at| at + 1);
    Scored {
        file,
        name: case.name,
        origin: case.origin,
        rank,
    }
}

fn ordinal(rank: Option<usize>) -> String {
    match rank {
        None => "not ranked".to_owned(),
        Some(rank) => {
            let suffix = match (rank % 10, rank % 100) {
                (1, n) if n != 11 => "st",
                (2, n) if n != 12 => "nd",
                (3, n) if n != 13 => "rd",
                _ => "th",
            };
            format!("{rank}{suffix}")
        }
    }
}

/// The scores as a Markdown table, with the gate's result.
fn report(scored: &[Scored], gate: &str) -> String {
    let mut text = String::from("## Ranking test suite\n\n");
    let _ = writeln!(text, "{gate}\n");
    text.push_str("| Case | Origin | Cause ranked |\n| --- | --- | --- |\n");
    for case in scored {
        let origin = match case.origin {
            Origin::Incident => "incident",
            Origin::Sample => "sample",
        };
        let mark = if case.hit() { "" } else { " (missed)" };
        let _ = writeln!(
            text,
            "| {} (`{}`) | {origin} | {}{mark} |",
            case.name,
            case.file,
            ordinal(case.rank)
        );
    }
    text
}

/// Whether the incidents meet the gate, and the line that says so.
fn gate(scored: &[Scored]) -> (bool, String) {
    let incidents: Vec<&Scored> = scored
        .iter()
        .filter(|case| case.origin == Origin::Incident)
        .collect();
    let hits = incidents.iter().filter(|case| case.hit()).count();
    let total = incidents.len();
    if total == 0 {
        return (
            true,
            "No real incidents yet, so the gate isn't measured. Add them as described in \
             docs/ranking-cases.md."
                .to_owned(),
        );
    }
    // At least 4 of 5: hits / total >= 0.8.
    let met = hits * 5 >= total * 4;
    let verdict = if met { "meets" } else { "misses" };
    let more = if total < 5 {
        format!(" Only {total} of the 5 incidents the gate asks for are in.")
    } else {
        String::new()
    };
    (
        met,
        format!(
            "The cause ranked in the top {TOP} in {hits} of {total} real incidents, which \
             {verdict} the gate of 4 in 5.{more}"
        ),
    )
}

#[tokio::test]
async fn past_incidents_rank_their_cause_in_the_top_3() {
    let rules = Rules::default();
    let mut paths: Vec<_> = std::fs::read_dir(CASES)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "yaml"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no cases in {CASES}");
    let mut scored = Vec::new();
    let mut names = BTreeMap::new();
    for path in paths {
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        let case = load(&path);
        if let Some(other) = names.insert(case.name.clone(), file.clone()) {
            panic!("{file} and {other} have the same name");
        }
        scored.push(score(file, case, &rules).await);
    }
    let (met, line) = gate(&scored);
    let report = report(&scored, &line);
    println!("{report}");
    if let Ok(summary) = std::env::var("GITHUB_STEP_SUMMARY") {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(summary)
            .unwrap();
        writeln!(file, "{report}").unwrap();
    }
    let missed: Vec<&str> = scored
        .iter()
        .filter(|case| case.origin == Origin::Sample && !case.hit())
        .map(|case| case.file.as_str())
        .collect();
    assert!(
        missed.is_empty(),
        "sample cases missed the top {TOP}: {missed:?}\n{report}"
    );
    assert!(met, "{report}");
}

#[test]
fn the_gate_is_four_in_five_real_incidents() {
    let case = |origin, rank| Scored {
        file: String::new(),
        name: String::new(),
        origin,
        rank,
    };
    let incidents = |ranks: &[Option<usize>]| -> Vec<Scored> {
        ranks
            .iter()
            .map(|&rank| case(Origin::Incident, rank))
            .collect()
    };
    assert!(gate(&[case(Origin::Sample, None)]).0, "samples don't count");
    assert!(gate(&incidents(&[Some(1), Some(3), Some(2), Some(1), Some(9)])).0);
    assert!(!gate(&incidents(&[Some(1), Some(4), Some(2), Some(1), None])).0);
    let (met, line) = gate(&incidents(&[Some(1), Some(2)]));
    assert!(met);
    assert!(line.contains("Only 2 of the 5"), "{line}");
    assert_eq!(ordinal(Some(1)), "1st");
    assert_eq!(ordinal(Some(12)), "12th");
    assert_eq!(ordinal(Some(23)), "23rd");
}
