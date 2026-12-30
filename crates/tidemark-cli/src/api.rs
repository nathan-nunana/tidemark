//! The Tidemark server's REST API, as `tm` reads it.

use std::time::Duration;

use serde_json::Value;

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

/// The token stays out of debug output.
impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("base", &self.base)
            .field("token", &self.token.as_ref().map(|_| "***"))
            .finish_non_exhaustive()
    }
}

impl Api {
    pub fn new(base: &str, token: Option<String>) -> anyhow::Result<Self> {
        let base = base.trim().trim_end_matches('/').to_owned();
        anyhow::ensure!(
            base.starts_with("https://") || base.starts_with("http://"),
            "the server URL must start with https:// or http://"
        );
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self { http, base, token })
    }

    /// `GET <path>` with `query`, as JSON. An error says what the server
    /// answered, in words an agent can act on.
    pub async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value, String> {
        let mut request = self.http.get(format!("{}{path}", self.base)).query(query);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let response = request
            .send()
            .await
            .map_err(|err| format!("could not reach Tidemark at {}: {err}", self.base))?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(format!(
                "Tidemark refused the token ({status}). Set TIDEMARK_TOKEN to an agent token \
                 whose SHA-256 is listed under agents in the server's teams file."
            ));
        }
        let body: Value = response
            .json()
            .await
            .map_err(|err| format!("Tidemark answered {status} with no JSON: {err}"))?;
        if status.is_success() {
            Ok(body)
        } else {
            let error = body["error"].as_str().unwrap_or("no reason given");
            Err(format!("Tidemark answered {status}: {error}"))
        }
    }
}
