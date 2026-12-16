-- The activity stream (E17.5): what people did, kept longer than the event feed (0083) because the
-- contribution heatmap reads a year. Written in the transaction of the command that caused the event
-- (`cove_core::activity::record`, called from the outbox), one row per action. Forward-only and in the
-- portable subset of docs/dev/database.md.
--
-- `kind` is the stable name of the action (`push`, `issue_opened`, `pull_merged`, ...); the thread number
-- and the reference name complete it. Titles are not stored: a read joins the issue. Who may see a row is
-- decided at read time from the repository (the same SQL filter as the repository lists) and from the
-- actor's `user_activity_settings.private`, so a repository that turns private hides its past activity.
CREATE TABLE activities (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    actor_user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind          TEXT    NOT NULL,
    -- The issue or pull request number the action is about; NULL for the rest.
    thread_number INTEGER,
    -- The full reference name of a push or a created or deleted branch or tag; '' otherwise.
    ref_name      TEXT    NOT NULL DEFAULT '',
    created_at    INTEGER NOT NULL
);
-- A repository's activity, newest first, and the foreign key.
CREATE INDEX activities_by_repository ON activities (repository_id, id);
-- A user's activity, newest first (the profile feed, the heatmap) and the foreign key.
CREATE INDEX activities_by_actor ON activities (actor_user_id, created_at);
-- Pruning by age.
CREATE INDEX activities_by_time ON activities (created_at);

-- Users who keep their activity private: only they and administrators see it. No row: public.
CREATE TABLE user_activity_settings (
    user_id    INTEGER NOT NULL PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    private    INTEGER NOT NULL DEFAULT 0 CHECK (private IN (0, 1)),
    updated_at INTEGER NOT NULL
);
