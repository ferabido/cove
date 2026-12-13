-- Organizations (E05.10) and repository transfers (E05.13): the owners of repositories besides users, and
-- moving a repository from one owner to another. Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- # The owner model
--
-- An organization is a row of `users` with `kind = 'organization'`, as in Gitea (`user.type`). Users and
-- organizations share one namespace: `users_lower_name` (0002) keeps a lowercase name unique over both
-- kinds, so a name can never belong to a user and an organization at once, whatever the order or timing
-- of the attempts. `repositories.owner_id`, `repository_redirects.owner_id` and every other owner
-- reference keep pointing at `users`. An organization has no e-mail address, no password and is never an
-- administrator or an actor: the user queries of `cove_store::users` read `kind = 'user'` only.
ALTER TABLE users ADD COLUMN kind TEXT NOT NULL DEFAULT 'user' CHECK (kind IN ('user', 'organization'));
-- Who sees the owner (Gitea's `visibility`): `public` everyone, `limited` signed-in users, `private` its
-- members only. Users keep `public` until user profiles get the setting. The repositories of an owner
-- nobody may see are hidden with it (`cove_core::repos::access`).
ALTER TABLE users ADD COLUMN visibility TEXT NOT NULL DEFAULT 'public'
    CHECK (visibility IN ('public', 'limited', 'private'));
-- Empty when not given; organizations only so far (user profiles may use them later).
ALTER TABLE users ADD COLUMN description TEXT NOT NULL DEFAULT '';
ALTER TABLE users ADD COLUMN website TEXT NOT NULL DEFAULT '';

-- E-mail addresses stay unique among users; organizations store an empty one.
DROP INDEX users_lower_email;
CREATE UNIQUE INDEX users_lower_email ON users (lower_email) WHERE kind = 'user';

-- Lists and searches of one kind, by name and by time (keyset pagination on `(key, id)`).
CREATE INDEX users_kind_name ON users (kind, lower_name);
CREATE INDEX users_kind_updated ON users (kind, updated_at, id);
CREATE INDEX users_kind_created ON users (kind, created_at, id);

-- The owners of an organization: they administer it and every repository it owns. The creator is the
-- first. E05.11 (teams) turns this table into the organization's owners team; until then it is the whole
-- membership of an organization (an owner is a member).
CREATE TABLE organization_owners (
    organization_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    user_id         INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- Unix milliseconds, UTC.
    created_at      INTEGER NOT NULL,
    PRIMARY KEY (organization_id, user_id)
);

-- The foreign key `user_id`, and the organizations of a user.
CREATE INDEX organization_owners_user ON organization_owners (user_id, organization_id);

-- Old names of renamed owners (organizations for now). Ported from Gitea (MIT), models/user/redirect.go
-- (`user_redirect`), see THIRD-PARTY-NOTICES.md. `owner/name` with an old owner name leads to the
-- repository `name` of the renamed owner (and through its repository redirects). A name is taken back as
-- soon as a user or an organization gets it: the service deletes the row first. A real owner always wins.
CREATE TABLE owner_redirects (
    id         INTEGER NOT NULL PRIMARY KEY,
    -- The old name in lowercase.
    lower_name TEXT    NOT NULL,
    owner_id   INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- Unix milliseconds, UTC: when the name was left.
    created_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX owner_redirects_lower_name ON owner_redirects (lower_name);
-- The foreign key `owner_id`.
CREATE INDEX owner_redirects_owner ON owner_redirects (owner_id);

-- Pending transfers of repositories to a new owner, who has to accept (Gitea's `repo_transfer`). At most
-- one per repository (the primary key). Accepting, declining or cancelling deletes the row; so does
-- deleting the repository, the user who started it or the recipient.
CREATE TABLE repository_transfers (
    repository_id INTEGER NOT NULL PRIMARY KEY REFERENCES repositories (id) ON DELETE CASCADE,
    -- The user who started it.
    doer_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- The new owner: a user or an organization.
    recipient_id  INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- Unix milliseconds, UTC.
    created_at    INTEGER NOT NULL
);

-- The foreign keys; the recipient's index also serves the list of incoming transfers.
CREATE INDEX repository_transfers_doer ON repository_transfers (doer_id);
CREATE INDEX repository_transfers_recipient ON repository_transfers (recipient_id, created_at, repository_id);
