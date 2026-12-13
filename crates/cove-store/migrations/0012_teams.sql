-- Teams (E05.11) and membership (E05.12) of organizations. Forward-only and in the portable subset of
-- docs/dev/database.md. Modelled on Gitea (MIT): models/organization/team.go, team_user.go, team_repo.go,
-- org_user.go; see THIRD-PARTY-NOTICES.md.
--
-- # The model
--
-- A team belongs to one organization and gives its members a level on the organization's repositories:
-- `role` `read` or `write` per unit (the `unit_*` columns: 0 none, 1 read, 2 write), `admin` everything
-- including the settings, and `owner` for the one owners team of each organization (Gitea's
-- `AccessModeOwner`): its members own the organization. A team covers every repository of the
-- organization (`includes_all_repositories`) or the ones in `team_repositories`.
-- `can_create_repositories` lets its members create repositories owned by the organization.
--
-- A user is a member of an organization while they are in at least one of its teams;
-- `organization_members` keeps that fact (with the visibility of the membership) next to the team rows,
-- maintained by `cove_store::teams` and `cove_store::orgs` in the same transactions.
CREATE TABLE teams (
    id                        INTEGER NOT NULL PRIMARY KEY,
    organization_id           INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name                      TEXT    NOT NULL,
    lower_name                TEXT    NOT NULL,
    description               TEXT    NOT NULL DEFAULT '',
    role                      TEXT    NOT NULL CHECK (role IN ('read', 'write', 'admin', 'owner')),
    -- Per content unit: 0 none, 1 read, 2 write. Admin and owner teams store 2 everywhere.
    unit_code                 INTEGER NOT NULL CHECK (unit_code IN (0, 1, 2)),
    unit_issues               INTEGER NOT NULL CHECK (unit_issues IN (0, 1, 2)),
    unit_pull_requests        INTEGER NOT NULL CHECK (unit_pull_requests IN (0, 1, 2)),
    unit_releases             INTEGER NOT NULL CHECK (unit_releases IN (0, 1, 2)),
    unit_wiki                 INTEGER NOT NULL CHECK (unit_wiki IN (0, 1, 2)),
    includes_all_repositories INTEGER NOT NULL CHECK (includes_all_repositories IN (0, 1)),
    can_create_repositories   INTEGER NOT NULL CHECK (can_create_repositories IN (0, 1)),
    -- Unix milliseconds, UTC.
    created_at                INTEGER NOT NULL,
    updated_at                INTEGER NOT NULL
);

-- Team names are unique per organization without regard to case; the list of an organization's teams is
-- ordered by it.
CREATE UNIQUE INDEX teams_organization_name ON teams (organization_id, lower_name);
-- One owners team per organization.
CREATE UNIQUE INDEX teams_owners ON teams (organization_id) WHERE role = 'owner';

CREATE TABLE team_members (
    team_id    INTEGER NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- Unix milliseconds, UTC.
    created_at INTEGER NOT NULL,
    PRIMARY KEY (team_id, user_id)
);

-- The foreign key `user_id`, and the teams of a user (every grant query starts here).
CREATE INDEX team_members_user ON team_members (user_id, team_id);

CREATE TABLE team_repositories (
    team_id       INTEGER NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- Unix milliseconds, UTC.
    created_at    INTEGER NOT NULL,
    PRIMARY KEY (team_id, repository_id)
);

-- The foreign key `repository_id` (a transfer drops the rows of a repository).
CREATE INDEX team_repositories_repository ON team_repositories (repository_id, team_id);

CREATE TABLE organization_members (
    organization_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    user_id         INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- Whether everyone who sees the organization may see the membership (Gitea's `org_user.is_public`);
    -- concealed (0) by default, only its members see it then.
    is_public       INTEGER NOT NULL CHECK (is_public IN (0, 1)),
    -- Unix milliseconds, UTC.
    created_at      INTEGER NOT NULL,
    PRIMARY KEY (organization_id, user_id)
);

-- The foreign key `user_id`, and the organizations of a user.
CREATE INDEX organization_members_user ON organization_members (user_id, organization_id);

-- The owners of 0011 become the owners team of their organization.
INSERT INTO teams (organization_id, name, lower_name, description, role, unit_code, unit_issues,
    unit_pull_requests, unit_releases, unit_wiki, includes_all_repositories, can_create_repositories,
    created_at, updated_at)
SELECT id, 'Owners', 'owners', '', 'owner', 2, 2, 2, 2, 2, 1, 1, created_at, created_at
FROM users WHERE kind = 'organization';

INSERT INTO team_members (team_id, user_id, created_at)
SELECT t.id, o.user_id, o.created_at
FROM organization_owners o JOIN teams t ON t.organization_id = o.organization_id AND t.role = 'owner';

INSERT INTO organization_members (organization_id, user_id, is_public, created_at)
SELECT organization_id, user_id, 0, created_at FROM organization_owners;

DROP TABLE organization_owners;
