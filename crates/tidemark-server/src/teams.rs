//! The teams file: which OIDC groups see which clusters, namespaces, AWS
//! accounts and GitLab paths, and which agent tokens read as which teams.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::{Context, bail, ensure};
use serde::Deserialize;
use tidemark_core::{ChangeEvent, Source};

/// Stands for every namespace of a cluster, and its cluster-wide objects.
const ALL_NAMESPACES: &str = "*";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Teams {
    /// Groups whose members see everything, including the read audit log.
    #[serde(default)]
    admins: Vec<String>,
    #[serde(default, rename = "teams")]
    list: Vec<Team>,
    /// AI agents that read through the API with a token, such as `tm mcp`.
    #[serde(default)]
    agents: Vec<Agent>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Agent {
    name: String,
    /// The SHA-256 of the agent's token, in hex. The token itself is never
    /// written down.
    token_sha256: String,
    /// The teams whose clusters, namespaces and accounts it reads. An agent
    /// is never an admin.
    teams: Vec<String>,
    /// Whether it may record what caused an alert it can see and how it was
    /// resolved. Off unless the teams file says so.
    #[serde(default)]
    record: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Team {
    name: String,
    groups: Vec<String>,
    /// Cluster name to namespaces, or `["*"]` for the whole cluster.
    #[serde(default)]
    clusters: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    aws_accounts: Vec<String>,
    /// GitLab group or project paths. A group covers the projects under it.
    #[serde(default)]
    gitlab: Vec<String>,
    /// GitHub owners or repositories, such as `acme` or `acme/payments`. An
    /// owner covers its repositories.
    #[serde(default)]
    github: Vec<String>,
}

/// What one user may read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub admin: bool,
    /// Names of the teams the user's groups matched.
    pub teams: Vec<String>,
    pub scope: Scope,
    /// Whether they may record what caused an alert and how it was resolved:
    /// every signed-in person, and agents the teams file allows.
    pub record: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    All,
    Limited(Grants),
}

/// The union of a user's teams. Empty when no team matched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grants {
    /// Cluster name to namespaces, or `None` for the whole cluster.
    pub clusters: BTreeMap<String, Option<BTreeSet<String>>>,
    pub aws_accounts: BTreeSet<String>,
    pub gitlab: BTreeSet<String>,
    pub github: BTreeSet<String>,
}

impl Teams {
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read the teams file {}", path.display()))?;
        Self::parse(&text)
            .with_context(|| format!("the teams file {} is not valid", path.display()))
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        let teams: Self = serde_norway::from_str(text)?;
        teams.check()?;
        Ok(teams)
    }

    fn check(&self) -> anyhow::Result<()> {
        ensure!(
            self.admins.iter().all(|group| !group.trim().is_empty()),
            "admins has a blank group"
        );
        let mut names = HashSet::new();
        for team in &self.list {
            ensure!(!team.name.trim().is_empty(), "a team has a blank name");
            ensure!(
                names.insert(&team.name),
                "team {} is listed twice",
                team.name
            );
            team.check()
                .with_context(|| format!("team {}", team.name))?;
        }
        let mut agents = HashSet::new();
        let mut hashes = HashSet::new();
        for agent in &self.agents {
            ensure!(!agent.name.trim().is_empty(), "an agent has a blank name");
            ensure!(
                agents.insert(&agent.name),
                "agent {} is listed twice",
                agent.name
            );
            ensure!(
                agent.token_sha256.len() == 64
                    && agent.token_sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "agent {}: token_sha256 must be 64 hex digits, the SHA-256 of its token",
                agent.name
            );
            ensure!(
                hashes.insert(agent.token_sha256.to_ascii_lowercase()),
                "agent {} has the same token as another agent",
                agent.name
            );
            ensure!(
                !agent.teams.is_empty(),
                "agent {} lists no teams",
                agent.name
            );
            for team in &agent.teams {
                ensure!(
                    names.contains(team),
                    "agent {} names team {team}, which isn't in the file",
                    agent.name
                );
            }
        }
        Ok(())
    }

    /// The agent whose token hashes to `token_sha256`, with what it may read.
    pub fn agent(&self, token_sha256: &str) -> Option<(String, Access)> {
        let agent = self
            .agents
            .iter()
            .find(|agent| agent.token_sha256.eq_ignore_ascii_case(token_sha256))?;
        let teams: Vec<&Team> = self
            .list
            .iter()
            .filter(|team| agent.teams.contains(&team.name))
            .collect();
        let mut grants = Grants::default();
        for team in &teams {
            team.grant(&mut grants);
        }
        Some((
            format!("agent:{}", agent.name),
            Access {
                admin: false,
                teams: teams.iter().map(|team| team.name.clone()).collect(),
                scope: Scope::Limited(grants),
                record: agent.record,
            },
        ))
    }

    pub fn access(&self, groups: &[String]) -> Access {
        let member = |team_groups: &[String]| team_groups.iter().any(|g| groups.contains(g));
        let teams: Vec<&Team> = self.list.iter().filter(|t| member(&t.groups)).collect();
        let admin = member(&self.admins);
        let scope = if admin {
            Scope::All
        } else {
            let mut grants = Grants::default();
            for team in &teams {
                team.grant(&mut grants);
            }
            Scope::Limited(grants)
        };
        Access {
            admin,
            teams: teams.iter().map(|team| team.name.clone()).collect(),
            scope,
            record: true,
        }
    }
}

impl Team {
    fn check(&self) -> anyhow::Result<()> {
        ensure!(!self.groups.is_empty(), "lists no groups");
        ensure!(
            self.groups.iter().all(|group| !group.trim().is_empty()),
            "has a blank group"
        );
        ensure!(
            !self.clusters.is_empty()
                || !self.aws_accounts.is_empty()
                || !self.gitlab.is_empty()
                || !self.github.is_empty(),
            "grants nothing: give it clusters, aws_accounts, gitlab or github"
        );
        for (cluster, namespaces) in &self.clusters {
            ensure!(!cluster.trim().is_empty(), "has a blank cluster name");
            ensure!(
                !namespaces.is_empty(),
                "cluster {cluster} lists no namespaces; use [\"*\"] for all of them"
            );
            if namespaces.iter().any(|ns| ns == ALL_NAMESPACES) && namespaces.len() > 1 {
                bail!("cluster {cluster} lists \"*\" with other namespaces");
            }
            ensure!(
                namespaces.iter().all(|ns| !ns.trim().is_empty()),
                "cluster {cluster} has a blank namespace"
            );
        }
        for account in &self.aws_accounts {
            ensure!(
                account.len() == 12 && account.bytes().all(|b| b.is_ascii_digit()),
                "AWS account {account} is not 12 digits; quote it so YAML keeps leading zeros"
            );
        }
        for path in &self.gitlab {
            ensure!(
                !path.trim().is_empty() && !path.starts_with('/') && !path.ends_with('/'),
                "GitLab path {path:?} must be a group or project path such as payments/api"
            );
        }
        for path in &self.github {
            ensure!(
                !path.trim().is_empty()
                    && !path.starts_with('/')
                    && !path.ends_with('/')
                    && path.matches('/').count() <= 1,
                "GitHub path {path:?} must be an owner or repository such as acme/payments"
            );
        }
        Ok(())
    }

    fn grant(&self, grants: &mut Grants) {
        for (cluster, namespaces) in &self.clusters {
            let whole = namespaces.iter().any(|ns| ns == ALL_NAMESPACES);
            let entry = grants
                .clusters
                .entry(cluster.clone())
                .or_insert_with(|| Some(BTreeSet::new()));
            match entry {
                Some(_) if whole => *entry = None,
                Some(set) => set.extend(namespaces.iter().cloned()),
                None => {}
            }
        }
        grants
            .aws_accounts
            .extend(self.aws_accounts.iter().cloned());
        grants.gitlab.extend(self.gitlab.iter().cloned());
        grants.github.extend(self.github.iter().cloned());
    }
}

impl Scope {
    /// Whether a change is inside the scope. The SQL in the store says the
    /// same thing; this checks one change that was fetched by id.
    pub fn allows(&self, change: &ChangeEvent) -> bool {
        let Self::Limited(grants) = self else {
            return true;
        };
        let target = &change.target;
        let in_cluster = target.cluster.as_ref().and_then(|c| grants.clusters.get(c));
        let cluster_ok = match in_cluster {
            Some(None) => true,
            Some(Some(namespaces)) => target
                .namespace
                .as_ref()
                .is_some_and(|ns| namespaces.contains(ns)),
            None => false,
        };
        let account_ok = target
            .aws_account
            .as_ref()
            .is_some_and(|account| grants.aws_accounts.contains(account));
        let repository_ok = grants.paths(change.source).is_some_and(|paths| {
            target
                .name
                .as_ref()
                .is_some_and(|name| paths.iter().any(|path| covers(path, name)))
        });
        cluster_ok || account_ok || repository_ok
    }

    /// Whether the scope can cover anything from a source at all.
    pub fn may_see(&self, source: Source) -> bool {
        match self {
            Self::All => true,
            Self::Limited(grants) => match source {
                Source::Kubernetes | Source::Argocd | Source::Flux | Source::Helm => {
                    !grants.clusters.is_empty()
                }
                Source::Cloudtrail | Source::Terraform => !grants.aws_accounts.is_empty(),
                Source::Gitlab | Source::Github => {
                    grants.paths(source).is_some_and(|paths| !paths.is_empty())
                }
            },
        }
    }

    /// Whether the scope covers anything at all. A user in no team doesn't.
    pub fn sees_anything(&self) -> bool {
        match self {
            Self::All => true,
            Self::Limited(grants) => {
                !(grants.clusters.is_empty()
                    && grants.aws_accounts.is_empty()
                    && grants.gitlab.is_empty()
                    && grants.github.is_empty())
            }
        }
    }

    /// Whether the scope covers a namespace of a cluster, as it would a
    /// change in it.
    pub fn sees_namespace(&self, cluster: &str, namespace: &str) -> bool {
        match self {
            Self::All => true,
            Self::Limited(grants) => match grants.clusters.get(cluster) {
                Some(None) => true,
                Some(Some(namespaces)) => namespaces.contains(namespace),
                None => false,
            },
        }
    }

    /// Whether the scope covers a whole cluster, as cluster-wide objects need.
    pub fn sees_whole_cluster(&self, cluster: &str) -> bool {
        match self {
            Self::All => true,
            Self::Limited(grants) => matches!(grants.clusters.get(cluster), Some(None)),
        }
    }

    pub fn sees_aws_account(&self, account: &str) -> bool {
        match self {
            Self::All => true,
            Self::Limited(grants) => grants.aws_accounts.contains(account),
        }
    }

    /// Whether the scope names a cluster, so its agent's gaps may be shown.
    pub fn sees_cluster(&self, cluster: &str) -> bool {
        match self {
            Self::All => true,
            Self::Limited(grants) => grants.clusters.contains_key(cluster),
        }
    }
}

impl Grants {
    /// The repository paths granted for a source that names changes by them.
    pub fn paths(&self, source: Source) -> Option<&BTreeSet<String>> {
        match source {
            Source::Gitlab => Some(&self.gitlab),
            Source::Github => Some(&self.github),
            _ => None,
        }
    }
}

/// A GitLab or GitHub path covers itself and every path under it.
pub fn covers(path: &str, name: &str) -> bool {
    name == path
        || name
            .strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use tidemark_core::{Kind, Target};
    use time::OffsetDateTime;
    use ulid::Ulid;

    use super::*;

    const FILE: &str = r#"
admins: [platform]
teams:
  - name: payments
    groups: [payments-eng]
    clusters:
      prod: [payments]
      staging: ["*"]
    aws_accounts: ["111122223333"]
    gitlab: [payments]
  - name: search
    groups: [search-eng]
    clusters:
      prod: [search]
"#;

    #[test]
    fn an_agent_reads_as_its_teams_and_never_as_an_admin() {
        let file = format!(
            "{FILE}agents:\n  - name: holmes\n    token_sha256: EB47b9ce4840a5b3ea138b8691253b78035b9289d9014409067e9844c272ef99\n    teams: [search]\n\
             \x20 - name: scribe\n    token_sha256: {}\n    teams: [search]\n    record: true\n",
            "1".repeat(64)
        );
        let teams = Teams::parse(&file).unwrap();
        let (name, access) = teams
            .agent("eb47b9ce4840a5b3ea138b8691253b78035b9289d9014409067e9844c272ef99")
            .unwrap();
        assert_eq!(name, "agent:holmes");
        let person = teams.access(&groups(&["search-eng"]));
        assert_eq!(access.scope, person.scope);
        assert_eq!(access.teams, person.teams);
        assert!(!access.admin);
        assert!(person.record, "people may record findings");
        assert!(!access.record, "an agent may not, unless the file says so");
        let (_, scribe) = teams.agent(&"1".repeat(64)).unwrap();
        assert!(scribe.record);
        assert!(teams.agent(&"0".repeat(64)).is_none());
    }

    fn groups(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    fn change(source: Source, target: Target) -> ChangeEvent {
        let now = OffsetDateTime::now_utc();
        ChangeEvent {
            id: Ulid::generate(),
            occurred_at: now,
            observed_at: now,
            source,
            kind: Kind::Deploy,
            action: "update".into(),
            actor: "unknown".into(),
            target,
            service: None,
            summary: "a change".into(),
            diff: None,
            risk: Kind::Deploy.risk(),
            links: Vec::new(),
            raw_ref: "ref".into(),
            revisions: Vec::new(),
            found_late: false,
            change_set_id: Ulid::generate(),
        }
    }

    fn k8s(cluster: &str, namespace: Option<&str>) -> ChangeEvent {
        change(
            Source::Kubernetes,
            Target {
                cluster: Some(cluster.into()),
                namespace: namespace.map(Into::into),
                ..Target::default()
            },
        )
    }

    #[test]
    fn a_team_sees_its_namespaces_and_not_its_neighbours() {
        let teams = Teams::parse(FILE).unwrap();
        let access = teams.access(&groups(&["payments-eng"]));
        assert!(!access.admin);
        assert_eq!(access.teams, ["payments"]);

        assert!(access.scope.allows(&k8s("prod", Some("payments"))));
        assert!(!access.scope.allows(&k8s("prod", Some("search"))));
        // Cluster-wide objects need the whole cluster.
        assert!(!access.scope.allows(&k8s("prod", None)));
        assert!(access.scope.allows(&k8s("staging", None)));
        assert!(access.scope.allows(&k8s("staging", Some("search"))));
        assert!(!access.scope.allows(&k8s("dev", Some("payments"))));
        // A Helm release is seen as the namespace it is installed in.
        let release = |namespace: &str| {
            let mut change = k8s("prod", Some(namespace));
            change.source = Source::Helm;
            change
        };
        assert!(access.scope.may_see(Source::Helm));
        assert!(access.scope.allows(&release("payments")));
        assert!(!access.scope.allows(&release("search")));
    }

    #[test]
    fn github_owners_cover_their_repositories() {
        let teams = Teams::parse(
            "teams:\n  - {name: payments, groups: [payments-eng], github: [acme/payments, tools]}\n",
        )
        .unwrap();
        let access = teams.access(&groups(&["payments-eng"]));
        let github = |name: &str| {
            change(
                Source::Github,
                Target {
                    name: Some(name.into()),
                    ..Target::default()
                },
            )
        };
        assert!(access.scope.allows(&github("acme/payments")));
        assert!(access.scope.allows(&github("tools/deploy")));
        assert!(!access.scope.allows(&github("acme/search")));
        assert!(!access.scope.allows(&change(
            Source::Gitlab,
            Target {
                name: Some("acme/payments".into()),
                ..Target::default()
            },
        )));
        assert!(access.scope.may_see(Source::Github));
        assert!(!access.scope.may_see(Source::Gitlab));
        let err =
            Teams::parse("teams:\n  - {name: a, groups: [g], github: [a/b/c]}\n").unwrap_err();
        assert!(format!("{err:#}").contains("GitHub path"), "{err:#}");
    }

    #[test]
    fn accounts_and_gitlab_paths_are_granted() {
        let access = Teams::parse(FILE)
            .unwrap()
            .access(&groups(&["payments-eng"]));
        let aws = |account: &str| {
            change(
                Source::Cloudtrail,
                Target {
                    aws_account: Some(account.into()),
                    ..Target::default()
                },
            )
        };
        let gitlab = |path: &str| {
            change(
                Source::Gitlab,
                Target {
                    name: Some(path.into()),
                    ..Target::default()
                },
            )
        };
        assert!(access.scope.allows(&aws("111122223333")));
        assert!(!access.scope.allows(&aws("444455556666")));
        assert!(access.scope.allows(&gitlab("payments")));
        assert!(access.scope.allows(&gitlab("payments/api")));
        assert!(!access.scope.allows(&gitlab("payments-legacy/api")));
        assert!(!access.scope.allows(&gitlab("search/api")));
    }

    #[test]
    fn teams_add_up_and_admins_see_everything() {
        let teams = Teams::parse(FILE).unwrap();
        let both = teams.access(&groups(&["payments-eng", "search-eng"]));
        assert_eq!(both.teams, ["payments", "search"]);
        assert!(both.scope.allows(&k8s("prod", Some("search"))));
        assert!(both.scope.sees_cluster("prod"));
        assert!(!both.scope.sees_cluster("dev"));

        let admin = teams.access(&groups(&["platform"]));
        assert!(admin.admin);
        assert_eq!(admin.scope, Scope::All);
    }

    #[test]
    fn no_team_sees_nothing() {
        let access = Teams::parse(FILE).unwrap().access(&groups(&["marketing"]));
        assert!(access.teams.is_empty());
        assert_eq!(access.scope, Scope::Limited(Grants::default()));
        assert!(!access.scope.allows(&k8s("prod", Some("payments"))));
        assert!(!access.scope.sees_cluster("prod"));
    }

    #[test]
    fn the_example_file_is_valid() {
        let teams = Teams::parse(include_str!("../../../deploy/teams.example.yaml")).unwrap();
        let access = teams.access(&groups(&["payments-eng"]));
        assert!(
            access
                .scope
                .allows(&k8s("prod-eu-1", Some("payments-jobs")))
        );
    }

    #[test]
    fn bad_files_are_refused() {
        let refused = |text: &str| Teams::parse(text).unwrap_err();
        let err = refused("teams:\n  - name: a\n    groups: [g]\n");
        assert!(format!("{err:#}").contains("grants nothing"), "{err:#}");
        let err = refused("teams:\n  - name: a\n    groups: [g]\n    aws_accounts: [12345]\n");
        assert!(format!("{err:#}").contains("not 12 digits"), "{err:#}");
        let err = refused("teams:\n  - name: a\n    groups: [g]\n    clusters: {prod: []}\n");
        assert!(
            format!("{err:#}").contains("lists no namespaces"),
            "{err:#}"
        );
        let err = refused("teams:\n  - name: a\n    groups: [g]\n    clusters: {prod: ['*', x]}\n");
        assert!(
            format!("{err:#}").contains("with other namespaces"),
            "{err:#}"
        );
        let err = refused("teams:\n  - name: a\n    groups: [g]\n    gitlab: [payments/]\n");
        assert!(format!("{err:#}").contains("GitLab path"), "{err:#}");
        let err = refused("teams:\n  - name: a\n    group: [g]\n");
        assert!(format!("{err:#}").contains("unknown field"), "{err:#}");
        let err = refused(
            "teams:\n  - {name: a, groups: [g], gitlab: [x]}\n  - {name: a, groups: [g], gitlab: [y]}\n",
        );
        assert!(format!("{err:#}").contains("listed twice"), "{err:#}");
        let team = "teams:\n  - {name: a, groups: [g], gitlab: [x]}\nagents:\n";
        let hash = "eb47b9ce4840a5b3ea138b8691253b78035b9289d9014409067e9844c272ef99";
        for (agent, says) in [
            (
                format!("  - {{name: bot, token_sha256: {hash}, teams: [b]}}\n"),
                "isn't in the file",
            ),
            (
                "  - {name: bot, token_sha256: abc, teams: [a]}\n".to_owned(),
                "64 hex digits",
            ),
            (
                format!("  - {{name: bot, token_sha256: {hash}, teams: []}}\n"),
                "lists no teams",
            ),
            (
                format!(
                    "  - {{name: bot, token_sha256: {hash}, teams: [a]}}\n  - {{name: other, token_sha256: {}, teams: [a]}}\n",
                    hash.to_uppercase()
                ),
                "same token",
            ),
            (
                format!("  - {{name: bot, token: {hash}, teams: [a]}}\n"),
                "unknown field",
            ),
        ] {
            let err = refused(&format!("{team}{agent}"));
            assert!(format!("{err:#}").contains(says), "{says}: {err:#}");
        }
    }
}
