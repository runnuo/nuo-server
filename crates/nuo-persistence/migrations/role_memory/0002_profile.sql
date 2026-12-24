-- The active value of a slot is unique within a role/session/project scope.
CREATE TABLE profile (
    scope TEXT NOT NULL,
    slot TEXT NOT NULL,
    value TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('instruction','fact','observed')),
    updated INTEGER NOT NULL,
    expires INTEGER,
    source_id TEXT,
    PRIMARY KEY(scope, slot)
) STRICT;

ALTER TABLE role_memories ADD COLUMN profile_slot TEXT;
ALTER TABLE role_memories ADD COLUMN retired INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_memory_profile_slot ON role_memories(role,profile_slot);
CREATE TABLE imported_roles(role TEXT PRIMARY KEY) STRICT;
CREATE VIEW current_memories AS SELECT m.* FROM role_memories AS m
WHERE retired=0 AND (profile_slot IS NULL OR EXISTS (
    SELECT 1 FROM profile p WHERE p.scope=m.role AND p.slot=m.profile_slot
      AND p.source_id=m.id AND (p.expires IS NULL OR p.expires>unixepoch())
));
