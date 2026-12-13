-- Indexes of the security log (0032): the three views (a user's own, an organization's, the instance's)
-- page by id, newest first, and the purge deletes by age.
CREATE INDEX security_events_at ON security_events (at);
CREATE INDEX security_events_actor ON security_events (actor_user_id, id);
CREATE INDEX security_events_subject ON security_events (subject_user_id, id);
CREATE INDEX security_events_organization ON security_events (organization_id, id);
CREATE INDEX security_events_kind ON security_events (kind, id);
