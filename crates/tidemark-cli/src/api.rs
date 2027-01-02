//! The Tidemark server's REST API, as `tm` reads it.

use std::time::Duration;

use serde_json::Value;

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
    /// The MCP tool these reads serve, and an id for one call of it, sent
    /// so the server's audit log can show what an agent asked.
    tags: Option<(&'static str, String)>,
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
        let url = reqwest::Url::parse(&base)
            .map_err(|err| anyhow::anyhow!("the server URL {base} is not a URL: {err}"))?;
        match url.scheme() {
            "https" => {}
            // The token would cross the network in the clear.
            "http" => anyhow::ensure!(
                loopback(&url),
                "the server URL must use https://, unless the server is on this machine"
            ),
            _ => anyhow::bail!("the server URL must start with https://"),
        }
        // A redirect could send the token somewhere else, or over plain HTTP.
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            http,
            base,
            token,
            tags: None,
        })
    }

    /// This API, with its reads tagged as one call of `tool`.
    pub fn for_call(&self, tool: &'static str) -> Self {
        use std::hash::{BuildHasher, Hasher};
        // RandomState is seeded per instance, which is enough to tell calls
        // apart; the id is not a secret.
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        );
        Self {
            tags: Some((tool, format!("{:016x}", hasher.finish()))),
            ..self.clone()
        }
    }

    /// `GET <path>` with `query`, as JSON. An error says what the server
    /// answered, in words an agent can act on.
    pub async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value, String> {
        self.send(self.http.get(format!("{}{path}", self.base)).query(query))
            .await
    }

    /// `POST <path>` with a JSON body, answered as `get` is.
    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.send(self.http.post(format!("{}{path}", self.base)).json(body))
            .await
    }

    async fn send(&self, mut request: reqwest::RequestBuilder) -> Result<Value, String> {
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        if let Some((tool, call)) = &self.tags {
            request = request
                .header("tidemark-tool", *tool)
                .header("tidemark-call", call);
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

fn loopback(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::Api;

    #[test]
    fn plain_http_is_for_this_machine_only() {
        for ok in [
            "https://tidemark.example.com/",
            "http://localhost:7800",
            "http://127.0.0.1:7800",
            "http://[::1]:7800",
        ] {
            assert!(Api::new(ok, Some("t".into())).is_ok(), "{ok}");
        }
        for refused in [
            "http://tidemark.example.com",
            "http://10.0.0.5:7800",
            "http://localhost.example.com",
            "ftp://tidemark.example.com",
            "tidemark.example.com",
        ] {
            assert!(Api::new(refused, Some("t".into())).is_err(), "{refused}");
        }
    }
}
