//! `POST /v1/terraform/applies`: the plan CI just applied, as
//! `terraform show -json` prints it, with what CI knows in the query string.

use axum::{
    Extension, Json, Router,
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

use super::{
    ApiError,
    ingest::{bearer, bearer_matches},
};
use crate::{
    app::AppState,
    senders::Bound,
    store::{IngestError, IngestOutcome},
    teams::covers,
    terraform::{Apply, Context, Plan, Terraform, pipeline_parts},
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

/// The CI job a token from the senders file belongs to, or `None` for the
/// shared `--terraform-token`, which posts for any account.
type Sender = Option<Bound>;

async fn require_terraform_token(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let senders = state.senders.as_ref().filter(|s| s.has_terraform());
    if state.terraform_token.is_none() && senders.is_none() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Terraform applies are off; start the server with --senders-file or --terraform-token",
        ));
    }
    let bound = senders
        .zip(bearer(request.headers()))
        .and_then(|(s, t)| s.terraform(t));
    let sender: Sender = match (bound, &state.terraform_token) {
        (Some(bound), _) => Some(bound),
        (None, Some(expected)) if bearer_matches(request.headers(), expected) => None,
        _ => {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "missing or wrong Terraform token",
            ));
        }
    };
    request.extensions_mut().insert(sender);
    Ok(next.run(request).await)
}

async fn record(
    State(state): State<AppState>,
    Extension(sender): Extension<Sender>,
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
    // A CI job's token posts for its own accounts only, so it can't write an
    // apply into another team's account.
    if let Some(bound) = &sender {
        let account = context.aws_account.as_deref().map(str::trim);
        if !account.is_some_and(|a| bound.allowed.contains(a)) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                format!(
                    "{} posts for AWS accounts {} only; set aws_account to one of them",
                    bound.name,
                    bound.allowed.iter().cloned().collect::<Vec<_>>().join(", ")
                ),
            ));
        }
    }
    let mut context = context;
    // A GitLab pipeline joins the apply to that pipeline's change set, so a
    // CI job's token keeps one only from a project under its gitlab_paths.
    // The commit still joins it.
    if let Some(bound) = &sender
        && let Some(url) = &context.pipeline_url
        && pipeline_parts(url).is_some_and(|(_, project, _)| {
            !bound.pipelines.iter().any(|path| covers(path, project))
        })
    {
        context.pipeline_url = None;
    }
    let now = OffsetDateTime::now_utc();
    let mut changes = Terraform.collect(Apply { plan, context }, now);
    if changes.is_empty() {
        return Ok((StatusCode::ACCEPTED, Json(IngestOutcome::default())));
    }
    for change in &mut changes {
        // The diff is Tidemark's own: each resource's address, and its action
        // as one of four words. The general rules would take an address such
        // as aws_secretsmanager_secret.db for the name of a secret and mask
        // its action, so only the address goes through the free-text rules.
        let diff = change.diff.take();
        state
            .redactor
            .redact(change)
            .map_err(|err| ApiError::bad_request(err.to_string()))?;
        change.diff = diff.map(|mut diff| {
            mask_addresses(&state.redactor, &mut diff);
            diff
        });
    }
    match state.store.ingest(changes, now).await {
        Ok(outcome) => Ok((StatusCode::ACCEPTED, Json(outcome))),
        Err(IngestError::Invalid(message)) => Err(ApiError::bad_request(message)),
        Err(IngestError::Database(err)) => Err(anyhow::Error::from(err).into()),
    }
}

/// Masks credentials in each operation's path: an address can carry a
/// `for_each` key, which can be anything.
fn mask_addresses(redactor: &tidemark_core::Redactor, diff: &mut serde_json::Value) {
    let operations = diff.as_array_mut().into_iter().flatten();
    for path in operations.filter_map(|op| op.get_mut("path")) {
        if let Some(text) = path.as_str()
            && let std::borrow::Cow::Owned(masked) = redactor.redact_str(text)
        {
            *path = serde_json::Value::String(masked);
        }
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
    async fn secret_named_resources_keep_their_action_and_tokens_in_addresses_are_masked() {
        let state = state().await;
        let plan = json!({"resource_changes": [
            {"address": "aws_secretsmanager_secret.db", "change": {"actions": ["create"]}},
            {"address": "random_password.db", "change": {"actions": ["update"]}},
            {
                "address": "aws_ssm_parameter.p[\"ghp_abcdefghijklmnopqrstuvwxyz0123456789\"]",
                "change": {"actions": ["delete", "create"]}
            }
        ]});
        let query = "?workspace=prod&user=ama";
        let (status, body) =
            send_intake(state.clone(), apply(query, &plan, Some("tf-token"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let request = Request::get("/v1/changes?since=1h&source=terraform")
            .body(Body::empty())
            .unwrap();
        let (_, body) = send(state, request).await;
        assert_eq!(
            body["changes"][0]["diff"],
            json!([
                {"op": "add", "path": "/aws_secretsmanager_secret.db", "value": "created"},
                {"op": "replace", "path": "/random_password.db", "value": "updated"},
                {"op": "replace", "path": "/aws_ssm_parameter.p[\"[redacted]\"]", "value": "replaced"}
            ]),
            "{body}"
        );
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
    async fn a_ci_jobs_token_posts_for_its_own_accounts_only() {
        let mut state = AppState::new(memory_store().await, None);
        let text = format!(
            "terraform:\n  - name: payments-ci\n    token_sha256: {}\n    \
             aws_accounts: ['111122223333']\n    gitlab_paths: [payments]\n",
            crate::auth::token_hash("pay-ci-token")
        );
        state.senders = Some(std::sync::Arc::new(
            crate::senders::Senders::parse(&text).unwrap(),
        ));
        let token = Some("pay-ci-token");
        let ours = "?aws_account=111122223333&workspace=prod";
        let (status, body) = send_intake(state.clone(), apply(ours, &plan_json(), token)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");

        for query in ["?aws_account=444455556666", ""] {
            let (status, body) =
                send_intake(state.clone(), apply(query, &plan_json(), token)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{query}");
            assert_eq!(
                body["error"],
                "payments-ci posts for AWS accounts 111122223333 only; set aws_account to one \
                 of them"
            );
        }
        let (status, _) =
            send_intake(state.clone(), apply(ours, &plan_json(), Some("tf-token"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Its pipeline joins only from a project under its gitlab_paths.
        for (workspace, project, kept) in [
            ("one", "payments/infra", true),
            ("two", "search/infra", false),
        ] {
            let query = format!(
                "?aws_account=111122223333&workspace={workspace}\
                 &pipeline_url=https://gitlab.example.com/{project}/-/pipelines/77"
            );
            let (status, body) =
                send_intake(state.clone(), apply(&query, &plan_json(), token)).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let raw_ref = format!("terraform:111122223333/{workspace}/2026-12-30T11:58:02Z");
            let stored = stored_by_ref(&state.store, &raw_ref).await;
            let wanted = format!("gitlab-pipeline:gitlab.example.com/{project}/77");
            assert_eq!(stored.revisions.contains(&wanted), kept, "{project}");
            assert_eq!(stored.links.is_empty(), !kept, "{project}");
        }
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
            "gitlab:gitlab.example.com:8443/shop/payments/pipeline/9113/success",
        )
        .await;
        let rollout = stored_by_ref(&state.store, "k8s:prod/Deployment/shop/payments/9").await;
        assert_eq!(terraform.change_set_id, pipeline.change_set_id);
        assert_eq!(terraform.change_set_id, rollout.change_set_id);
        assert_eq!(terraform.actor, "unknown");
    }
}
