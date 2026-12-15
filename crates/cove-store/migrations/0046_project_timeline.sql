-- The timeline entries of projects (E21.4): `project_added`, `project_moved` and `project_removed` point
-- at the project (`project_id`, NULL once it is deleted) and keep its title (`project_title`) and the
-- names of the columns (`old_value` the column before, `new_value` the column after) as they were.
-- Forward-only and in the portable subset of docs/dev/database.md.
ALTER TABLE issue_timeline ADD COLUMN project_id INTEGER REFERENCES projects (id) ON DELETE SET NULL;
ALTER TABLE issue_timeline ADD COLUMN project_title TEXT;
CREATE INDEX issue_timeline_project ON issue_timeline (project_id);
