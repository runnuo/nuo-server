//! Bridge from [`nuo_authorization::PermissionBackend`] to [`nuo_persistence::db::PersistenceHandle`].
//!
//! Keeps `nuo-authorization` free of a direct `nuo-persistence` dependency while
//! routing all durable permission rules through `nuo.db`.
use std::collections::HashMap;

use nuo_authorization::{
    LoadedPermissionRules, PermissionBackend, PermissionRule, PermissionScopeKey,
};
use nuo_persistence::db::PersistenceHandle;
use nuo_persistence::db::permissions::{PermissionRuleEffect, PermissionScopeTarget};

/// SQLite-backed permission backend operating through a [`PersistenceHandle`].
#[derive(Clone)]
pub struct SqlitePermissionBackend {
    handle: PersistenceHandle,
}

impl SqlitePermissionBackend {
    pub fn new(handle: PersistenceHandle) -> Self {
        Self { handle }
    }

    fn target(key: &PermissionScopeKey) -> PermissionScopeTarget {
        PermissionScopeTarget::from_role_and_workspace(
            key.role_id.clone(),
            key.workspace_root.as_deref(),
        )
    }
}

impl PermissionBackend for SqlitePermissionBackend {
    fn load(&self, key: &PermissionScopeKey) -> Result<LoadedPermissionRules, String> {
        let target = Self::target(key);
        let rows = self
            .handle
            .load_permission_rules_blocking(&target)
            .map_err(|err| err.to_string())?;
        // Rows arrive ordered `global` first, then `workspace`, so a workspace
        // row naturally overrides a global row for the same `(tool, scope)`.
        let mut resolved: HashMap<PermissionRule, PermissionRuleEffect> = HashMap::new();
        for row in rows {
            resolved.insert(
                PermissionRule {
                    tool: row.tool,
                    scope: row.scope,
                },
                row.effect,
            );
        }
        let mut loaded = LoadedPermissionRules::default();
        for (rule, effect) in resolved {
            match effect {
                PermissionRuleEffect::Allow => loaded.allow.push(rule),
                PermissionRuleEffect::Revoked => loaded.revoked.push(rule),
            }
        }
        Ok(loaded)
    }

    fn upsert_allow(&self, key: &PermissionScopeKey, rule: &PermissionRule) -> Result<(), String> {
        let target = Self::target(key);
        self.handle
            .upsert_permission_rule_blocking(
                target,
                rule.tool.clone(),
                rule.scope.clone(),
                PermissionRuleEffect::Allow,
            )
            .map_err(|err| err.to_string())
    }

    fn revoke(&self, key: &PermissionScopeKey, rule: &PermissionRule) -> Result<(), String> {
        let target = Self::target(key);
        self.handle
            .upsert_permission_rule_blocking(
                target,
                rule.tool.clone(),
                rule.scope.clone(),
                PermissionRuleEffect::Revoked,
            )
            .map_err(|err| err.to_string())
    }

    fn clear_all(
        &self,
        key: &PermissionScopeKey,
        active_rules: &[PermissionRule],
    ) -> Result<(), String> {
        let target = Self::target(key);
        let pairs: Vec<(String, String)> = active_rules
            .iter()
            .map(|r| (r.tool.clone(), r.scope.clone()))
            .collect();
        self.handle
            .clear_permission_rules_blocking(target, pairs)
            .map_err(|err| err.to_string())
    }

    fn touch_last_used(&self, key: &PermissionScopeKey, rule: &PermissionRule) {
        let target = Self::target(key);
        self.handle.try_touch_permission_rule_last_used(
            target,
            rule.tool.clone(),
            rule.scope.clone(),
        );
    }
}

#[tokio::test]
async fn sqlite_grants_are_scoped_and_revocation_survives_rebinding() {
    let tmp = tempfile::tempdir().unwrap();
    let db = PersistenceHandle::spawn(tmp.path().join("nuo.db"), None);
    let key = PermissionScopeKey {
        role_id: "developer".into(),
        workspace_root: Some(tmp.path().into()),
    };
    let rule = PermissionRule {
        tool: "write".into(),
        scope: "file".into(),
    };
    let backend = || SqlitePermissionBackend::new(db.clone());
    backend().upsert_allow(&key, &rule).unwrap();
    assert_eq!(backend().load(&key).unwrap().allow, vec![rule.clone()]);
    for other in [
        PermissionScopeKey {
            role_id: "ops".into(),
            ..key.clone()
        },
        PermissionScopeKey {
            workspace_root: Some(tmp.path().join("other")),
            ..key.clone()
        },
    ] {
        assert!(backend().load(&other).unwrap().allow.is_empty());
    }
    backend().revoke(&key, &rule).unwrap();
    assert_eq!(backend().load(&key).unwrap().revoked, vec![rule]);
}
