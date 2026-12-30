# Slice 6a: OIDC sign-in, team scopes and the read audit log

Until now the read API had no sign-in, so the server only listened on
loopback. This slice adds OIDC sign-in, limits what each user sees to their
teams' clusters, namespaces, AWS accounts and GitLab paths, and records every
signed-in read. Per-source retention and the Sources screen follow in 6b.

## Decisions

- **Two modes.** Without OIDC settings, nothing changes: loopback only, no
  sign-in, the Host guard on. With `--oidc-issuer`, `--oidc-client-id`,
  `--oidc-client-secret`, `--public-url` and `--teams-file`, every read needs
  a session, and the server may listen on any address. `--demo` can't be
  combined with OIDC.
- **Sign-in.** Authorization code flow with PKCE, a nonce and a state, using
  `openidconnect` with our own reqwest client. Login attempts wait in a
  `logins` table for 10 minutes. The callback checks the ID token and creates a
  session that lasts 12 hours. The cookie is `HttpOnly`, `SameSite=Lax`, and
  `Secure` when the public URL is HTTPS. The public URL must be HTTPS unless
  it's a loopback address. Only a SHA-256 of the session token is stored.
- **Groups.** Read from the ID token's `groups` claim, or from userinfo when the
  ID token has none. `--oidc-scopes` defaults to `openid,email,profile`; Okta
  and Dex need `groups` added.
- **Teams file.** YAML that maps OIDC groups to scopes. `admins` lists groups
  that see everything. A team can name clusters (whole, or some namespaces),
  AWS accounts, and GitLab paths (a group covers its projects). A change is
  visible when any of the user's teams covers it. A user in no team sees
  nothing and is told so. The file is read at startup, and a bad file stops
  the server.
- **Enforcement.** The scope becomes part of the SQL for `/v1/changes`.
  `/v1/changes/{id}` answers 404 for a change outside the scope. `/v1/gaps`
  only lists clusters the user's teams name. A namespace-limited team doesn't
  see cluster-wide objects.
- **UI.** Without a session, the UI's pages redirect to sign-in. Static assets
  hold no data and stay open. `GET /v1/me` names the user and their teams, and
  the header shows it with a sign-out button.
- **Audit log.** Every signed-in request under `/v1` writes the time, user,
  path with query, and status to `read_audit`. Admins read it at
  `GET /v1/audit`. It expires with the change retention. Loopback mode has no
  users, so nothing is recorded there.

## Tasks

1. Migration `0008_sign_in.sql`: `logins`, `sessions` and `read_audit`.
2. `teams.rs`: parse and check the file, resolve groups to a `Scope`, and turn
   the scope into SQL and a per-change check.
3. `auth.rs`: OIDC discovery, `/auth/login`, `/auth/callback`,
   `/auth/logout`, and the reader middleware that replaces the Host guard
   when OIDC is on.
4. API: apply the scope in changes and gaps; add `/v1/me` and `/v1/audit`.
5. Flags and the listen check in `main.rs`.
6. Web: signed-in name, no-team message, sign-out.
7. Docs: design doc, README, CHANGELOG, roadmap, and an example teams file.
