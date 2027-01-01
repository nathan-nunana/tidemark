use std::{fmt, sync::Arc};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, header},
    middleware,
    response::Response,
    routing::get,
};
use serde::Serialize;
use tidemark_core::Redactor;

use crate::{
    api, auth, demo::Replay, limits, notify::Notifier, ranking::Rules, retention::Retention,
    services::Services, store::Store, ui,
};

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub redactor: Arc<Redactor>,
    /// Bearer token agents send to `/v1/events`, shared by every cluster.
    pub ingest_token: Option<Arc<str>>,
    /// Each cluster's own ingest token, which writes for that cluster only.
    /// Ingest is off when neither this nor `ingest_token` is set.
    pub senders: Option<Arc<crate::senders::Senders>>,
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

// Written by hand so no token or secret reaches a log line: each shows only
// whether it is set.
impl fmt::Debug for AppState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let set = |secret: &Option<Arc<str>>| secret.as_ref().map(|_| "***");
        f.debug_struct("AppState")
            .field("store", &self.store)
            .field("ingest_token", &set(&self.ingest_token))
            .field("senders", &self.senders)
            .field("alert_token", &set(&self.alert_token))
            .field("terraform_token", &set(&self.terraform_token))
            .field("gitlab_secret", &set(&self.gitlab_secret))
            .field("github_secret", &set(&self.github_secret))
            .field("pagerduty_secret", &set(&self.pagerduty_secret))
            .field("demo", &self.demo.is_some())
            .field("oidc", &self.oidc)
            .field("cloudtrail", &self.cloudtrail)
            .field("notifier", &self.notifier)
            .finish_non_exhaustive()
    }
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
            senders: None,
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
    let routes = Router::new()
        .route("/healthz", get(healthz))
        .merge(api::routes(&state))
        .merge(auth::routes())
        .fallback(get(ui::serve));
    limits::bounded(routes, limits::MAX_IN_FLIGHT, limits::REQUEST_TIMEOUT)
        .layer(middleware::from_fn(|request, next| {
            auth::log_refusal("read", request, next)
        }))
        .layer(middleware::map_response_with_state(
            state.clone(),
            security_headers,
        ))
        .with_state(state)
}

/// What every answer on the read listener carries: pages run only Tidemark's
/// own scripts and styles and can't be framed, nothing is sniffed as another
/// type, URLs stay out of other sites' logs, and over HTTPS browsers keep to
/// HTTPS. The referrer policy is `same-origin`, not `no-referrer`: under
/// `no-referrer` a browser sends `Origin: null` on Tidemark's own form posts,
/// and sign-out would refuse them.
async fn security_headers(State(state): State<AppState>, mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; \
             form-action 'self'; object-src 'none'",
        ),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    if state.oidc.as_deref().is_some_and(auth::Oidc::https) {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    response
}

/// The intake listener's router: agent ingest, GitLab webhooks and the
/// health check, and nothing that reads changes.
pub fn intake_router(state: AppState) -> Router {
    // Signed webhooks get slots of their own: their bodies are read before
    // they can be checked, so a stranger sending slow ones mustn't hold the
    // slots agents need.
    Router::new()
        // For probes: the main listener may only be reachable on loopback.
        // It says nothing else, since this listener may face the internet
        // and a version tells a stranger which advisories apply.
        .route(
            "/healthz",
            get(|| async { Json(serde_json::json!({"status": "ok"})) }),
        )
        .merge(limits::bounded(
            api::intake_routes(&state),
            limits::MAX_IN_FLIGHT,
            limits::REQUEST_TIMEOUT,
        ))
        .merge(limits::bounded(
            api::signed_intake_routes(&state),
            limits::MAX_SIGNED_IN_FLIGHT,
            limits::REQUEST_TIMEOUT,
        ))
        .layer(middleware::from_fn(|request, next| {
            auth::log_refusal("intake", request, next)
        }))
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
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    use super::*;

    /// Log lines written while `run` runs, as JSON.
    async fn logged<F: Future<Output = ()>>(run: F) -> String {
        #[derive(Clone, Default)]
        struct Lines(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Lines {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        // Other tests reach the same log lines on their own threads, where
        // nothing listens. One that reaches a line for the first time while
        // this subscriber is being registered can leave that line marked as
        // never wanted, so this subscriber would miss it. Asking every line
        // again now undoes that.
        tracing::callsite::rebuild_interest_cache();
        run.await;
        String::from_utf8(lines.0.lock().unwrap().clone()).unwrap()
    }

    #[tokio::test]
    async fn refusals_are_logged_without_the_token() {
        let token = "intake-test-token-0123456789abcdef".to_string();
        let mut state = AppState::new(crate::store::tests::memory_store().await, Some(token));
        state.oidc = Some(Arc::new(crate::auth::tests::offline(
            crate::teams::Teams::default(),
            "https://tm.example.com/",
        )));
        let wrong = "wrong-token-that-must-not-be-logged-0123";
        let send = |router: Router, method: &str, path: &str| {
            router.oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {wrong}"))
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        let logs = logged(async {
            let intake = intake_router(state.clone());
            let refused = send(intake.clone(), "POST", "/v1/events").await.unwrap();
            assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
            let healthy = send(intake, "GET", "/healthz").await.unwrap();
            assert_eq!(healthy.status(), StatusCode::OK);
            let read = send(router(state), "GET", "/v1/changes?actor=ana")
                .await
                .unwrap();
            assert_eq!(read.status(), StatusCode::UNAUTHORIZED);
        })
        .await;

        let refusals: Vec<serde_json::Value> = logs
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|line| line["fields"]["message"] == "refused a request")
            .map(|line| line["fields"].clone())
            .collect();
        let prefix = &crate::auth::token_hash(wrong)[..12];
        assert_eq!(refusals.len(), 2, "{logs}");
        assert_eq!(refusals[0]["listener"], "intake");
        assert_eq!(refusals[0]["path"], "/v1/events");
        assert_eq!(refusals[0]["status"], 401);
        assert_eq!(refusals[0]["token_sha256_prefix"], prefix);
        assert_eq!(refusals[1]["listener"], "read");
        assert_eq!(refusals[1]["path"], "/v1/changes", "no query");
        assert!(!logs.contains(wrong), "the token was logged");
    }

    #[tokio::test]
    async fn slow_signed_webhooks_leave_the_agents_slots_free() {
        let token = "intake-test-token-0123456789abcdef".to_string();
        let state = AppState::new(crate::store::tests::memory_store().await, Some(token));
        let intake = intake_router(state);
        let stalled = || {
            let body = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>();
            Request::post("/v1/alerts/pagerduty")
                .body(Body::from_stream(body))
                .unwrap()
        };
        let held: Vec<_> = (0..limits::MAX_SIGNED_IN_FLIGHT)
            .map(|_| tokio::spawn(intake.clone().oneshot(stalled())))
            .collect();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let more = intake.clone().oneshot(stalled()).await.unwrap();
        assert_eq!(more.status(), StatusCode::SERVICE_UNAVAILABLE);
        // Agents still get in: this one is turned away for its missing
        // token, not for want of a slot.
        let agent = intake
            .oneshot(Request::post("/v1/events").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(agent.status(), StatusCode::UNAUTHORIZED);
        for request in held {
            request.abort();
        }
    }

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

    #[tokio::test]
    async fn pages_and_reads_carry_the_security_headers() {
        let local = AppState::new(crate::store::tests::memory_store().await, None);
        let mut signed_in = local.clone();
        signed_in.oidc = Some(Arc::new(crate::auth::tests::offline(
            crate::teams::Teams::default(),
            "https://tm.example.com/",
        )));
        for (state, https) in [(local, false), (signed_in, true)] {
            for path in ["/", "/v1/me"] {
                let request = Request::get(path)
                    .header(header::HOST, "localhost")
                    .body(Body::empty())
                    .unwrap();
                let response = router(state.clone()).oneshot(request).await.unwrap();
                let headers = response.headers();
                let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
                assert!(csp.contains("default-src 'self'"), "{path}: {csp}");
                assert!(csp.contains("frame-ancestors 'none'"), "{path}: {csp}");
                assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
                assert_eq!(headers[header::REFERRER_POLICY], "same-origin");
                assert_eq!(
                    headers.contains_key(header::STRICT_TRANSPORT_SECURITY),
                    https,
                    "{path}: HSTS only over HTTPS"
                );
            }
        }
    }
}
