//! Serves the web UI from `web/dist`. Release builds embed the files in the
//! binary; debug builds read them from disk, so a fresh `pnpm build` shows up
//! without recompiling.

use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
};
use rust_embed::RustEmbed;

use crate::{api::ApiError, app::AppState, auth};

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
// A server built before the UI still compiles and explains what is missing.
#[allow_missing = true]
struct Assets;

const NOT_BUILT: &str = "The web UI is not built into this binary. Run `just build` to build it, \
                         then start the server again.\n";

/// Answers any GET the API routes don't claim.
pub async fn serve(State(state): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path == "v1" || path.starts_with("v1/") {
        return ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no endpoint at {}", uri.path()),
        )
        .into_response();
    }
    let path = if path.is_empty() { "index.html" } else { path };
    if path.split('/').any(|part| part == "..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    // Hashed assets hold no data; pages send signed-out users to sign in.
    if !path.starts_with("assets/") {
        match auth::signed_in(&state, &headers).await {
            Ok(Some(_)) => {}
            Ok(None) => return Redirect::to("/auth/login").into_response(),
            Err(err) => return ApiError::from(err).into_response(),
        }
    }

    match Assets::get(path) {
        Some(file) => {
            // Vite puts a content hash in every name under assets/, so those
            // never change; index.html must be checked each time.
            let cache = if path.starts_with("assets/") {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            (
                [
                    (header::CONTENT_TYPE, file.metadata.mimetype().to_owned()),
                    (header::CACHE_CONTROL, cache.to_owned()),
                ],
                Body::from(file.data),
            )
                .into_response()
        }
        None if path == "index.html" => {
            (StatusCode::SERVICE_UNAVAILABLE, NOT_BUILT).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    use crate::{
        app::{AppState, router},
        store::tests::memory_store,
    };

    async fn get(path: &str) -> (u16, String, String) {
        let state = AppState::new(memory_store().await, None);
        let response = router(state)
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            content_type,
            String::from_utf8_lossy(&body).into_owned(),
        )
    }

    // CI runs the Rust tests before it builds the UI, so either answer is right.
    #[tokio::test]
    async fn missing_ui_explains_how_to_build_it() {
        let (status, content_type, body) = get("/").await;
        match status {
            200 => assert!(content_type.starts_with("text/html"), "{content_type}"),
            503 => assert!(body.contains("just build"), "{body}"),
            other => panic!("unexpected status {other}"),
        }
    }

    #[tokio::test]
    async fn unknown_asset_is_404() {
        assert_eq!(get("/assets/nope-123.js").await.0, 404);
        assert_eq!(get("/../Cargo.toml").await.0, 404);
    }

    #[tokio::test]
    async fn api_routes_win_over_ui() {
        let (status, content_type, _) = get("/healthz").await;
        assert_eq!(status, 200);
        assert_eq!(content_type, "application/json");

        let (status, _, body) = get("/v1/nope").await;
        assert_eq!(status, 404);
        assert!(body.contains("no endpoint at /v1/nope"), "{body}");
    }
}
