-- MCP authorization (E03.15): resource indicators (RFC 8707) and clients that register themselves.
-- Forward-only and in the portable subset of docs/dev/database.md.

-- The resource an authorization request, a code and a grant were made for, and the audience of the access
-- tokens issued under a grant (the canonical resource URL, for example `https://git.example.org/mcp`).
-- NULL: no resource was named, the token works at every interface.
ALTER TABLE oauth_authorization_requests ADD COLUMN resource TEXT;
ALTER TABLE oauth_codes ADD COLUMN resource TEXT;
ALTER TABLE oauth_grants ADD COLUMN audience TEXT;
ALTER TABLE access_tokens ADD COLUMN audience TEXT;

-- How an application came to be: `manual` (a user, an organization or the instance registered it),
-- `registered` (dynamic client registration, RFC 7591) or `metadata` (a client ID metadata document: the
-- client id is the document's URL). The last two are owned by the instance, are listed nowhere among the
-- instance's applications and expire when they are not used.
ALTER TABLE oauth_applications ADD COLUMN kind TEXT NOT NULL DEFAULT 'manual'
    CHECK (kind IN ('manual', 'registered', 'metadata'));
-- When the client last took part in a flow (an authorization request or a token request); NULL: never.
ALTER TABLE oauth_applications ADD COLUMN last_used_at INTEGER;
-- A `metadata` application's document is fetched again after this time (unix milliseconds); NULL otherwise.
ALTER TABLE oauth_applications ADD COLUMN refresh_after INTEGER;

CREATE INDEX oauth_applications_kind ON oauth_applications (kind, last_used_at);
