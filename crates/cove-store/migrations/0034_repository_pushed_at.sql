-- The time of the last push (E06.5), unix milliseconds UTC; NULL until the first push. Kept by the
-- post-receive callback together with `is_empty` and `git_size`.
ALTER TABLE repositories ADD COLUMN pushed_at INTEGER;
