-- Merge settings of the pull requests unit (E11.4): which merge styles a repository allows and which one is
-- the default. A comma separated list of `merge`, `squash`, `rebase`, `fast_forward_only` (at least one;
-- checked by the service) and the default, which is one of the allowed ones.
ALTER TABLE repositories
    ADD COLUMN pull_merge_styles TEXT NOT NULL DEFAULT 'merge,squash,rebase,fast_forward_only';
ALTER TABLE repositories
    ADD COLUMN pull_default_merge_style TEXT NOT NULL DEFAULT 'merge';
