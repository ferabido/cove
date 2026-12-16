-- Forks and fork networks (E05.15). Forward-only and in the portable subset of docs/dev/database.md.
--
-- A fork network is the set of repositories that descend from one repository. Its members share one object
-- pool on disk (`pools/<network id>.git`, see docs/dev/forks.md). The network row exists from the first fork
-- of a repository on; the repository that was forked first joins it then.
--
-- `fork_parent_id` is the repository a fork was made from; deleting the parent sets it to NULL (the forks
-- stay, with the objects of the pool). `is_fork` tells a fork whose parent is gone from a repository that
-- only has forks. A network with no member left is deleted by the service together with its pool.
CREATE TABLE fork_networks (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    created_at INTEGER NOT NULL
);

ALTER TABLE repositories ADD COLUMN fork_network_id INTEGER REFERENCES fork_networks (id) ON DELETE SET NULL;
ALTER TABLE repositories ADD COLUMN fork_parent_id INTEGER REFERENCES repositories (id) ON DELETE SET NULL;
ALTER TABLE repositories ADD COLUMN is_fork INTEGER NOT NULL DEFAULT 0 CHECK (is_fork IN (0, 1));

-- The forks of a repository (the foreign key `fork_parent_id`), and the members of a network.
CREATE INDEX repositories_fork_parent ON repositories (fork_parent_id, id);
CREATE INDEX repositories_fork_network ON repositories (fork_network_id, id);
