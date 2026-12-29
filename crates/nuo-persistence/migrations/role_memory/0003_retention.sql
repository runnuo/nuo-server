-- Expiration is a ceiling assigned at creation, never a sliding access timeout.
CREATE TABLE memory_retention (
    scope TEXT PRIMARY KEY,
    seconds INTEGER NOT NULL CHECK(seconds BETWEEN 1 AND 31536000)
) STRICT;
ALTER TABLE role_memories ADD COLUMN expires_at_s INTEGER;
CREATE INDEX idx_role_memory_expiry ON role_memories(role, expires_at_s)
    WHERE expires_at_s IS NOT NULL;

-- Carry existing observations' lifetime over to their source exchanges.
UPDATE role_memories AS m SET expires_at_s = (
    SELECT p.expires FROM profile p
    WHERE p.scope = m.role AND p.slot = m.profile_slot AND p.source_id = m.id
) WHERE profile_slot IS NOT NULL;

-- This read barrier also protects callers before the next physical sweep.
DROP VIEW current_memories;
CREATE VIEW current_memories AS SELECT m.* FROM role_memories AS m
WHERE retired = 0 AND (expires_at_s IS NULL OR expires_at_s > unixepoch())
AND (profile_slot IS NULL OR EXISTS (
    SELECT 1 FROM profile p WHERE p.scope = m.role AND p.slot = m.profile_slot
      AND p.source_id = m.id AND (p.expires IS NULL OR p.expires > unixepoch())
));
