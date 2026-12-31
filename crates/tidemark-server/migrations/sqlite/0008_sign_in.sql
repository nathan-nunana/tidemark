-- Sign-ins waiting for the identity provider to send the user back. Each row
-- lives at most 10 minutes.
CREATE TABLE logins (
    state         TEXT   PRIMARY KEY,
    nonce         TEXT   NOT NULL,
    pkce_verifier TEXT   NOT NULL,
    created_at    BIGINT NOT NULL
);

-- token_hash is the hex SHA-256 of the session cookie. The cookie's token is
-- never stored. groups is a JSON array of the user's OIDC groups.
CREATE TABLE sessions (
    token_hash TEXT   PRIMARY KEY,
    subject    TEXT   NOT NULL,
    name       TEXT   NOT NULL,
    groups     TEXT   NOT NULL,
    expires_at BIGINT NOT NULL
);

-- Every signed-in request to the API.
CREATE TABLE read_audit (
    at     BIGINT  NOT NULL,
    reader TEXT    NOT NULL,
    path   TEXT    NOT NULL,
    status INTEGER NOT NULL
);

CREATE INDEX read_audit_at ON read_audit (at);
