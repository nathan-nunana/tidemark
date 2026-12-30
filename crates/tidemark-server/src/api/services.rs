//! `GET /v1/service-links`: the dependencies the services file names.

use axum::{Json, Router, extract::State, middleware, routing::get};
use serde::Serialize;

use crate::{app::AppState, auth, services::Link};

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
}

async fn links(State(state): State<AppState>) -> Json<LinkList> {
    Json(LinkList {
        links: state.services.links(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{body::Body, http::Request};
    use serde_json::json;

    use crate::{
        api::testing::send, app::AppState, services::Services, store::tests::memory_store,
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
        assert_eq!(body, json!({"links": []}));

        state.services = Arc::new(
            Services::parse("services:\n  checkout:\n    depends_on: [orders]\n").unwrap(),
        );
        let (_, body) = send(state, get()).await;
        assert_eq!(
            body,
            json!({"links": [{"from": "checkout", "to": "orders"}]})
        );
    }
}
