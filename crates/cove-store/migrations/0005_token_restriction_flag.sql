-- Token restriction flag (E04.2). Forward-only and in the portable subset of docs/dev/database.md.
--
-- Until now a token without rows in `access_token_repositories` counted as unrestricted, so the rows of a
-- deleted repository could never be removed without widening the token. From now on the flag decides:
-- 1 means restricted to the listed rows, and a restricted token with no row left admits no repository.
ALTER TABLE access_tokens ADD COLUMN restricted INTEGER NOT NULL DEFAULT 0 CHECK (restricted IN (0, 1));

UPDATE access_tokens SET restricted = 1
 WHERE EXISTS (SELECT 1 FROM access_token_repositories r WHERE r.token_id = access_tokens.id);
