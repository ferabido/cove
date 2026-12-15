-- The form of German a user reads (E08.11): `formal` (Sie) or `informal` (du), empty for the default of
-- the instance (`ui.german_address`). Stored with the language and the theme. Forward-only and in the
-- portable subset of docs/dev/database.md.
ALTER TABLE user_profiles ADD COLUMN german_address TEXT NOT NULL DEFAULT '';
