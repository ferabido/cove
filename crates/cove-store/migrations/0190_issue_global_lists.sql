-- E14.18 (M47): the lists across all repositories (the issue overview of a user, the global search) have no
-- repository to lead an index with. Without these indexes the planner scans every issue and sorts them
-- (1.2 s for a million issues); with them it reads the first page of the index (about 10 ms). See docs/dev/scale.md.
CREATE INDEX issues_kind_state_created ON issues (kind, is_closed, created_at, id);
CREATE INDEX issues_kind_state_updated ON issues (kind, is_closed, updated_at, id);
CREATE INDEX issues_kind_created ON issues (kind, created_at, id);
CREATE INDEX issues_kind_updated ON issues (kind, updated_at, id);
