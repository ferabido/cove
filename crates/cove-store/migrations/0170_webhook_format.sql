-- E12.8: the format of a webhook's body (Gitea's JSON, or a chat or service format).
ALTER TABLE webhooks ADD COLUMN format TEXT NOT NULL DEFAULT 'gitea';
