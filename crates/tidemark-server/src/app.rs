use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};
use serde::Serialize;
use tidemark_core::Redactor;

use crate::{
    api, auth, demo::Replay, notify::Notifier, ranking::Rules, retention::Retention,
    services::Services, store::Store, ui,
};

#[derive(Debug, Clone)]
pub struct AppState {
    pub store: Store,
    pub redactor: Arc<Redactor>,
    /// Bearer token agents send to `/v1/events`, shared by every cluster.
    pub ingest_token: Option<Arc<str>>,
    /// Each cluster's own ingest token, which writes for that cluster only.
    /// Ingest is off when neither this nor `ingest_token` is set.
    pub cluster_tokens: Option<Arc<crate::cluster_tokens::ClusterTokens>>,
    /// Bearer token Alertmanager and Grafana send to `/v1/alerts`. Alerts are
    /// off without one.
    pub alert_token: Option<Arc<str>>,
    /// Bearer token CI sends with Terraform applies. They are off without one.
    pub terraform_token: Option<Arc<str>>,
    /// Secret GitLab sends in `X-Gitlab-Token`. GitLab webhooks are off without one.
    pub gitlab_secret: Option<Arc<str>>,
    /// Secret GitHub signs its webhooks with. They are off without one.
    pub github_secret: Option<Arc<str>>,
    /// Secret PagerDuty signs its webhooks with. They are off without one.
    pub pagerduty_secret: Option<Arc<str>>,
    /// The built-in demo incident's replay, when the server runs `--demo`.
    pub demo: Option<Arc<Replay>>,
    /// Sign-in. Without it, reads are served to loopback only.
    pub oidc: Option<Arc<auth::Oidc>>,
    /// How long changes from each source are kept.
    pub retention: Arc<Retention>,
    /// Whether the CloudTrail queue reader or backfill runs.
    pub cloudtrail: bool,
    /// What each service depends on, from the services file.
    pub services: Arc<Services>,
    /// The ranking rules' settings.
    pub ranking: Arc<Rules>,
    /// Where alerts' likely causes are posted. Off without a channel.
    pub notifier: Option<Arc<Notifier>>,
}

impl AppState {
    pub fn new(store: Store, ingest_token: Option<String>) -> Self {
        Self {
            store,
            redactor: Arc::new(Redactor::builtin()),
            // A blank token would let a blank Authorization header through.
            ingest_token: ingest_token
                .filter(|token| !token.trim().is_empty())
                .map(Into::into),
            cluster_tokens: None,
            alert_token: None,
            terraform_token: None,
            gitlab_secret: None,
            github_secret: None,
            pagerduty_secret: None,
            demo: None,
            oidc: None,
            retention: Arc::new(Retention::new(90, &[]).expect("no overrides to clash")),
            cloudtrail: false,
            services: Arc::new(Services::default()),
            ranking: Arc::new(Rules::default()),
            notifier: None,
        }
    }
}

#[derive(Debug, Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
    demo: bool,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .merge(api::routes(&state))
        .merge(auth::routes())
        .fallback(get(ui::serve))
        .with_state(state)
}

/// The intake listener's router: agent ingest, GitLab webhooks and the
/// health check, and nothing that reads changes.
pub fn intake_router(state: AppState) -> Router {
    Router::new()
        // For probes: the main listener may only be reachable on loopback.
        .route("/healthz", get(healthz))
        .merge(api::intake_routes(&state))
        .with_state(state)
}

async fn healthz(State(state): State<AppState>) -> Json<Health> {
    Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        demo: state.demo.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn healthz_reports_ok_and_version() {
        let state = AppState::new(crate::store::tests::memory_store().await, None);
        let response = router(state)
            .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), 200);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], "ok");
        assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(json["demo"], false);
    }
}
