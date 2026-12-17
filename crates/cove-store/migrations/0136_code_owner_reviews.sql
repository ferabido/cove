-- CODEOWNERS (E11.29): a branch rule can require a review from the code owners of the changed files.
-- Forward-only and in the portable subset of docs/dev/database.md.
ALTER TABLE ref_protection_rules
    ADD COLUMN require_code_owner_reviews INTEGER NOT NULL DEFAULT 0 CHECK (require_code_owner_reviews IN (0, 1));
