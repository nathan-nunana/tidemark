//! `GET /v1/service-links`: the dependencies the services file names, the
//! app each service is part of, and the service each listed resource makes up.

use std::collections::BTreeMap;

use axum::{Extension, Json, Router, extract::State, middleware, routing::get};
use serde::Serialize;

use crate::{
    app::AppState,
    auth::{self, Reader},
    services::Link,
};

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new().route(
        "/v1/service-links",
        get(links).layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_reader,
        )),
    )
}

#[derive(Debug, Serialize)]
struct LinkList {
    links: Vec<Link>,
    /// The app each service names with `project:`, by service.
    projects: BTreeMap<String, String>,
    /// The service each `resources:` entry belongs to, by resource.
    resources: BTreeMap<String, String>,
}

/// The whole file for anyone whose teams cover something: its entries have
/// no cluster or namespace to scope them by. Someone in no team sees no
/// links, as they see no changes.
async fn links(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
) -> Json<LinkList> {
    if !reader.scope().sees_anything() {
        return Json(LinkList {
            links: Vec::new(),
            projects: BTreeMap::new(),
            resources: BTreeMap::new(),
        });
    }
    Json(LinkList {
        links: state.services.links(),
        projects: state.services.projects(),
        resources: state.services.resources(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        body::Body,
        http::{Request, header},
    };
    use serde_json::json;

    use crate::{
        api::testing::send,
        app::AppState,
        auth::tests::{offline, session_cookie},
        services::Services,
        store::tests::memory_store,
        teams::Teams,
    };

    fn get() -> Request<Body> {
        Request::get("/v1/service-links")
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn serves_the_files_links_and_none_without_one() {
        let mut state = AppState::new(memory_store().await, None);
        let (_, body) = send(state.clone(), get()).await;
        assert_eq!(body, json!({"links": [], "projects": {}, "resources": {}}));

        state.services = Arc::new(
            Services::parse(
                "services:\n  checkout:\n    project: storefront\n    depends_on: [orders]\n    resources: [checkout-sg]\n",
            )
            .unwrap(),
        );
        let (_, body) = send(state, get()).await;
        assert_eq!(
            body,
            json!({
                "links": [{"from": "checkout", "to": "orders"}],
                "projects": {"checkout": "storefront"},
                "resources": {"checkout-sg": "checkout"},
            })
        );
    }

    #[tokio::test]
    async fn someone_in_no_team_sees_no_links() {
        let teams: Teams = serde_norway::from_str(
            "teams:\n  - name: shop\n    groups: [shop-eng]\n    clusters:\n      prod: [shop]\n",
        )
        .unwrap();
        let mut state = AppState::new(memory_store().await, None);
        state.oidc = Some(Arc::new(offline(teams, "https://tm.example.com/")));
        state.services = Arc::new(
            Services::parse("services:\n  checkout:\n    depends_on: [orders]\n").unwrap(),
        );
        for (groups, expected) in [(&["shop-eng"][..], 1), (&["other"][..], 0)] {
            let cookie = session_cookie(&state, "ana@example.com", groups).await;
            let request = Request::get("/v1/service-links")
                .header(header::HOST, "tm.example.com")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap();
            let (_, body) = send(state.clone(), request).await;
            assert_eq!(
                body["links"].as_array().unwrap().len(),
                expected,
                "{groups:?}: {body}"
            );
        }
    }
}
