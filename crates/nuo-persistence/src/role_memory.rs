//! SQLite transactions, full-text lookup and durable role memory records.
pub mod profile;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// One persisted dialogue memory record between a user and a specific role.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoleMemoryEntry {
    pub id: String,
    pub role: String,
    pub session_id: Option<String>,
    pub user_prompt: String,
    pub role_response: String,
    pub created_at_s: i64,
    pub last_accessed_at_s: i64,
    pub access_count: u32,
    pub strength: f64,
    pub importance: f64,
}
/// Thread-safe SQLite store for role-isolated dialogue memories.
#[derive(Clone)]
pub struct RoleMemoryStore {
    conn: Arc<Mutex<Connection>>,
}

impl RoleMemoryStore {
    /// Open or create the role dialogue memory database on disk.
    pub fn open(db_path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = db_path.parent()
            && !parent.exists()
            && !parent.as_os_str().is_empty()
        {
            crate::fs_privacy::ensure_private_dir(parent)
                .map_err(|_| rusqlite::Error::InvalidPath(parent.into()))?;
        }
        let conn = Connection::open(db_path)?;
        crate::fs_privacy::restrict_private_file(db_path);
        Self::init_connection(conn, Some(db_path))
    }

    /// Open an in-memory instance for testing and sandboxed environments.
    pub fn open_in_memory() -> rusqlite::Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn, None)
    }

    /// Import only this role and its scoped keys. Mark completion in the same
    /// transaction as the copy so a later erase cannot replay the old archive.
    pub fn open_role(dirs: &nuo_host::paths::Dirs, role: &str) -> Result<Self, String> {
        if !nuo_protocol::is_valid_role_id(role) {
            return Err("invalid role id".into());
        }
        let path = dirs.role_memory_file(role);
        for part in [
            dirs.data_dir.join("roles"),
            dirs.role_data_dir(role),
            path.clone(),
        ] {
            if part.is_symlink() {
                return Err("role storage cannot be a symlink".into());
            }
        }
        crate::fs_privacy::ensure_private_dir(&dirs.role_data_dir(role))
            .map_err(|e| e.to_string())?;
        let store = Self::open(&path).map_err(|e| e.to_string())?;
        let legacy = dirs.role_memory_db();
        if legacy.is_symlink() {
            return Err("legacy memory cannot be a symlink".into());
        }
        if legacy.is_file() {
            let imported = store.transaction(|tx| {
                tx.0.query_row(
                    "SELECT EXISTS(SELECT 1 FROM imported_roles WHERE role=?1)",
                    [role],
                    |r| r.get::<_, bool>(0),
                )
            })?;
            if !imported {
                let legacy_path = legacy.to_str().ok_or("legacy memory path is not UTF-8")?;
                let mut conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
                conn.execute("ATTACH DATABASE ?1 AS legacy", [legacy_path])
                    .map_err(|e| e.to_string())?;
                let tx = conn
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(|e| e.to_string())?;
                if tx
                    .execute("INSERT OR IGNORE INTO imported_roles VALUES (?1)", [role])
                    .map_err(|e| e.to_string())?
                    == 1
                {
                    tx.execute("INSERT INTO main.role_memories (id,role,session_id,user_prompt,role_response,created_at_s,last_accessed_at_s,access_count,strength,importance)
                        SELECT id,role,session_id,user_prompt,role_response,created_at_s,last_accessed_at_s,access_count,strength,importance FROM legacy.role_memories
                        WHERE role=?1 OR substr(role,1,length(?1)+1)=?1||':'",[role]).map_err(|e|e.to_string())?;
                }
                tx.commit().map_err(|e| e.to_string())?;
                conn.execute_batch("DETACH DATABASE legacy")
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(store)
    }

    fn init_connection(mut conn: Connection, db_path: Option<&Path>) -> rusqlite::Result<Self> {
        crate::db::migrations::initialize_schema(
            &mut conn,
            &crate::db::migrations::role_memory::ROLE_MEMORY_SCHEMA,
            db_path,
        )?;
        // `nuo.db` disables SQLite's automatic checkpoint because the storage
        // maintenance thread owns it. The role-memory file has no such thread,
        // so it must keep the default bounded WAL behavior.
        conn.pragma_update(None, "wal_autocheckpoint", 1000)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Commit the entire operation or roll it back on error. Use only the supplied
    /// transaction inside the closure, which holds the connection lock.
    pub fn transaction<T>(
        &self,
        f: impl FnOnce(&MemoryTransaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, String> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let result = f(&MemoryTransaction(&tx)).map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(result)
    }

    pub fn prepare_cache(path: &Path) -> std::io::Result<()> {
        crate::fs_privacy::ensure_private_dir(path)
    }
}

/// Sanitize search query for SQLite FTS5 MATCH expression.
fn sanitize_fts_query(query: &str) -> String {
    let tokens: Vec<String> = query
        .split_whitespace()
        .filter_map(|word| {
            let cleaned: String = word
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                Some(format!("\"{cleaned}\""))
            }
        })
        .collect();

    if tokens.is_empty() {
        String::new()
    } else {
        tokens.join(" OR ")
    }
}

pub struct MemoryTransaction<'a>(&'a Connection);
pub struct MemoryStats {
    pub id: String,
    pub last_accessed: i64,
    pub strength: f64,
    pub access_count: u32,
    pub importance: f64,
}
impl MemoryTransaction<'_> {
    pub fn duplicate_since(
        &self,
        role: &str,
        user_prompt: &str,
        role_response: &str,
        after: i64,
    ) -> rusqlite::Result<Option<String>> {
        self.0
            .prepare_cached(
                "SELECT id FROM role_memories WHERE role = ?1 AND retired=0 AND user_prompt = ?2 AND role_response = ?3 AND created_at_s > ?4 ORDER BY created_at_s DESC LIMIT 1",
            )?
            .query_row(params![role, user_prompt, role_response, after], |r| {
                r.get(0)
            })
            .optional()
    }
    pub fn touch(
        &self,
        id: &str,
        now_s: i64,
        strength_delta: f64,
        access_delta: u32,
    ) -> rusqlite::Result<()> {
        self.0.prepare_cached("UPDATE role_memories SET last_accessed_at_s=?1,strength=strength+?2,access_count=access_count+?3 WHERE id=?4")?.execute(params![now_s,strength_delta,access_delta,id])?;
        Ok(())
    }
    pub fn insert(&self, entry: &RoleMemoryEntry) -> rusqlite::Result<()> {
        self.0.prepare_cached(
            "INSERT INTO role_memories (id, role, session_id, user_prompt, role_response, created_at_s, last_accessed_at_s, access_count, strength, importance)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?
        .execute(params![
            entry.id,
            entry.role,
            entry.session_id,
            entry.user_prompt,
            entry.role_response,
            entry.created_at_s,
            entry.last_accessed_at_s,
            entry.access_count,
            entry.strength,
            entry.importance,
        ])?;

        Ok(())
    }
    pub fn search(
        &self,
        role: &str,
        query: &str,
        limit: usize,
    ) -> rusqlite::Result<Vec<(RoleMemoryEntry, f64)>> {
        let conn = self.0;
        let mut candidate_ids = std::collections::HashSet::new();
        let mut fts_scores = std::collections::HashMap::new();

        let fts_query = sanitize_fts_query(query);
        if !fts_query.is_empty() {
            let mut stmt = conn.prepare_cached(
                "SELECT memory_id, bm25(fts_role_memories) AS score
                 FROM fts_role_memories
                 WHERE fts_role_memories MATCH ?1 AND role = ?2 AND memory_id IN (SELECT id FROM current_memories WHERE role=?2)
                 ORDER BY score ASC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![fts_query, role, (limit * 3) as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
            })?;
            for row in rows {
                let row = row?;
                candidate_ids.insert(row.0.clone());
                // In SQLite bm25, lower is more relevant (negative or small positive depending on version).
                // Convert to a positive relevance weight.
                let raw_bm25 = row.1;
                let rel = if raw_bm25 <= 0.0 {
                    1.0 + raw_bm25.abs()
                } else {
                    1.0 / (1.0 + raw_bm25)
                };
                fts_scores.insert(row.0, rel);
            }
        }

        // Step 2: Fallback retrieval for CJK text (where unicode61 doesn't segment without spaces)
        let has_cjk = query
            .chars()
            .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
        let cjk_chunks: Vec<String> = if has_cjk {
            query
                .split(|c: char| c.is_whitespace() || c.is_ascii_punctuation())
                .filter(|t| {
                    !t.is_empty() && t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
                })
                .map(|t| t.to_string())
                .collect()
        } else {
            Vec::new()
        };

        for chunk in &cjk_chunks {
            let pattern = format!("%{chunk}%");
            let mut stmt = conn.prepare_cached(
                "SELECT id FROM current_memories
                 WHERE role = ?1 AND (user_prompt LIKE ?2 OR role_response LIKE ?2)
                 ORDER BY last_accessed_at_s DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![role, pattern, limit as i64], |row| {
                row.get::<_, String>(0)
            })?;
            for id in rows {
                let id = id?;
                candidate_ids.insert(id);
            }
        }
        let mut candidates = Vec::new();
        for id in &candidate_ids {
            let entry = self.entry(role, id)?;
            if let Some(entry) = entry {
                let relevance = fts_scores.get(id).copied().unwrap_or(1.0);
                candidates.push((entry, relevance));
            }
        }
        Ok(candidates)
    }
    pub fn entry(&self, role: &str, id: &str) -> rusqlite::Result<Option<RoleMemoryEntry>> {
        self.0
                .prepare_cached(
                    "SELECT id, role, session_id, user_prompt, role_response, created_at_s, last_accessed_at_s, access_count, strength, importance
                     FROM current_memories WHERE id = ?1 AND role = ?2",
                )?
                .query_row(params![id,role], |row| {
                    Ok(RoleMemoryEntry {
                        id: row.get(0)?,
                        role: row.get(1)?,
                        session_id: row.get(2)?,
                        user_prompt: row.get(3)?,
                        role_response: row.get(4)?,
                        created_at_s: row.get(5)?,
                        last_accessed_at_s: row.get(6)?,
                        access_count: row.get(7)?,
                        strength: row.get(8)?,
                        importance: row.get(9)?,
                    })
                })
                .optional()
    }
    pub fn stats(&self, role: &str) -> rusqlite::Result<Vec<MemoryStats>> {
        let conn = self.0;
        let mut stmt = conn.prepare_cached(
            "SELECT id, last_accessed_at_s, strength, access_count, importance
             FROM role_memories WHERE role = ?1",
        )?;

        stmt.query_map(params![role], |row| {
            Ok(MemoryStats {
                id: row.get(0)?,
                last_accessed: row.get(1)?,
                strength: row.get(2)?,
                access_count: row.get(3)?,
                importance: row.get(4)?,
            })
        })?
        .collect()
    }
    pub fn count(&self, role: &str) -> rusqlite::Result<usize> {
        self.0
            .prepare_cached("SELECT COUNT(*) FROM role_memories WHERE role = ?1")?
            .query_row(params![role], |row| row.get(0))
    }
    pub fn delete(&self, id: &str) -> rusqlite::Result<()> {
        self.0
            .prepare_cached("DELETE FROM role_memories WHERE id = ?1")?
            .execute(params![id])?;
        Ok(())
    }
}

#[test]
fn failed_write_rolls_back_both_record_and_search_index() {
    let store = RoleMemoryStore::open_in_memory().unwrap();
    let entry = RoleMemoryEntry {
        id: "repeat".into(),
        role: "developer".into(),
        session_id: None,
        user_prompt: "rollback".into(),
        role_response: "test".into(),
        created_at_s: 1,
        last_accessed_at_s: 1,
        access_count: 1,
        strength: 1.0,
        importance: 1.0,
    };
    let result = store.transaction(|tx| {
        tx.insert(&entry)?;
        assert_eq!(tx.search("developer", "rollback", 1)?.len(), 1);
        tx.insert(&entry)
    });
    assert!(result.is_err());
    store
        .transaction(|tx| {
            assert_eq!(tx.count("developer")?, 0);
            assert!(tx.search("developer", "rollback", 1)?.is_empty());
            Ok(())
        })
        .unwrap();
}
