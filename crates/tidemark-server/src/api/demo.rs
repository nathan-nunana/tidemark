//! `GET /v1/demo/replay`: the demo incident's service map, health and alert.

use axum::{Json, Router, extract::State, http::StatusCode, middleware, routing::get};

use super::ApiError;
use crate::{app::AppState, demo::Replay};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/demo/replay", get(replay))
        .route_layer(middleware::from_fn(super::loopback_host_only))
}

async fn replay(State(state): State<AppState>) -> Result<Json<Replay>, ApiError> {
    state.demo.as_deref().cloned().map(Json).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "there is no replay without recorded health yet; start the server with --demo \
                 to see the sample incident",
        )
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{body::Body, http::Request};
    use time::OffsetDateTime;

    use crate::{api::testing::send, app::AppState, demo, store::tests::memory_store};

    fn get() -> Request<Body> {
        Request::get("/v1/demo/replay").body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn replay_is_404_without_demo() {
        let state = AppState::new(memory_store().await, None);
        let (status, body) = send(state, get()).await;
        assert_eq!(status, 404);
        assert!(body["error"].as_str().unwrap().contains("--demo"), "{body}");
    }

    #[tokio::test]
    async fn replay_is_served_with_demo() {
        let mut state = AppState::new(memory_store().await, None);
        let replay = demo::replay(OffsetDateTime::now_utc()).unwrap();
        state.demo = Some(Arc::new(replay.clone()));
        let (status, body) = send(state, get()).await;
        assert_eq!(status, 200);
        assert_eq!(
            body["services"].as_array().unwrap().len(),
            replay.services.len()
        );
        assert_eq!(body["health"][0]["status"], "failing");
    }
}
