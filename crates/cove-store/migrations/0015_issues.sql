-- Issues (E10.1): the per-repository index shared by issues and pull requests, the issues, their typed
-- timeline (comments are timeline entries) and the content versions of edited bodies. Forward-only and in
-- the portable subset of docs/dev/database.md.
--
-- Later work adds its own tables next to these (labels: `issue_labels`, assignees: `issue_assignees`,
-- ...) and, where an entry of the timeline points at something new, a nullable column of
-- `issue_timeline` (`ALTER TABLE issue_timeline ADD COLUMN label_id INTEGER REFERENCES labels (id)
-- ON DELETE SET NULL`, with an index). `issue_timeline.kind` therefore has no CHECK: the kinds are
-- decided in `cove_core::issues`, which refuses a kind it does not know.

-- The last number given out per repository. Ported from Gitea (MIT), models/db/index.go
-- (`ResourceIndex`, the table `issue_index`), see THIRD-PARTY-NOTICES.md. Allocation is one upsert in the
-- creating transaction (`max_index = max_index + 1 ... RETURNING max_index`); writers are serialized, and
-- `issues_repository_number` is the backstop. Numbers are never given out twice, also after deletions.
CREATE TABLE issue_indexes (
    repository_id INTEGER NOT NULL PRIMARY KEY REFERENCES repositories (id) ON DELETE CASCADE,
    max_index     INTEGER NOT NULL
);

-- Issues and, from M13 on, pull requests (`kind`), numbered together per repository.
CREATE TABLE issues (
    id             INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id  INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- The number in the repository (#1, #2, ...), from `issue_indexes`.
    number         INTEGER NOT NULL,
    kind           TEXT    NOT NULL CHECK (kind IN ('issue', 'pull_request')),
    title          TEXT    NOT NULL,
    -- The latest version of the body; earlier ones are in `issue_content_versions`. User content, stored
    -- as given (never interpreted by the store or the services).
    body           TEXT    NOT NULL,
    -- NULL: the author's account is gone (Gitea's ghost user).
    author_id      INTEGER REFERENCES users (id) ON DELETE SET NULL,
    is_closed      INTEGER NOT NULL DEFAULT 0 CHECK (is_closed IN (0, 1)),
    -- While closed: when, by whom (NULL: the server, or an account that is gone) and why
    -- (`completed`, `not_planned`, `duplicate`). NULL while open.
    closed_at      INTEGER,
    closed_by_id   INTEGER REFERENCES users (id) ON DELETE SET NULL,
    state_reason   TEXT CHECK (state_reason IN ('completed', 'not_planned', 'duplicate')),
    -- The number of comments in the timeline, kept by the services.
    comment_count  INTEGER NOT NULL DEFAULT 0,
    -- Unix milliseconds, UTC. `updated_at` moves with every change of the issue and its timeline.
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL,
    -- The last edit of the title or body; NULL when never edited.
    edited_at      INTEGER
);

-- One number per repository; also the index of the foreign key `repository_id` and of lookups by number.
CREATE UNIQUE INDEX issues_repository_number ON issues (repository_id, number);
-- The foreign keys to users.
CREATE INDEX issues_author ON issues (author_id);
CREATE INDEX issues_closed_by ON issues (closed_by_id);

-- What happened to an issue after it was opened, in order: comments and events (closed, reopened, title
-- changed; later labels, milestones, assignees, references, ...). Gitea keeps these in one table too
-- (models/issues/comment.go, `comment` with a `type`). Deleting a comment deletes its entry.
CREATE TABLE issue_timeline (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    -- `comment`, `closed`, `reopened`, `title_changed`; see the header for later kinds.
    kind       TEXT    NOT NULL,
    -- Who did it; NULL: the server, or an account that is gone.
    actor_id   INTEGER REFERENCES users (id) ON DELETE SET NULL,
    -- `comment`: the latest version of its text (user content, stored as given); empty otherwise.
    body       TEXT    NOT NULL DEFAULT '',
    -- `title_changed`: the title before and after; `closed`: `new_value` is the state reason.
    old_value  TEXT,
    new_value  TEXT,
    -- Unix milliseconds, UTC. The order of the timeline is `(created_at, id)`.
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    -- `comment`: the last edit; NULL when never edited.
    edited_at  INTEGER
);

-- The timeline of an issue in order (keyset pagination); also the index of the foreign key `issue_id`.
CREATE INDEX issue_timeline_issue ON issue_timeline (issue_id, created_at, id);
CREATE INDEX issue_timeline_actor ON issue_timeline (actor_id);

-- Earlier versions of edited content: the body of an issue (`comment_id` NULL) or the text of a comment.
-- Ported from Gitea (MIT), models/issues/content_history.go (`issue_content_history`), see
-- THIRD-PARTY-NOTICES.md. The first edit also stores the original, so the history is complete; content
-- never edited has no rows. Deleting the issue or the comment deletes its versions.
CREATE TABLE issue_content_versions (
    id         INTEGER NOT NULL PRIMARY KEY,
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    comment_id INTEGER REFERENCES issue_timeline (id) ON DELETE CASCADE,
    -- Who wrote this version; NULL: the server, or an account that is gone.
    editor_id  INTEGER REFERENCES users (id) ON DELETE SET NULL,
    body       TEXT    NOT NULL,
    -- Unix milliseconds, UTC: when this version was written.
    created_at INTEGER NOT NULL
);

-- The versions of one content, newest first by `(created_at, id)`; also the foreign keys.
CREATE INDEX issue_content_versions_issue ON issue_content_versions (issue_id, comment_id, created_at, id);
CREATE INDEX issue_content_versions_comment ON issue_content_versions (comment_id);
CREATE INDEX issue_content_versions_editor ON issue_content_versions (editor_id);
