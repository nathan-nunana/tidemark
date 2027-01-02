//! OIDC sign-in, sessions, and the reader every API read runs as.
//!
//! Without OIDC the server only listens on loopback and every read is
//! `Reader::Local`. With OIDC, reads need a session cookie, each reader sees
//! only what their teams cover, and every request under `/v1` is recorded in
//! the read audit log.

use std::{fmt, future::Future, pin::Pin};

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use openidconnect::{
    AccessTokenHash, AdditionalClaims, AuthorizationCode, ClientId, ClientSecret, CsrfToken,
    EndpointMaybeSet, EndpointNotSet, EndpointSet, HttpRequest, HttpResponse, IdToken, IssuerUrl,
    Nonce, OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl,
    Scope as OidcScope, TokenResponse, TokenUrl, UserInfoClaims, UserInfoUrl,
    core::{
        CoreAuthenticationFlow, CoreClient, CoreGenderClaim, CoreJsonWebKeySet,
        CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm, CoreProviderMetadata,
    },
    http,
    url::{self, Url},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

use crate::{
    api::ApiError,
    app::AppState,
    store::{AgentRead, Read, Session},
    teams::{Access, Scope, Teams},
};

/// How long a session lasts. There is no refresh: users sign in again.
const SESSION_LIFETIME: Duration = Duration::hours(12);
/// How long a session may go unused before it ends. A session keeps the
/// groups its user had at sign-in, so this is how soon leaving a group takes
/// effect for someone who has stopped using Tidemark.
pub const SESSION_IDLE: Duration = Duration::hours(1);
/// How long a sign-in may wait for the identity provider.
const LOGIN_LIFETIME: Duration = Duration::minutes(10);

/// A sign-in that is waiting for the identity provider's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Login {
    state: String,
    nonce: String,
    pkce_verifier: String,
}

impl Login {
    /// The login cookie's value. Each part is base64url, which has no `.`.
    fn to_cookie(&self) -> String {
        format!("{}.{}.{}", self.state, self.nonce, self.pkce_verifier)
    }

    /// Not signed: anyone can get a valid value from `/auth/login`. What
    /// keeps a value planted by someone else out is the `__Host-` prefix of
    /// `Oidc::login_cookie` over HTTPS.
    fn from_cookie(value: &str) -> Option<Self> {
        let mut parts = value.split('.');
        let login = Self {
            state: parts.next()?.to_owned(),
            nonce: parts.next()?.to_owned(),
            pkce_verifier: parts.next()?.to_owned(),
        };
        let filled =
            !(login.state.is_empty() || login.nonce.is_empty() || login.pkce_verifier.is_empty());
        (parts.next().is_none() && filled).then_some(login)
    }
}

type Client = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

/// The `groups` claim, from the ID token or from userinfo.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Groups {
    #[serde(default)]
    groups: Option<Vec<String>>,
}

impl AdditionalClaims for Groups {}

type GroupsIdToken =
    IdToken<Groups, CoreGenderClaim, CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm>;

/// Settings for signing in, from the command line.
pub struct OidcSettings {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub public_url: Url,
    pub scopes: Vec<String>,
    pub teams: Teams,
}

// Written by hand so the client secret never reaches a log line.
impl fmt::Debug for OidcSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcSettings")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("client_secret", &"***")
            .field("public_url", &self.public_url)
            .field("scopes", &self.scopes)
            .field("teams", &self.teams)
            .finish()
    }
}

/// Sign-in through one OIDC provider.
#[derive(Debug)]
pub struct Oidc {
    client: Client,
    /// Kept to rebuild `client` with the provider's current keys.
    metadata: CoreProviderMetadata,
    client_secret: ClientSecret,
    redirect: RedirectUrl,
    http: reqwest::Client,
    scopes: Vec<String>,
    pub teams: Teams,
    /// HTTPS public URLs get a `Secure` cookie with the `__Host-` prefix.
    secure: bool,
    /// The public URL's origin, such as `https://tidemark.example.com`, which
    /// a browser's own form posts carry in `Origin`.
    origin: String,
    /// Where people open Tidemark, which Slack posts link to.
    pub public_url: Url,
}

/// Who a read runs as.
#[derive(Debug, Clone)]
pub enum Reader {
    /// Loopback without OIDC: the person at the machine, who sees everything.
    Local,
    User {
        name: String,
        /// The OIDC subject of a signed-in person; agents have none.
        subject: Option<String>,
        access: Access,
        /// Signed in with an agent token from the teams file, not a session.
        agent: bool,
    },
}

impl Reader {
    pub fn scope(&self) -> &Scope {
        match self {
            Self::Local => &Scope::All,
            Self::User { access, .. } => &access.scope,
        }
    }

    pub fn is_admin(&self) -> bool {
        match self {
            Self::Local => true,
            Self::User { access, .. } => access.admin,
        }
    }
    /// Whether they may record what caused an alert and how it was resolved.
    pub fn may_record(&self) -> bool {
        match self {
            Self::Local => true,
            Self::User { access, .. } => access.record,
        }
    }

    /// Who a finding is recorded as: the reader's name, or `unknown` at the
    /// machine itself, where nobody signed in.
    pub fn name(&self) -> &str {
        match self {
            Self::Local => "unknown",
            Self::User { name, .. } => name,
        }
    }
}

impl Oidc {
    /// Reads the provider's discovery document.
    pub async fn discover(settings: OidcSettings) -> anyhow::Result<Self> {
        check_public_url(&settings.public_url)?;
        let http = reqwest::Client::builder()
            // Following redirects would let a provider point Tidemark anywhere.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(10))
            .build()?;
        let issuer = IssuerUrl::new(settings.issuer.clone())
            .with_context(|| format!("--oidc-issuer {} is not a URL", settings.issuer))?;
        // Over plain HTTP, anyone on the path could serve their own keys and
        // sign anyone in.
        anyhow::ensure!(
            https_or_loopback(issuer.url()),
            "--oidc-issuer {} must use https, unless it is a loopback address",
            settings.issuer
        );
        let metadata = CoreProviderMetadata::discover_async(issuer, &http_client(&http))
            .await
            .map_err(|err| anyhow::anyhow!("{err}"))
            .with_context(|| format!("could not read OIDC discovery from {}", settings.issuer))?;
        Self::new(metadata, settings, http)
    }

    fn new(
        metadata: CoreProviderMetadata,
        settings: OidcSettings,
        http: reqwest::Client,
    ) -> anyhow::Result<Self> {
        // The discovery document names these, and an HTTPS issuer can still
        // name HTTP ones: the client secret goes to the token endpoint, and
        // the key set decides which tokens are believed.
        let endpoints = [
            (
                "authorization endpoint",
                Some(metadata.authorization_endpoint().url()),
            ),
            (
                "token endpoint",
                metadata.token_endpoint().map(TokenUrl::url),
            ),
            ("key set", Some(metadata.jwks_uri().url())),
            (
                "userinfo endpoint",
                metadata.userinfo_endpoint().map(UserInfoUrl::url),
            ),
        ];
        for (what, url) in endpoints {
            if let Some(url) = url {
                anyhow::ensure!(
                    https_or_loopback(url),
                    "the OIDC provider's {what} {url} must use https, unless it is a loopback address"
                );
            }
        }
        let redirect = settings
            .public_url
            .join("auth/callback")
            .context("could not build the callback URL")?;
        let client_secret = ClientSecret::new(settings.client_secret);
        let redirect = RedirectUrl::from_url(redirect);
        let client = CoreClient::from_provider_metadata(
            metadata.clone(),
            ClientId::new(settings.client_id),
            Some(client_secret.clone()),
        )
        .set_redirect_uri(redirect.clone());
        Ok(Self {
            client,
            metadata,
            client_secret,
            redirect,
            http,
            scopes: settings.scopes,
            teams: settings.teams,
            secure: settings.public_url.scheme() == "https",
            origin: settings.public_url.origin().ascii_serialization(),
            public_url: settings.public_url,
        })
    }

    /// The provider's signing keys as they are now. Providers rotate them,
    /// Dex every 6 hours, so the keys discovery read at start stop matching
    /// new ID tokens; each sign-in reads them again.
    async fn current_keys(&self) -> anyhow::Result<CoreJsonWebKeySet> {
        CoreJsonWebKeySet::fetch_async(self.metadata.jwks_uri(), &http_client(&self.http))
            .await
            .map_err(|err| anyhow::anyhow!("{err}"))
            .context("could not read the identity provider's keys")
    }

    /// The client, verifying ID tokens with `keys`.
    fn client_with(&self, keys: CoreJsonWebKeySet) -> Client {
        CoreClient::from_provider_metadata(
            self.metadata.clone().set_jwks(keys),
            self.client.client_id().clone(),
            Some(self.client_secret.clone()),
        )
        .set_redirect_uri(self.redirect.clone())
    }

    /// Holds a sign-in while the identity provider answers, so only the
    /// browser that started it can finish it and starting one writes nothing
    /// to the database. Over HTTPS, `__Host-` stops a sibling subdomain from
    /// planting its own sign-in to sign a victim in as someone else.
    fn login_cookie(&self) -> &'static str {
        if self.secure {
            "__Host-tidemark_login"
        } else {
            "tidemark_login"
        }
    }

    /// Whether a browser sent this POST from Tidemark's own pages: its
    /// `Origin` is the public URL's, or without one, `Sec-Fetch-Site` says
    /// same-origin. A client that sends neither isn't a browser, and can't
    /// carry a user's cookie from another site.
    pub fn posted_from_here(&self, headers: &HeaderMap) -> bool {
        let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
        match (header("origin"), header("sec-fetch-site")) {
            (Some(origin), _) => origin == self.origin,
            (None, Some(site)) => site == "same-origin",
            (None, None) => true,
        }
    }

    /// Whether users reach Tidemark over HTTPS, as the public URL says.
    pub fn https(&self) -> bool {
        self.secure
    }

    fn session_cookie(&self) -> &'static str {
        if self.secure {
            "__Host-tidemark_session"
        } else {
            "tidemark_session"
        }
    }

    fn cookie(&self, name: &str, value: &str, max_age: Duration) -> HeaderValue {
        let secure = if self.secure { "; Secure" } else { "" };
        let cookie = format!(
            "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
            max_age.whole_seconds()
        );
        HeaderValue::from_str(&cookie).expect("cookie values are URL-safe")
    }
}

/// The public URL is where the provider sends users back to. Only HTTPS keeps
/// the session cookie off the network, so plain HTTP is for loopback alone.
/// Whether `url` is HTTPS, or plain HTTP to this machine, where nothing on
/// the network can read or change it.
fn https_or_loopback(url: &Url) -> bool {
    let loopback = match url.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    url.scheme() == "https" || (url.scheme() == "http" && loopback)
}

fn check_public_url(url: &Url) -> anyhow::Result<()> {
    anyhow::ensure!(
        https_or_loopback(url),
        "--public-url {url} must use https, unless it is a loopback address"
    );
    anyhow::ensure!(
        url.path().ends_with('/') && url.query().is_none(),
        "--public-url {url} must end with / and have no query"
    );
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum HttpError {
    #[error(transparent)]
    Reqwest(#[from] reqwest::Error),
    #[error(transparent)]
    Http(#[from] http::Error),
}

type HttpFuture = Pin<Box<dyn Future<Output = Result<HttpResponse, HttpError>> + Send>>;

/// openidconnect's HTTP calls, sent with our reqwest client.
fn http_client(client: &reqwest::Client) -> impl Fn(HttpRequest) -> HttpFuture + use<> {
    let client = client.clone();
    move |request: HttpRequest| -> HttpFuture {
        let client = client.clone();
        Box::pin(async move {
            let response = client.execute(request.try_into()?).await?;
            let mut builder = http::Response::builder().status(response.status());
            for (name, value) in response.headers() {
                builder = builder.header(name, value);
            }
            Ok(builder.body(response.bytes().await?.to_vec())?)
        })
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/auth/logout", post(logout))
}

async fn login(State(state): State<AppState>) -> Result<Response, ApiError> {
    let oidc = oidc(&state)?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let mut request = oidc.client.authorize_url(
        CoreAuthenticationFlow::AuthorizationCode,
        CsrfToken::new_random,
        Nonce::new_random,
    );
    for scope in &oidc.scopes {
        if scope != "openid" {
            request = request.add_scope(OidcScope::new(scope.clone()));
        }
    }
    let (url, csrf, nonce) = request.set_pkce_challenge(challenge).url();
    let login = Login {
        state: csrf.secret().clone(),
        nonce: nonce.secret().clone(),
        pkce_verifier: verifier.secret().clone(),
    };
    let mut response = Redirect::to(url.as_str()).into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        oidc.cookie(oidc.login_cookie(), &login.to_cookie(), LOGIN_LIFETIME),
    );
    Ok(response)
}

#[derive(Debug, Deserialize)]
struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<CallbackParams>,
) -> Result<Response, ApiError> {
    let oidc = oidc(&state)?;
    // Anyone can link here with any error text, so the page shows a fixed
    // message and only the log has the provider's words.
    if let Some(error) = params.error {
        let detail = params.error_description.unwrap_or_default();
        tracing::warn!(error, detail, "the identity provider refused a sign-in");
        return Ok(sign_in_failed(
            "The identity provider refused it. Tidemark's log has its reason.",
        ));
    }
    let (Some(code), Some(login_state)) = (params.code, params.state) else {
        return Ok(sign_in_failed("The identity provider sent no code."));
    };
    // The cookie lapses after LOGIN_LIFETIME and is cleared once used.
    let Some(login) = cookie(&headers, oidc.login_cookie()).and_then(Login::from_cookie) else {
        return Ok(sign_in_failed(
            "This sign-in took too long or was already used.",
        ));
    };
    // Only the browser that started this sign-in may finish it.
    if login.state != login_state {
        return Ok(sign_in_failed(
            "This sign-in was started in another browser.",
        ));
    }
    let session = match finish(oidc, code, login).await {
        Ok(session) => session,
        Err(err) => {
            tracing::warn!(error = format!("{err:#}"), "sign-in failed");
            return Ok(sign_in_failed(
                "Tidemark could not check the identity provider's answer.",
            ));
        }
    };
    tracing::info!(user = session.name, "signed in");

    let token = CsrfToken::new_random_len(32);
    let now = OffsetDateTime::now_utc();
    state
        .store
        .create_session(
            &token_hash(token.secret()),
            &session,
            now,
            now + SESSION_LIFETIME,
        )
        .await?;
    let mut response = Redirect::to("/").into_response();
    let cookies = response.headers_mut();
    cookies.append(
        header::SET_COOKIE,
        oidc.cookie(oidc.session_cookie(), token.secret(), SESSION_LIFETIME),
    );
    cookies.append(
        header::SET_COOKIE,
        oidc.cookie(oidc.login_cookie(), "", Duration::ZERO),
    );
    Ok(response)
}

/// Swaps the code for tokens, checks the ID token, and reads who signed in.
async fn finish(oidc: &Oidc, code: String, login: Login) -> anyhow::Result<Session> {
    let http = http_client(&oidc.http);
    let client = oidc.client_with(oidc.current_keys().await?);
    let tokens = client
        .exchange_code(AuthorizationCode::new(code))?
        .set_pkce_verifier(PkceCodeVerifier::new(login.pkce_verifier))
        .request_async(&http)
        .await
        .map_err(|err| anyhow::anyhow!("{err}"))
        .context("the token request failed")?;
    let raw = tokens
        .id_token()
        .context("the identity provider sent no ID token")?
        .to_string();
    let id_token: GroupsIdToken = raw.parse().context("the ID token is malformed")?;
    let verifier = client.id_token_verifier();
    let claims = id_token
        .claims(&verifier, &Nonce::new(login.nonce))
        .context("the ID token did not verify")?;
    if let Some(expected) = claims.access_token_hash() {
        let actual = AccessTokenHash::from_token(
            tokens.access_token(),
            id_token.signing_alg()?,
            id_token.signing_key(&verifier)?,
        )?;
        anyhow::ensure!(
            actual == *expected,
            "the access token does not match the ID token"
        );
    }

    let groups = if let Some(groups) = &claims.additional_claims().groups {
        groups.clone()
    } else {
        let info: UserInfoClaims<Groups, CoreGenderClaim> = client
            .user_info(
                tokens.access_token().clone(),
                Some(claims.subject().clone()),
            )?
            .request_async(&http)
            .await
            .map_err(|err| anyhow::anyhow!("{err}"))
            .context("the userinfo request failed")?;
        info.additional_claims().groups.clone().unwrap_or_default()
    };
    let subject = claims.subject().to_string();
    let email = claims
        .email()
        .filter(|_| claims.email_verified() == Some(true));
    let name = person_name(
        email.map(|email| email.as_str()),
        claims.preferred_username().map(|name| name.as_str()),
        &subject,
    );
    Ok(Session {
        subject,
        name,
        groups,
    })
}

/// What a signed-in person is called in the audit log: their verified
/// email, else their username, else their subject. A name that would read as
/// an agent's is marked as a person's. The audit log also keeps the subject,
/// which the provider assigns and the person can't change.
fn person_name(verified_email: Option<&str>, username: Option<&str>, subject: &str) -> String {
    let name = verified_email
        .or(username)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(subject);
    if name.starts_with("agent:") {
        format!("user:{name}")
    } else {
        name.to_owned()
    }
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let oidc = oidc(&state)?;
    if !oidc.posted_from_here(&headers) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "sign out from Tidemark's own page",
        ));
    }
    if let Some(token) = cookie(&headers, oidc.session_cookie()) {
        state.store.delete_session(&token_hash(token)).await?;
    }
    let mut response = Html(
        "<!doctype html><title>Signed out</title>\
         <p>You are signed out of Tidemark. <a href=\"/auth/login\">Sign in again</a></p>",
    )
    .into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        oidc.cookie(oidc.session_cookie(), "", Duration::ZERO),
    );
    Ok(response)
}

fn sign_in_failed(reason: &str) -> Response {
    let reason = reason.replace('&', "&amp;").replace('<', "&lt;");
    (
        StatusCode::BAD_REQUEST,
        Html(format!(
            "<!doctype html><title>Sign-in failed</title>\
             <p>Sign-in failed. {reason} <a href=\"/auth/login\">Try again</a></p>"
        )),
    )
        .into_response()
}

fn oidc(state: &AppState) -> Result<&Oidc, ApiError> {
    state
        .oidc
        .as_deref()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "sign-in is not set up"))
}

/// The signed-in reader for a request, if its session cookie is valid.
pub async fn signed_in(state: &AppState, headers: &HeaderMap) -> anyhow::Result<Option<Reader>> {
    let Some(oidc) = state.oidc.as_deref() else {
        return Ok(Some(Reader::Local));
    };
    // An agent sends its token as a bearer token, and has no session.
    if let Some(token) = bearer(headers) {
        return Ok(oidc
            .teams
            .agent(&token_hash(token))
            .map(|(name, access)| Reader::User {
                name,
                subject: None,
                access,
                agent: true,
            }));
    }
    let Some(token) = cookie(headers, oidc.session_cookie()) else {
        return Ok(None);
    };
    let now = OffsetDateTime::now_utc();
    let session = state
        .store
        .session(&token_hash(token), now, now - SESSION_IDLE)
        .await?;
    Ok(session.map(|session| Reader::User {
        access: oidc.teams.access(&session.groups),
        name: session.name,
        subject: Some(session.subject),
        agent: false,
    }))
}

/// Runs a read as its reader. Without OIDC this is the loopback Host guard;
/// with it, a session is required and the request goes in the audit log.
/// A read that can't be recorded is not answered.
pub async fn require_reader(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if state.oidc.is_none() {
        request.extensions_mut().insert(Reader::Local);
        return crate::api::loopback_host_only(request, next).await;
    }
    let Some(reader) = signed_in(&state, request.headers()).await? else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "sign in at /auth/login to read changes",
        ));
    };
    let Reader::User {
        name,
        subject,
        agent,
        ..
    } = &reader
    else {
        unreachable!("OIDC readers are users");
    };
    let (read_by, subject) = (name.clone(), subject.clone());
    let tags = agent.then(|| ToolTags::of(request.headers()));
    let path = request
        .uri()
        .path_and_query()
        .map_or_else(|| request.uri().path().to_owned(), ToString::to_string);
    request.extensions_mut().insert(reader);
    let mut response = next.run(request).await;
    let read = Read {
        at: OffsetDateTime::now_utc(),
        reader: read_by,
        subject,
        path,
        status: response.status().as_u16(),
    };
    // What an agent got back is kept with the read, for the Ask an agent
    // screen. Answers are already scoped and redacted.
    let agent_read = match tags {
        Some(tags) => {
            let (parts, body) = response.into_parts();
            let bytes = axum::body::to_bytes(body, usize::MAX)
                .await
                .map_err(|err| anyhow::anyhow!("could not read an answer: {err}"))?;
            let answer = (bytes.len() <= ANSWER_LIMIT)
                .then(|| String::from_utf8(bytes.to_vec()).ok())
                .flatten();
            let agent_read = AgentRead {
                tool: tags.tool,
                call: tags.call,
                answer,
                answer_bytes: bytes.len(),
            };
            response = Response::from_parts(parts, axum::body::Body::from(bytes));
            Some(agent_read)
        }
        None => None,
    };
    if let Err(err) = state.store.record_read(&read, agent_read.as_ref()).await {
        tracing::error!(
            error = format!("{err:#}"),
            reader = read.reader,
            path = read.path,
            "could not record a read in the audit log, so it was not answered"
        );
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Tidemark could not record this read in its audit log; try again later",
        ));
    }
    Ok(response)
}

/// Logs every request `listener` answers with 401 or 403, so failed
/// sign-ins and wrong tokens can be seen and alerted on. Refusals are logged
/// rather than stored: anyone can send them, so storing them would let a
/// stranger fill the database. The path is logged without its query, and a
/// bearer token only as the start of its SHA-256, which is enough to match
/// it against the teams or senders file and too little to use.
pub async fn log_refusal(listener: &'static str, request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let token = bearer(request.headers()).map(|token| token_hash(token)[..12].to_owned());
    let response = next.run(request).await;
    let status = response.status();
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        tracing::warn!(
            listener,
            status = status.as_u16(),
            %method,
            path,
            token_sha256_prefix = token.as_deref(),
            "refused a request"
        );
    }
    response
}

/// Answers larger than this are counted but not kept.
pub const ANSWER_LIMIT: usize = 128 * 1024;

/// What `tm mcp` says about a read: the MCP tool it serves, and the tool
/// call that groups the reads one tool makes. Values that aren't plain
/// names are ignored.
struct ToolTags {
    tool: Option<String>,
    call: Option<String>,
}

impl ToolTags {
    fn of(headers: &HeaderMap) -> Self {
        let tag = |name: &str, allowed: fn(char) -> bool| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .filter(|value| (1..=64).contains(&value.len()) && value.chars().all(allowed))
                .map(str::to_owned)
        };
        Self {
            tool: tag("tidemark-tool", |c| c.is_ascii_lowercase() || c == '_'),
            call: tag("tidemark-call", |c| c.is_ascii_alphanumeric() || c == '-'),
        }
    }
}

/// What `GET /v1/me` says about the reader.
#[derive(Debug, Serialize)]
pub struct Me {
    signed_in: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    admin: bool,
    teams: Vec<String>,
}

impl From<&Reader> for Me {
    fn from(reader: &Reader) -> Self {
        match reader {
            Reader::Local => Self {
                signed_in: false,
                name: None,
                admin: true,
                teams: Vec::new(),
            },
            Reader::User { name, access, .. } => Self {
                signed_in: true,
                name: Some(name.clone()),
                admin: access.admin,
                teams: access.teams.clone(),
            },
        }
    }
}

pub async fn me(axum::Extension(reader): axum::Extension<Reader>) -> Json<Me> {
    Json(Me::from(&reader))
}

fn cookie<'h>(headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| {
            let (key, value) = pair.trim().split_once('=')?;
            (key == name && !value.is_empty()).then_some(value)
        })
}

/// The token in `Authorization: Bearer <token>`, if there is one.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

/// Sessions are stored by this hash, so the database never holds a token
/// that would sign anyone in.
pub(crate) fn token_hash(token: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(token.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use openidconnect::{
        AuthUrl, JsonWebKeySetUrl, ResponseTypes, core::CoreResponseType,
        core::CoreSubjectIdentifierType,
    };

    use std::sync::Arc;

    use super::*;

    /// An `Oidc` built from fixed metadata, for tests that never reach the
    /// provider.
    const CLIENT_SECRET: &str = "oidc-client-secret-7f3a";

    #[tokio::test]
    async fn debug_output_names_no_secret() {
        let mut state = AppState::new(crate::store::tests::memory_store().await, None);
        state.ingest_token = Some("ingest-token-7f3a".into());
        state.alert_token = Some("alert-token-7f3a".into());
        state.terraform_token = Some("terraform-token-7f3a".into());
        state.gitlab_secret = Some("gitlab-secret-7f3a".into());
        state.github_secret = Some("github-secret-7f3a".into());
        state.pagerduty_secret = Some("pagerduty-secret-7f3a".into());
        state.oidc = Some(Arc::new(offline(Teams::default(), "https://tm.test")));
        let printed = format!("{state:?}");
        assert!(!printed.contains("7f3a"), "{printed}");
        assert!(
            printed.contains(r#"ingest_token: Some("***")"#),
            "{printed}"
        );

        let settings = OidcSettings {
            issuer: "https://idp.test".into(),
            client_id: "tidemark".into(),
            client_secret: CLIENT_SECRET.into(),
            public_url: Url::parse("https://tm.test").unwrap(),
            scopes: Vec::new(),
            teams: Teams::default(),
        };
        let printed = format!("{settings:?}");
        assert!(!printed.contains("7f3a"), "{printed}");
    }

    fn provider(auth: &str, keys: &str, token: &str) -> CoreProviderMetadata {
        CoreProviderMetadata::new(
            IssuerUrl::new("https://idp.test".into()).unwrap(),
            AuthUrl::new(auth.into()).unwrap(),
            JsonWebKeySetUrl::new(keys.into()).unwrap(),
            vec![ResponseTypes::new(vec![CoreResponseType::Code])],
            vec![CoreSubjectIdentifierType::Public],
            vec![CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256],
            openidconnect::EmptyAdditionalProviderMetadata {},
        )
        .set_token_endpoint(Some(TokenUrl::new(token.into()).unwrap()))
    }

    fn settings_for(issuer: &str) -> OidcSettings {
        OidcSettings {
            issuer: issuer.into(),
            client_id: "tidemark".into(),
            client_secret: CLIENT_SECRET.into(),
            public_url: Url::parse("https://tm.test/").unwrap(),
            scopes: vec!["openid".into()],
            teams: Teams::default(),
        }
    }

    #[tokio::test]
    async fn plain_http_to_the_provider_is_refused_off_loopback() {
        let err = Oidc::discover(settings_for("http://idp.example.com"))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with("--oidc-issuer http://idp.example.com must use https"),
            "{err}"
        );
        // Loopback is allowed: this fails only because nothing listens there.
        let err = Oidc::discover(settings_for("http://127.0.0.1:9"))
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").starts_with("could not read OIDC discovery"),
            "{err:#}"
        );

        let (auth, keys, token) = (
            "https://idp.test/auth",
            "https://idp.test/keys",
            "https://idp.test/token",
        );
        for (metadata, what) in [
            (
                provider("http://idp.test/auth", keys, token),
                "authorization endpoint",
            ),
            (provider(auth, "http://idp.test/keys", token), "key set"),
            (
                provider(auth, keys, "http://idp.test/token"),
                "token endpoint",
            ),
            (
                provider(auth, keys, token).set_userinfo_endpoint(Some(
                    UserInfoUrl::new("http://idp.test/userinfo".into()).unwrap(),
                )),
                "userinfo endpoint",
            ),
        ] {
            let err = Oidc::new(
                metadata,
                settings_for("https://idp.test"),
                reqwest::Client::new(),
            )
            .unwrap_err()
            .to_string();
            assert!(
                err.starts_with(&format!("the OIDC provider's {what} http://")),
                "{err}"
            );
        }
        let local = provider(
            "http://127.0.0.1:5556/auth",
            "http://localhost:5556/keys",
            "http://[::1]:5556/token",
        );
        assert!(
            Oidc::new(
                local,
                settings_for("http://127.0.0.1:5556"),
                reqwest::Client::new()
            )
            .is_ok()
        );
    }

    pub(crate) fn offline(teams: Teams, public_url: &str) -> Oidc {
        let metadata = CoreProviderMetadata::new(
            IssuerUrl::new("https://idp.test".into()).unwrap(),
            AuthUrl::new("https://idp.test/authorize".into()).unwrap(),
            JsonWebKeySetUrl::new("https://idp.test/jwks".into()).unwrap(),
            vec![ResponseTypes::new(vec![CoreResponseType::Code])],
            vec![CoreSubjectIdentifierType::Public],
            vec![CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256],
            openidconnect::EmptyAdditionalProviderMetadata {},
        );
        let settings = OidcSettings {
            issuer: "https://idp.test".into(),
            client_id: "tidemark".into(),
            client_secret: CLIENT_SECRET.into(),
            public_url: Url::parse(public_url).unwrap(),
            scopes: vec!["openid".into(), "email".into(), "groups".into()],
            teams,
        };
        Oidc::new(metadata, settings, reqwest::Client::new()).unwrap()
    }

    #[tokio::test]
    async fn each_sign_in_reads_the_providers_current_keys() {
        use openidconnect::JsonWebKey as _;

        // The provider serves one key, then another, as Dex does when it
        // rotates its keys every 6 hours.
        let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = served.clone();
        let keys = axum::Router::new().route(
            "/keys",
            get(move || {
                let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async move {
                    axum::Json(serde_json::json!({"keys": [{"kty": "RSA", "use": "sig", "alg": "RS256",
                        "kid": format!("key-{n}"), "e": "AQAB",
                        "n": "0vx7agoebGcQSuuPiLJXZptN9nndrQmbXEps2aiAFbWhM78LhWx4cbbfAAtVT86zwu1RK7aPFFxuhDR1L6tSoc_BJECPebWKRXjBZCiFV4n3oknjhMstn64tZ_2W-5JsGY4Hc5n9yBXArwl93lqt7_RN5w6Cf0h4QyQ5v-65YGjQR0_FDW2QvzqY368QQMicAtaSqzs8KJZgnYb9c7d0zgdAZHzu6qMQvRL5hajrn1n91CbOpbISD08qNLyrdkt-bFTWhAI4vMQFh6WeZu0fM4lFd2NcRwr3XPksINHaQ-G_xBniIqbw0Ls1jF44-csFCur-kEgU8awapJzKnqDKgw"}]}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, keys).await.unwrap() });
        let oidc = Oidc::new(
            provider(
                &format!("{base}/auth"),
                &format!("{base}/keys"),
                &format!("{base}/token"),
            ),
            settings_for(&base),
            reqwest::Client::new(),
        )
        .unwrap();

        let key_ids = |keys: CoreJsonWebKeySet| -> Vec<String> {
            keys.keys()
                .iter()
                .filter_map(|key| key.key_id().map(|id| id.as_str().to_owned()))
                .collect()
        };
        assert_eq!(key_ids(oidc.current_keys().await.unwrap()), ["key-0"]);
        assert_eq!(key_ids(oidc.current_keys().await.unwrap()), ["key-1"]);
    }

    /// Signs a user in by writing their session straight to the store, and
    /// returns the cookie header to send.
    pub(crate) async fn session_cookie(state: &AppState, name: &str, groups: &[&str]) -> String {
        let token = CsrfToken::new_random_len(32);
        let now = OffsetDateTime::now_utc();
        let session = Session {
            subject: format!("sub-{name}"),
            name: name.into(),
            groups: groups.iter().map(|&group| group.to_owned()).collect(),
        };
        state
            .store
            .create_session(
                &token_hash(token.secret()),
                &session,
                now,
                now + SESSION_LIFETIME,
            )
            .await
            .unwrap();
        let oidc = state.oidc.as_deref().unwrap();
        format!("{}={}", oidc.session_cookie(), token.secret())
    }

    #[test]
    fn public_url_must_be_https_beyond_loopback() {
        let ok = |url: &str| check_public_url(&Url::parse(url).unwrap()).is_ok();
        assert!(ok("https://tidemark.example.com/"));
        assert!(ok("http://localhost:7800/"));
        assert!(ok("http://127.0.0.1:7800/"));
        assert!(!ok("http://tidemark.example.com/"));
        assert!(!ok("https://tidemark.example.com/app"));
    }

    #[test]
    fn cookies_are_read_by_exact_name() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("other=1; tidemark_session_x=2; tidemark_session=abc"),
        );
        assert_eq!(cookie(&headers, "tidemark_session"), Some("abc"));
        assert_eq!(cookie(&headers, "missing"), None);
    }

    #[test]
    fn https_sessions_use_a_secure_host_cookie() {
        let oidc = offline(Teams::default(), "https://tidemark.example.com/");
        assert_eq!(oidc.session_cookie(), "__Host-tidemark_session");
        assert_eq!(oidc.login_cookie(), "__Host-tidemark_login");
        let cookie = oidc.cookie(oidc.session_cookie(), "t", SESSION_LIFETIME);
        assert_eq!(
            cookie,
            "__Host-tidemark_session=t; Path=/; HttpOnly; SameSite=Lax; Max-Age=43200; Secure"
        );
        let local = offline(Teams::default(), "http://localhost:7800/");
        assert_eq!(local.session_cookie(), "tidemark_session");
    }

    #[test]
    fn a_person_is_named_by_verified_claims_and_never_as_an_agent() {
        assert_eq!(
            person_name(Some("ana@example.com"), Some("ana"), "s1"),
            "ana@example.com"
        );
        // An unverified email never reaches here; the username comes next.
        assert_eq!(person_name(None, Some("ana"), "s1"), "ana");
        assert_eq!(person_name(None, Some(" "), "s1"), "s1");
        assert_eq!(person_name(None, None, "s1"), "s1");
        assert_eq!(
            person_name(None, Some("agent:holmes"), "s1"),
            "user:agent:holmes"
        );
    }

    #[tokio::test]
    async fn the_callback_page_never_shows_text_from_the_link() {
        let mut state = AppState::new(crate::store::tests::memory_store().await, None);
        state.oidc = Some(Arc::new(offline(
            Teams::default(),
            "https://tm.example.com/",
        )));
        let params = CallbackParams {
            code: None,
            state: None,
            error: Some("access_denied hello".into()),
            error_description: Some("Your account is locked, call hello".into()),
        };
        let response = callback(State(state), HeaderMap::new(), Query(params))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(!body.contains("hello"), "{body}");
        assert!(body.contains("refused it"), "{body}");
    }

    #[tokio::test]
    async fn only_tidemarks_own_page_can_sign_a_user_out() {
        let mut state = AppState::new(crate::store::tests::memory_store().await, None);
        state.oidc = Some(Arc::new(offline(
            Teams::default(),
            "https://tm.example.com/",
        )));
        let session = session_cookie(&state, "ana@example.com", &[]).await;
        let headers = |extra: &[(&'static str, &'static str)]| {
            let mut headers = HeaderMap::new();
            headers.insert(header::COOKIE, HeaderValue::from_str(&session).unwrap());
            for &(name, value) in extra {
                headers.insert(name, HeaderValue::from_static(value));
            }
            headers
        };
        let signed_in = |headers| {
            let state = state.clone();
            async move { signed_in(&state, &headers).await.unwrap().is_some() }
        };
        for foreign in [
            &[("origin", "https://evil.example.com")][..],
            &[("origin", "https://tm.example.com.evil.test")],
            &[("origin", "null")],
            &[("sec-fetch-site", "same-site")],
        ] {
            let refused = logout(State(state.clone()), headers(foreign))
                .await
                .unwrap_err();
            assert_eq!(
                refused.into_response().status(),
                StatusCode::FORBIDDEN,
                "{foreign:?}"
            );
            assert!(
                signed_in(headers(&[])).await,
                "{foreign:?} kept the session"
            );
        }
        let response = logout(
            State(state.clone()),
            headers(&[("origin", "https://tm.example.com")]),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!signed_in(headers(&[])).await, "signed out");
    }

    #[test]
    fn session_tokens_are_stored_hashed() {
        let hash = token_hash("abc");
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[tokio::test]
    async fn login_redirects_to_the_provider_with_pkce_and_a_browser_cookie() {
        let mut state = AppState::new(crate::store::tests::memory_store().await, None);
        state.oidc = Some(Arc::new(offline(
            Teams::default(),
            "https://tm.example.com/",
        )));
        let response = login(State(state)).await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = response.headers()[header::LOCATION].to_str().unwrap();
        assert!(
            location.starts_with("https://idp.test/authorize?"),
            "{location}"
        );
        assert!(
            location.contains("code_challenge_method=S256"),
            "{location}"
        );
        assert!(location.contains("scope=openid+email+groups"), "{location}");
        assert!(
            location.contains("redirect_uri=https%3A%2F%2Ftm.example.com%2Fauth%2Fcallback"),
            "{location}"
        );
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        let value = cookie
            .strip_prefix("__Host-tidemark_login=")
            .and_then(|rest| rest.split(';').next())
            .unwrap();
        let login = Login::from_cookie(value).unwrap();
        assert!(
            location.contains(&format!("state={}&", login.state)),
            "{location}"
        );
    }

    #[test]
    fn a_login_cookie_needs_three_filled_parts() {
        let login = Login {
            state: "s".into(),
            nonce: "n".into(),
            pkce_verifier: "v".into(),
        };
        assert_eq!(Login::from_cookie(&login.to_cookie()), Some(login));
        for forged in ["s.n", "s.n.v.x", "s..v", ".n.v", "s.n.", ""] {
            assert_eq!(Login::from_cookie(forged), None, "{forged}");
        }
    }

    #[tokio::test]
    async fn callback_refuses_a_login_cookie_from_another_sign_in() {
        let mut state = AppState::new(crate::store::tests::memory_store().await, None);
        state.oidc = Some(Arc::new(offline(
            Teams::default(),
            "https://tm.example.com/",
        )));
        let params = |state: &str| CallbackParams {
            code: Some("code".into()),
            state: Some(state.into()),
            error: None,
            error_description: None,
        };
        for (cookie, says) in [
            (
                "__Host-tidemark_login=theirs.nonce.verifier",
                "started in another browser",
            ),
            (
                "__Host-tidemark_login=mine.nonce",
                "took too long or was already used",
            ),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::COOKIE, HeaderValue::from_static(cookie));
            let response = callback(State(state.clone()), headers, Query(params("mine")))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body = String::from_utf8(body.to_vec()).unwrap();
            assert!(body.contains(says), "{body}");
        }
    }

    #[tokio::test]
    async fn callback_needs_the_browser_that_started_the_sign_in() {
        let mut state = AppState::new(crate::store::tests::memory_store().await, None);
        state.oidc = Some(Arc::new(offline(
            Teams::default(),
            "https://tm.example.com/",
        )));
        let params = CallbackParams {
            code: Some("code".into()),
            state: Some("state".into()),
            error: None,
            error_description: None,
        };
        let response = callback(State(state), HeaderMap::new(), Query(params))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}
