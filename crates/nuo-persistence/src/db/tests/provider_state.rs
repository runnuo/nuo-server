//! Host-owned Provider Plugin conversation state.

use super::*;

fn scope(connection: &str, thread: &str) -> nuo_protocol::ProviderStateScope {
    nuo_protocol::ProviderStateScope {
        provider_id: "google-antigravity".to_string(),
        connection: connection.to_string(),
        thread: thread.to_string(),
    }
}

/// What a surface stores on one turn is what it reads on the next, and the row
/// carries the full scope rather than only the key: two conversations of the
/// same plugin must never see each other's ledger.
#[test]
fn provider_state_round_trips_within_its_scope_only() {
    let engine = DatabaseEngine::open_in_memory().unwrap();
    let mine = scope("work", "thread-a");

    assert_eq!(
        crate::db::provider_state::get(&engine.conn, &mine, "sessionId").unwrap(),
        None
    );
    crate::db::provider_state::set(&engine.conn, &mine, "sessionId", "-3750763034362895579")
        .unwrap();
    assert_eq!(
        crate::db::provider_state::get(&engine.conn, &mine, "sessionId").unwrap(),
        Some("-3750763034362895579".to_string())
    );

    // An overwrite replaces rather than appends.
    crate::db::provider_state::set(&engine.conn, &mine, "sessionId", "-1").unwrap();
    assert_eq!(
        crate::db::provider_state::get(&engine.conn, &mine, "sessionId").unwrap(),
        Some("-1".to_string())
    );

    // A sibling conversation, another connection, and another plugin are all
    // separate namespaces.
    for other in [
        scope("work", "thread-b"),
        scope("personal", "thread-a"),
        nuo_protocol::ProviderStateScope {
            provider_id: "qoder".to_string(),
            ..mine.clone()
        },
    ] {
        assert_eq!(
            crate::db::provider_state::get(&engine.conn, &other, "sessionId").unwrap(),
            None,
            "state leaked across scope {other:?}"
        );
    }
}

/// Forgetting a conversation drops every key it accumulated for one plugin, and
/// only that plugin's keys.
#[test]
fn deleting_a_conversation_scope_drops_only_that_plugins_keys() {
    let engine = DatabaseEngine::open_in_memory().unwrap();
    let mine = scope("work", "thread-a");
    let sibling_plugin = nuo_protocol::ProviderStateScope {
        provider_id: "qoder".to_string(),
        ..mine.clone()
    };
    for scope in [&mine, &sibling_plugin] {
        crate::db::provider_state::set(&engine.conn, scope, "sessionId", "s").unwrap();
        crate::db::provider_state::set(&engine.conn, scope, "cascade", "c").unwrap();
    }

    let removed = crate::db::provider_state::delete_scope(&engine.conn, &mine).unwrap();
    assert_eq!(removed, 2, "both keys of the forgotten conversation go");
    assert_eq!(
        crate::db::provider_state::get(&engine.conn, &mine, "sessionId").unwrap(),
        None
    );
    assert_eq!(
        crate::db::provider_state::get(&engine.conn, &sibling_plugin, "sessionId").unwrap(),
        Some("s".to_string()),
        "another plugin's state on the same conversation survives"
    );
}
