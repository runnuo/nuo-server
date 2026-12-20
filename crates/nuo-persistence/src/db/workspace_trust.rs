//! Relational workspace trust grants (`[INV-SEC-31]`).
//!
//! One row per decided asset domain, and **one statement per decision**.
//!
//! ## Why this table exists
//!
//! Trust used to be a serialized map under a single `kv_store` key. Every
//! decision — grant, refuse, revoke — read the whole map, mutated one entry, and
//! wrote the whole map back (`WorkspaceSecurityStore::trust_domains` and
//! friends). The single-writer actor serialized the *writes*, so two concurrent
//! approvals each succeeded and one of them vanished: the classic lost-update
//! anomaly. fixed exactly this for permission rules one table over
//! and the security store, which is the more dangerous of the two, kept the
//! pattern.
//!
//! [INV-SEC-31] is therefore enforced structurally rather than by a lock: the
//! mutation surface here is `upsert_*` and `delete_*`, each of which is one SQL
//! statement. There is no `save(state)` and no `load_for_update`, so a caller
//! *cannot* express a read-modify-write even by accident.
//!
//! ## What this module is not
//!
//! It is not the trust state machine. `Changed` vs `Trusted` vs `Expired` is a
//! comparison between a stored `digest`/`expires_at_s` and the bytes on disk, and
//! it lives in `workspace_security.rs` where the inventory and the digest
//! construction are. This module stores decisions and returns rows; it decides
//! nothing.
//!
//! [INV-SEC-31]: see the security model reference (`nuo-server/docs/reference/security.md`).

use rusqlite::{Connection, Result, params};

use nuo_trust::{StoredTrustGrant, TrustEffect};

/// Record one decision, replacing any previous decision for the same domain.
///
/// One `UPSERT`, so two concurrent decisions for different domains both land and
/// two for the same domain resolve to the later one — never a lost update.
pub(crate) fn upsert_grant(
    conn: &Connection,
    workspace_key: &str,
    domain: &str,
    effect: TrustEffect,
    digest: &str,
    expires_at_s: u64,
    decided_at_s: u64,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO workspace_trust_grants (
             workspace_key, domain, effect, digest, expires_at_s, decided_at_s
         )
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(workspace_key, domain) DO UPDATE SET
             effect       = excluded.effect,
             digest       = excluded.digest,
             expires_at_s = excluded.expires_at_s,
             decided_at_s = excluded.decided_at_s",
    )?
    .execute(params![
        workspace_key,
        domain,
        effect.as_str(),
        digest,
        expires_at_s as i64,
        decided_at_s as i64,
    ])?;
    Ok(())
}

/// Read every decision for one workspace.
///
/// A single `SELECT`, and it never writes — `[INV-SEC-21]` in the security model, which the
/// old `read_state` violated by importing a legacy JSON file *inside a read*.
pub(crate) fn load_grants(conn: &Connection, workspace_key: &str) -> Result<Vec<StoredTrustGrant>> {
    let mut stmt = conn.prepare_cached(
        "SELECT domain, effect, digest, expires_at_s, decided_at_s
           FROM workspace_trust_grants
          WHERE workspace_key = ?1
          ORDER BY domain ASC",
    )?;
    let rows = stmt.query_map(params![workspace_key], |row| {
        let effect: String = row.get(1)?;
        Ok(StoredTrustGrant {
            domain: row.get(0)?,
            // An unknown effect is a row this binary cannot interpret; surfacing
            // it as `Denied` fails closed rather than silently granting.
            effect: TrustEffect::parse(&effect).unwrap_or(TrustEffect::Denied),
            digest: row.get(2)?,
            expires_at_s: row.get::<_, i64>(3)?.max(0) as u64,
            decided_at_s: row.get::<_, i64>(4)?.max(0) as u64,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Revoke every decision for one workspace. One statement.
pub(crate) fn delete_workspace(conn: &Connection, workspace_key: &str) -> Result<bool> {
    let affected = conn
        .prepare_cached("DELETE FROM workspace_trust_grants WHERE workspace_key = ?1")?
        .execute(params![workspace_key])?;
    Ok(affected > 0)
}

pub(crate) fn delete_domain(conn: &Connection, key: &str, domain: &str) -> Result<bool> {
    let affected = conn
        .prepare_cached(
            "DELETE FROM workspace_trust_grants WHERE workspace_key = ?1 AND domain = ?2",
        )?
        .execute(params![key, domain])?;
    Ok(affected > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        super::super::migrations::open_in_memory_for_tests().expect("migrated in-memory db")
    }

    #[test]
    fn deleting_a_domain_preserves_siblings_and_other_scopes() {
        let db = conn();
        for (scope, id) in [("tools", "fs"), ("tools", "ast"), ("roles", "fs")] {
            upsert_grant(&db, scope, id, TrustEffect::Granted, "digest", 99, 1).unwrap();
        }
        assert!(delete_domain(&db, "tools", "fs").unwrap());
        assert!(!delete_domain(&db, "tools", "fs").unwrap());
        let tools = load_grants(&db, "tools").unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].domain, "ast");
        assert_eq!(load_grants(&db, "roles").unwrap().len(), 1);
    }

    #[test]
    fn a_decision_is_one_upsert_and_reads_back() {
        let conn = conn();
        upsert_grant(&conn, "ws-a", "skills", TrustEffect::Granted, "d1", 99, 1).expect("grant");
        let rows = load_grants(&conn, "ws-a").expect("read");
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.effect, TrustEffect::Granted);
        assert_eq!(row.digest, "d1");
        assert_eq!(row.expires_at_s, 99);
    }

    #[test]
    fn a_second_decision_replaces_the_first_without_losing_a_sibling() {
        let conn = conn();
        upsert_grant(&conn, "ws-a", "skills", TrustEffect::Granted, "d1", 99, 1).unwrap();
        upsert_grant(&conn, "ws-a", "hooks", TrustEffect::Granted, "h1", 99, 2).unwrap();
        // The second decision on `skills` must not disturb `hooks`.
        upsert_grant(&conn, "ws-a", "skills", TrustEffect::Denied, "d2", 0, 3).unwrap();

        let rows = load_grants(&conn, "ws-a").expect("read");
        assert_eq!(rows.len(), 2);
        let skills = rows.iter().find(|r| r.domain == "skills").expect("skills");
        let hooks = rows.iter().find(|r| r.domain == "hooks").expect("hooks");
        assert_eq!(skills.effect, TrustEffect::Denied);
        assert_eq!(skills.digest, "d2");
        assert_eq!(hooks.effect, TrustEffect::Granted);
        assert_eq!(hooks.digest, "h1");
    }

    /// `[INV-SEC-31]`: the shape that loses an update. Two decisions on
    /// *different* domains, interleaved as two connections would interleave
    /// them, both survive. Under the old whole-map overwrite the second write
    /// carried the first write's absence.
    #[test]
    fn concurrent_decisions_on_different_domains_both_survive() {
        let conn = conn();
        // Both "callers" read nothing first, then write. Each write is one
        // statement, so no read is involved and nothing can be stale.
        upsert_grant(&conn, "ws-a", "mcp", TrustEffect::Granted, "m1", 10, 1).unwrap();
        upsert_grant(
            &conn,
            "ws-a",
            "instructions",
            TrustEffect::Granted,
            "i1",
            10,
            1,
        )
        .unwrap();

        let rows = load_grants(&conn, "ws-a").expect("read");
        assert_eq!(rows.len(), 2, "both concurrent decisions must survive");
    }

    #[test]
    fn revoking_a_workspace_is_one_statement_and_leaves_siblings_alone() {
        let conn = conn();
        upsert_grant(&conn, "ws-a", "skills", TrustEffect::Granted, "d1", 9, 1).unwrap();
        upsert_grant(&conn, "ws-b", "skills", TrustEffect::Granted, "d1", 9, 1).unwrap();

        assert!(delete_workspace(&conn, "ws-a").expect("revoke"));
        assert!(load_grants(&conn, "ws-a").unwrap().is_empty());
        assert_eq!(load_grants(&conn, "ws-b").unwrap().len(), 1);
        assert!(!delete_workspace(&conn, "ws-a").expect("idempotent"));
    }

    /// The schema refuses an effect this binary cannot interpret, so the bad
    /// row cannot be created through SQL at all.
    ///
    /// This is the *first* line of defence. `load_grants`'s
    /// `unwrap_or(TrustEffect::Denied)` is the second, for a database whose bytes
    /// were altered outside any SQL path — belt and braces, and failing closed
    /// is the only acceptable direction for either.
    #[test]
    fn an_uninterpretable_effect_is_refused_by_the_schema() {
        let conn = conn();
        let error = conn
            .execute(
                "INSERT INTO workspace_trust_grants
                    (workspace_key, domain, effect, digest, expires_at_s, decided_at_s)
                 VALUES ('ws-a', 'skills', 'granted-but-corrupt', 'd', 0, 0)",
                [],
            )
            .expect_err("the CHECK constraint must refuse an unknown effect");
        assert!(
            error.to_string().to_lowercase().contains("check"),
            "refusal must come from the CHECK constraint, not something else: {error}"
        );
    }
}
