//! Scoped current facts and the archive entries that support them.
use super::MemoryTransaction;
pub use nuo_protocol::knowledge::memory::Fact as Item;
use rusqlite::{Result, params};

impl MemoryTransaction<'_> {
    pub fn profile(&self, scope: &str, now: i64) -> Result<Vec<Item>> {
        let mut statement = self.0.prepare_cached(
            "SELECT slot, kind, value, updated, expires, source_id FROM profile
             WHERE scope = ?1 AND (expires IS NULL OR expires > ?2)
             ORDER BY CASE kind WHEN 'instruction' THEN 0 WHEN 'fact' THEN 1 ELSE 2 END,
                      updated DESC, slot",
        )?;
        statement
            .query_map(params![scope, now], |r| {
                Ok(Item {
                    slot: r.get(0)?,
                    kind: r.get(1)?,
                    value: r.get(2)?,
                    updated: r.get(3)?,
                    expires: r.get(4)?,
                    source_id: r.get(5)?,
                })
            })?
            .collect()
    }

    /// Explicit values always win. A conflicting observation must also be
    /// hidden from archive searches, including lookups by its exact ID.
    pub fn put_profile(&self, scope: &str, item: &Item) -> Result<bool> {
        let expires = match self.retention(scope)? {
            Some(seconds) => {
                let bound = item.updated.saturating_add(i64::from(seconds));
                Some(item.expires.map_or(bound, |expiry| expiry.min(bound)))
            }
            None => item.expires,
        };
        let changed = self.0.execute(
            "INSERT INTO profile(scope, slot, kind, value, updated, expires, source_id)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(scope, slot) DO UPDATE SET
                 kind = excluded.kind, value = excluded.value, updated = excluded.updated,
                 expires = excluded.expires, source_id = excluded.source_id
             WHERE profile.kind = 'observed' OR excluded.kind != 'observed'",
            params![
                scope,
                item.slot,
                item.kind,
                item.value,
                item.updated,
                expires,
                item.source_id
            ],
        )?;
        if changed != 0 {
            self.0.execute(
                "UPDATE role_memories SET retired=1 WHERE role=?1 AND profile_slot=?2",
                params![scope, item.slot],
            )?;
        }
        if let Some(id) = &item.source_id {
            self.0.execute(
                "UPDATE role_memories SET profile_slot=?1,retired=?2,
                     expires_at_s=CASE WHEN expires_at_s IS NULL OR expires_at_s > ?5
                                       THEN ?5 ELSE expires_at_s END
                 WHERE role=?3 AND id=?4",
                params![item.slot, changed == 0, scope, id, expires],
            )?;
        }
        Ok(changed != 0)
    }

    pub fn forget(&self, scope: &str, slot: &str) -> Result<usize> {
        self.0.execute(
            "DELETE FROM role_memories WHERE role=?1 AND profile_slot=?2",
            params![scope, slot],
        )?;
        self.0.execute(
            "DELETE FROM profile WHERE scope=?1 AND slot=?2",
            params![scope, slot],
        )
    }
    pub fn vector_inputs(&self, scope: &str) -> Result<Vec<(String, String)>> {
        let mut statement = self.0.prepare_cached(
            "SELECT id, substr(user_prompt, 1, 512) FROM current_memories
             WHERE role = ?1 ORDER BY created_at_s DESC LIMIT 1000",
        )?;
        statement
            .query_map([scope], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    /// One exchange on either side, never across scope or conversation.
    pub fn neighbors(&self, scope: &str, id: &str) -> Result<Vec<super::RoleMemoryEntry>> {
        let Some(anchor) = self.entry(scope, id)? else {
            return Ok(Vec::new());
        };
        let Some(session) = anchor.session_id.as_deref() else {
            return Ok(vec![anchor]);
        };
        let mut statement = self.0.prepare_cached(
            "WITH turns AS (
                SELECT id, lag(id) OVER w AS prev, lead(id) OVER w AS next
                FROM current_memories
                WHERE role = ?1 AND session_id = ?3
                WINDOW w AS (ORDER BY created_at_s,
                    (SELECT rowid FROM role_memories r WHERE r.id = current_memories.id))
             )
             SELECT prev FROM turns WHERE id = ?2
             UNION ALL SELECT id FROM turns WHERE id = ?2
             UNION ALL SELECT next FROM turns WHERE id = ?2",
        )?;
        let ids = statement
            .query_map(params![scope, id, session], |r| {
                r.get::<_, Option<String>>(0)
            })?
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten();
        let mut out = Vec::new();
        for key in ids {
            if let Some(row) = self.entry(scope, &key)? {
                out.push(row)
            }
        }
        Ok(out)
    }
}
