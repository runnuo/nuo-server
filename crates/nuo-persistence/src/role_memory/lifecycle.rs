//! Storage operations for one host-resolved scope. Every mutation is scoped,
//! including UUID lookups. The caller controls a single immediate transaction.
use super::MemoryTransaction;
use nuo_protocol::knowledge::memory::{Exchange, MAX_PAGE_SIZE, MAX_RETENTION_SECONDS};
use rusqlite::{OptionalExtension, Result, params};

impl MemoryTransaction<'_> {
    pub fn retention(&self, scope: &str) -> Result<Option<u32>> {
        self.0
            .query_row(
                "SELECT seconds FROM memory_retention WHERE scope=?1",
                [scope],
                |r| r.get(0),
            )
            .optional()
    }

    /// Apply a new ceiling to existing rows. Relaxing the ceiling only affects
    /// future writes, even if an expired row has not been swept yet.
    pub fn set_retention(&self, scope: &str, seconds: u32) -> Result<()> {
        if !(1..=MAX_RETENTION_SECONDS).contains(&seconds) {
            return Err(rusqlite::Error::InvalidParameterName(
                "retention seconds".into(),
            ));
        }
        self.0.execute(
            "INSERT INTO memory_retention(scope,seconds) VALUES(?1,?2)
             ON CONFLICT(scope) DO UPDATE SET seconds=excluded.seconds",
            params![scope, seconds],
        )?;
        self.0.execute(
            "UPDATE role_memories SET expires_at_s=created_at_s+?2
             WHERE role=?1 AND (expires_at_s IS NULL OR expires_at_s>created_at_s+?2)",
            params![scope, seconds],
        )?;
        self.0.execute(
            "UPDATE profile SET expires=updated+?2
             WHERE scope=?1 AND (expires IS NULL OR expires>updated+?2)",
            params![scope, seconds],
        )?;
        Ok(())
    }

    /// Expiration is enforced in the read view even between sweeps. Deletions
    /// use the normal FTS trigger so a sweep removes the associated terms too.
    pub fn purge_expired(&self, scope: &str, now: i64) -> Result<u64> {
        let turns = self.0.execute(
            "DELETE FROM role_memories WHERE role=?1 AND expires_at_s<=?2",
            params![scope, now],
        )?;
        let facts = self.0.execute(
            "DELETE FROM profile WHERE scope=?1 AND expires<=?2",
            params![scope, now],
        )?;
        Ok((turns + facts) as u64)
    }

    pub fn delete_exchange(&self, scope: &str, id: &str) -> Result<u64> {
        let turns = self.0.execute(
            "DELETE FROM role_memories WHERE role=?1 AND id=?2",
            params![scope, id],
        )?;
        let facts = self.0.execute(
            "DELETE FROM profile WHERE scope=?1 AND source_id=?2",
            params![scope, id],
        )?;
        Ok((turns + facts) as u64)
    }

    /// Keep the policy and import markers. A clear must not silently reset
    /// future retention or cause legacy data to reappear.
    pub fn erase_scope(&self, scope: &str) -> Result<u64> {
        let turns = self
            .0
            .execute("DELETE FROM role_memories WHERE role=?1", [scope])?;
        let facts = self
            .0
            .execute("DELETE FROM profile WHERE scope=?1", [scope])?;
        Ok((turns + facts) as u64)
    }

    pub fn visible_counts(&self, scope: &str, now: i64) -> Result<(u64, u64)> {
        self.0.query_row(
            "SELECT (SELECT count(*) FROM current_memories WHERE role=?1),
                    (SELECT count(*) FROM profile WHERE scope=?1 AND (expires IS NULL OR expires>?2))",
            params![scope, now], |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    /// Stream a bounded page without loading a whole scope or reinforcing it.
    pub fn export_exchanges(
        &self,
        scope: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<(Vec<Exchange>, Option<String>)> {
        const PAGE_BYTES: usize = 8 * 1024 * 1024;
        if !(1..=MAX_PAGE_SIZE).contains(&limit) {
            return Err(rusqlite::Error::InvalidParameterName("export limit".into()));
        }
        let mut statement = self.0.prepare_cached(
            "SELECT id,session_id,user_prompt,role_response,created_at_s,
                    last_accessed_at_s,access_count,expires_at_s
             FROM current_memories WHERE role=?1 AND id>?2 ORDER BY id LIMIT ?3+1",
        )?;
        let mut rows = statement.query(params![scope, after.unwrap_or_default(), limit])?;
        let mut page = Vec::<Exchange>::new();
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            if page.len() == limit as usize {
                let next = page.last().map(|e| e.id.clone());
                return Ok((page, next));
            }
            let exchange = Exchange {
                id: row.get(0)?,
                session_id: row.get(1)?,
                user_prompt: row.get(2)?,
                role_response: row.get(3)?,
                created_at_s: row.get(4)?,
                last_accessed_at_s: row.get(5)?,
                access_count: row.get(6)?,
                expires_at_s: row.get(7)?,
            };
            bytes += serde_json::to_vec(&exchange)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?
                .len();
            if bytes > PAGE_BYTES {
                let Some(last) = page.last() else {
                    return Err(rusqlite::Error::InvalidParameterName(
                        "exchange exceeds 8 MiB export page".into(),
                    ));
                };
                let next = last.id.clone();
                return Ok((page, Some(next)));
            }
            page.push(exchange);
        }
        Ok((page, None))
    }
}

/// Old archives may predate profiles. If the archive already tracks
/// retirement or retention, importing its raw table would resurrect data.
pub(super) fn import_role(tx: &rusqlite::Transaction<'_>, role: &str) -> Result<()> {
    let has = |name| {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM legacy.sqlite_master WHERE name=?1)",
            [name],
            |row| row.get::<_, bool>(0),
        )
    };
    if !has("profile")? {
        tx.execute(
            "INSERT INTO main.role_memories(id,role,session_id,user_prompt,role_response,
                created_at_s,last_accessed_at_s,access_count,strength,importance)
             SELECT id,role,session_id,user_prompt,role_response,created_at_s,
                last_accessed_at_s,access_count,strength,importance FROM legacy.role_memories
             WHERE role=?1 OR substr(role,1,length(?1)+1)=?1||':'",
            [role],
        )?;
        return Ok(());
    }
    let retention = has("memory_retention")?;
    if retention {
        tx.execute(
            "INSERT INTO main.memory_retention(scope,seconds)
             SELECT scope,seconds FROM legacy.memory_retention
             WHERE scope=?1 OR substr(scope,1,length(?1)+1)=?1||':'",
            [role],
        )?;
    }
    tx.execute(
        "INSERT INTO main.profile(scope,slot,value,kind,updated,expires,source_id)
         SELECT scope,slot,value,kind,updated,expires,source_id FROM legacy.profile
         WHERE (scope=?1 OR substr(scope,1,length(?1)+1)=?1||':')
           AND (expires IS NULL OR expires>unixepoch())",
        [role],
    )?;
    let expiry = if retention {
        "m.expires_at_s"
    } else {
        "p.expires"
    };
    tx.execute(
        &format!("INSERT INTO main.role_memories(id,role,session_id,user_prompt,role_response,
                created_at_s,last_accessed_at_s,access_count,strength,importance,profile_slot,expires_at_s)
             SELECT m.id,m.role,m.session_id,m.user_prompt,m.role_response,m.created_at_s,
                m.last_accessed_at_s,m.access_count,m.strength,m.importance,m.profile_slot,{expiry}
             FROM legacy.current_memories m
             LEFT JOIN main.profile p ON p.scope=m.role AND p.slot=m.profile_slot
             WHERE m.role=?1 OR substr(m.role,1,length(?1)+1)=?1||':'"),
        [role],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::db::migrations::{Schema, initialize_schema, role_memory::MIGRATIONS};
    use crate::role_memory::{RoleMemoryEntry, RoleMemoryStore, profile::Item};

    fn entry(id: &str, role: &str, created_at_s: i64) -> RoleMemoryEntry {
        RoleMemoryEntry {
            id: id.into(),
            role: role.into(),
            session_id: Some("s".into()),
            user_prompt: "needle".into(),
            role_response: "secret".into(),
            created_at_s,
            last_accessed_at_s: created_at_s,
            access_count: 1,
            strength: 1.,
            importance: 1.,
        }
    }

    #[test]
    fn v2_migration_preserves_active_rows_and_expires_their_sources() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        let v2 = Schema::new("role_memory.db", &MIGRATIONS[..2], 2);
        initialize_schema(&mut db, &v2, None).unwrap();
        db.execute_batch(
            "INSERT INTO role_memories(id,role,user_prompt,role_response,created_at_s,last_accessed_at_s,profile_slot)
                 VALUES('source','a','needle','answer',1,1,'name'),('plain','a','ordinary','reply',1,1,NULL);
             INSERT INTO profile(scope,slot,value,kind,updated,expires,source_id)
                 VALUES('a','name','needle','observed',1,2,'source');"
        ).unwrap();
        let store = RoleMemoryStore::init_connection(db, None).unwrap();
        store
            .transaction(|tx| {
                assert!(tx.entry("a", "source")?.is_none());
                assert!(tx.entry("a", "plain")?.is_some());
                assert_eq!(tx.purge_expired("a", 2)?, 2);
                assert_eq!(tx.count("a")?, 1);
                assert_eq!(tx.retention("a")?, None);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn expiration_blocks_every_read_before_sweep_and_cannot_be_extended() {
        let store = RoleMemoryStore::open_in_memory().unwrap();
        store
            .transaction(|tx| {
                let now: i64 = tx.0.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
                tx.insert(&entry("old", "a", now - 60))?;
                tx.insert(&entry("other", "b", now - 60))?;
                tx.put_profile(
                    "a",
                    &Item {
                        kind: "fact".into(),
                        slot: "key".into(),
                        updated: now - 60,
                        expires: None,
                        source_id: None,
                        value: "secret".into(),
                    },
                )?;
                tx.set_retention("a", 60)?;
                tx.insert(&entry("new", "a", now - 60))?;
                tx.set_retention("a", 600)?;
                assert_eq!(tx.count("a")?, 2);
                assert_eq!(tx.visible_counts("a", now)?, (0, 0));
                assert!(tx.entry("a", "old")?.is_none());
                assert!(tx.vector_inputs("a")?.is_empty());
                assert!(tx.export_exchanges("a", None, 10)?.0.is_empty());
                assert!(tx.profile("a", now)?.is_empty());
                assert!(tx.search("a", "needle", 10)?.is_empty());
                assert!(tx.search("a", "eedl", 10)?.is_empty());
                assert!(tx.neighbors("a", "old")?.is_empty());
                assert!(
                    tx.duplicate_since("a", Some("s"), "needle", "secret", 0)?
                        .is_none()
                );
                assert_eq!(tx.purge_expired("a", now)?, 3);
                assert_eq!(tx.count("a")?, 0);
                assert_eq!(
                    tx.0.query_row(
                        "SELECT count(*) FROM fts_role_memories WHERE role='a'",
                        [],
                        |r| r.get::<_, u64>(0)
                    )?,
                    0
                );
                assert_eq!(tx.visible_counts("b", now)?, (1, 0));
                assert_eq!(tx.retention("b")?, None);
                Ok(())
            })
            .unwrap();
    }
}
