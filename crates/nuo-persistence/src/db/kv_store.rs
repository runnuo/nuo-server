//! Key-value storage implementation against SQLite `kv_store`.
//!
//! Provides flat string KV, prefix search, and typed JSON serialization/deserialization.
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde::Deserialize;

/// Set (or overwrite) a key in the unified KV store.
pub(crate) fn set_kv(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO kv_store (key, value, updated_at) VALUES (?1, ?2, strftime('%s','now')) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )?
    .execute(params![key, value])?;
    Ok(())
}

/// One conditional statement per operation. The comparison and update share
/// a SQLite write lock, including when another connection races this writer.
pub(crate) fn compare_exchange_kv(
    conn: &Connection,
    key: &str,
    expected: Option<&str>,
    value: &str,
) -> Result<bool> {
    let changed = match expected {
        None => conn.prepare_cached(
            "INSERT INTO kv_store (key, value, updated_at) VALUES (?1, ?2, strftime('%s','now')) \
             ON CONFLICT(key) DO NOTHING",
        )?.execute(params![key, value])?,
        Some(expected) => conn.prepare_cached(
            "UPDATE kv_store SET value = ?2, updated_at = strftime('%s','now') \
             WHERE key = ?1 AND value = ?3 COLLATE BINARY",
        )?.execute(params![key, value, expected])?,
    };
    Ok(changed == 1)
}

/// Atomically CAS `key`, write evicted archive entries, and enforce a prefix
/// retention cap inside one SQLite transaction. A CAS mismatch rolls back all
/// archive writes and prunes.
pub(crate) fn compare_exchange_kv_with_archive(
    conn: &Connection,
    key: &str,
    expected: Option<&str>,
    value: &str,
    archive_entries: &[(String, String)],
    prune: Option<(&str, usize)>,
) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    if !compare_exchange_kv(&tx, key, expected, value)? {
        return Ok(false);
    }
    for (k, v) in archive_entries {
        set_kv(&tx, k, v)?;
    }
    if let Some((prefix, keep)) = prune {
        let existing = kv_keys_with_prefix(&tx, prefix)?;
        if existing.len() > keep {
            for old_key in &existing[..existing.len() - keep] {
                delete_kv(&tx, old_key)?;
            }
        }
    }
    tx.commit()?;
    Ok(true)
}

/// Fetch a key from the unified KV store.
pub(crate) fn get_kv(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.prepare_cached("SELECT value FROM kv_store WHERE key = ?1")?
        .query_row(params![key], |row| row.get(0))
        .optional()
}

/// Delete a key from the unified KV store.
pub(crate) fn delete_kv(conn: &Connection, key: &str) -> Result<bool> {
    let affected = conn
        .prepare_cached("DELETE FROM kv_store WHERE key = ?1")?
        .execute(params![key])?;
    Ok(affected > 0)
}

/// The binary primary key orders a literal prefix range contiguously. Seek
/// to its lower bound and stop at the first nonmatch. LIKE would treat
/// underscores and percent signs as wildcards and fold ASCII case.
pub(crate) fn kv_with_prefix(conn: &Connection, prefix: &str) -> Result<Vec<(String, String)>> {
    let mut stmt =
        conn.prepare_cached("SELECT key, value FROM kv_store WHERE key >= ?1 ORDER BY key")?;
    let mut rows = stmt.query([prefix])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        if !key.starts_with(prefix) {
            break;
        }
        entries.push((key, row.get(1)?));
    }
    Ok(entries)
}

/// Literal, case-sensitive key-only prefix scan in ascending binary key order.
/// Uses the primary key B-tree index without reading values or LIKE wildcards.
pub(crate) fn kv_keys_with_prefix(conn: &Connection, prefix: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached("SELECT key FROM kv_store WHERE key >= ?1 ORDER BY key")?;
    let mut rows = stmt.query([prefix])?;
    let mut keys = Vec::new();
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        if !key.starts_with(prefix) {
            break;
        }
        keys.push(key);
    }
    Ok(keys)
}

/// List keys with a literal, case-sensitive prefix, ordered descending.
pub(crate) fn list_kv_keys_with_prefix(conn: &Connection, prefix: &str) -> Result<Vec<String>> {
    let mut keys = kv_keys_with_prefix(conn, prefix)?;
    keys.reverse();
    Ok(keys)
}

/// Retrieve and deserialize a JSON value from `kv_store`.
pub(crate) fn get_json<T: for<'de> Deserialize<'de>>(
    conn: &Connection,
    key: &str,
) -> Result<Option<T>> {
    get_kv(conn, key)?
        .as_deref()
        .map(|raw| {
            serde_json::from_str(raw).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(err),
                )
            })
        })
        .transpose()
}
