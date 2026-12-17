-- Badges of users (E09.16): administrators award a badge by its slug (`GET/POST/DELETE
-- /admin/users/{username}/badges`). A badge is identified by the slug; the description and the image
-- address are optional. Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE user_badges (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    slug        TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    image_url   TEXT    NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL,
    UNIQUE (user_id, slug)
);
