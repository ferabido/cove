-- How a session was started (E04.17): the instance setting `two_factor_external` decides per kind whether
-- `require_two_factor` applies. Existing sessions are local ones.
ALTER TABLE sessions ADD COLUMN sign_in_kind TEXT NOT NULL DEFAULT 'local';
