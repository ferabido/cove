-- E20.7: a protection rule may require every new commit of a push to carry a verified signature.
ALTER TABLE ref_protection_rules ADD COLUMN require_signed_commits INTEGER NOT NULL DEFAULT 0
    CHECK (require_signed_commits IN (0, 1));
