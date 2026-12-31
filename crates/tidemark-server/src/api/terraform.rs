//! `POST /v1/terraform/applies`: the plan CI just applied, as
//! `terraform show -json` prints it, with what CI knows in the query string.

use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Query, Request, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::post,
};
use tidemark_core::Collector;
use time::OffsetDateTime;

use super::{ApiError, ingest::bearer_matches};
use crate::{
    app::AppState,
    store::{IngestError, IngestOutcome},
    terraform::{Apply, Context, Plan, Terraform},
};

/// A plan carries every attribute before and after, so it can be large.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/terraform/applies", post(record))
        // Checks the token before the handler reads the body.
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_terraform_token,
        ))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

async fn require_terraform_token(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let Some(expected) = &state.terraform_token else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Terraform applies are off; start the server with --terraform-token",
        ));
    };
    if bearer_matches(request.headers(), expected) {
        Ok(next.run(request).await)
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing or wrong Terraform token",
        ))
    }
}

async fn record(
    State(state): State<AppState>,
    context: Result<Query<Context>, QueryRejection>,
    body: Result<Json<Plan>, JsonRejection>,
) -> Result<(StatusCode, Json<IngestOutcome>), ApiError> {
    let Query(context) = context.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let Json(plan) =
        body.map_err(|rejection| ApiError::new(rejection.status(), rejection.body_text()))?;
    if let Some(account) = context.aws_account.as_deref().map(str::trim)
        && !(account.len() == 12 && account.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(ApiError::bad_request(
            "aws_account must be a 12-digit AWS account ID",
        ));
    }
    let now = OffsetDateTime::now_utc();
    let mut changes = Terraform.collect(Apply { plan, context }, now);
    if changes.is_empty() {
        return Ok((StatusCode::ACCEPTED, Json(IngestOutcome::default())));
    }
    for change in &mut changes {
        state
            .redactor
            .redact(change)
            .map_err(|err| ApiError::bad_request(err.to_string()))?;
    }
    match state.store.ingest(changes, now).await {
        Ok(outcome) => Ok((StatusCode::ACCEPTED, Json(outcome))),
        Err(IngestError::Invalid(message)) => Err(ApiError::bad_request(message)),
        Err(IngestError::Database(err)) => Err(anyhow::Error::from(err).into()),
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use serde_json::{Value, json};
    use tidemark_core::Source;

    use crate::{
        api::testing::{send, send_intake},
        app::AppState,
        gitlab::tests::pipeline_hook,
        store::tests::{incoming, memory_store, stored_by_ref},
        terraform::tests::{SHA, plan_json},
    };

    async fn state() -> AppState {
        let mut state = AppState::new(memory_store().await, None);
        state.terraform_token = Some("tf-token".into());
        state.gitlab_secret = Some("hook-secret".into());
        state
    }

    fn apply(query: &str, body: &Value, token: Option<&str>) -> Request<Body> {
        let mut request = Request::post(format!("/v1/terraform/applies{query}"))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    #[tokio::test]
    async fn refuses_a_missing_or_wrong_token_and_is_off_without_one() {
        let state = state().await;
        for token in [None, Some(""), Some("nope")] {
            let (status, _) = send_intake(state.clone(), apply("", &plan_json(), token)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
        }
        let off = AppState::new(memory_store().await, None);
        let (status, _) = send_intake(off, apply("", &plan_json(), Some("tf-token"))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn an_apply_is_stored_once_on_either_listener() {
        let state = state().await;
        let query = "?workspace=prod&user=ama";
        let (status, body) =
            send_intake(state.clone(), apply(query, &plan_json(), Some("tf-token"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body, json!({"accepted": 1, "duplicates": 0}));
        let (status, body) = send(state, apply(query, &plan_json(), Some("tf-token"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body, json!({"accepted": 0, "duplicates": 1}));
    }

    #[tokio::test]
    async fn refuses_an_account_that_is_not_one() {
        let (status, body) = send_intake(
            state().await,
            apply("?aws_account=prod", &plan_json(), Some("tf-token")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body["error"],
            "aws_account must be a 12-digit AWS account ID"
        );
    }

    #[tokio::test]
    async fn an_apply_that_changed_nothing_stores_nothing() {
        let (status, body) =
            send_intake(state().await, apply("", &json!({}), Some("tf-token"))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body, json!({"accepted": 0, "duplicates": 0}));
    }

    #[tokio::test]
    async fn apply_joins_its_pipeline_and_the_rollout() {
        let state = state().await;
        let hook = Request::post("/v1/webhooks/gitlab")
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-Gitlab-Token", "hook-secret")
            .body(Body::from(pipeline_hook("success").to_string()))
            .unwrap();
        let (status, _) = send_intake(state.clone(), hook).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        // Its own commit is a different one: the pipeline alone joins them.
        let query = "?workspace=prod&commit=0000000000000000000000000000000000000001\
                     &pipeline_url=https://gitlab.example.com:8443/shop/payments/-/pipelines/9113";
        let (status, _) =
            send_intake(state.clone(), apply(query, &plan_json(), Some("tf-token"))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let rollout = incoming(
            Source::Kubernetes,
            "k8s:prod/Deployment/shop/payments/9",
            Some(SHA),
        );
        state
            .store
            .ingest(vec![rollout], time::OffsetDateTime::now_utc())
            .await
            .unwrap();

        let terraform = stored_by_ref(&state.store, "terraform:/prod/2026-12-30T11:58:02Z").await;
        let pipeline = stored_by_ref(
            &state.store,
            "gitlab:gitlab.example.com:8443/30/pipeline/9113/success",
        )
        .await;
        let rollout = stored_by_ref(&state.store, "k8s:prod/Deployment/shop/payments/9").await;
        assert_eq!(terraform.change_set_id, pipeline.change_set_id);
        assert_eq!(terraform.change_set_id, rollout.change_set_id);
        assert_eq!(terraform.actor, "unknown");
    }
}
