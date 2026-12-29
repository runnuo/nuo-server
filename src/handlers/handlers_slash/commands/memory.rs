use super::super::record::record_command;
use nuo_protocol::{AgentMemoryWrite, CommandResult};

pub(crate) async fn memory(
    session: &nuo_persistence::thread::ThreadSession,
    resp_tx: &tokio::sync::mpsc::UnboundedSender<nuo_protocol::AgentResponse>,
    args: &str,
) {
    let result = async {
        let (id, m, root) = session.role_binding().await.ok_or("No active role.")?;
        let key = crate::composition::retrieval::scope(&m, &id, root.as_deref())
            .ok_or("Memory unavailable in this scope.")?;
        let policy = m
            .memory
            .filter(|p| p.profile)
            .ok_or("This role has no personal profile.")?;
        let dirs = nuo_host::paths::get();
        let args = args.to_owned();
        tokio::task::spawn_blocking(move || {
            crate::memory::dialogue::DialogueMemory::open(&dirs, &m.role_id)?.manage(
                &key,
                &args,
                policy.write == AgentMemoryWrite::Turn,
            )
        })
        .await
        .map_err(|e| e.to_string())?
    }
    .await;
    // Never copy a saved value into the durable command ledger.
    record_command(
        session,
        resp_tx,
        "memory",
        super::super::dispatch::memory_verb(args),
        CommandResult::Text(result.unwrap_or_else(|e: String| format!("Memory: {e}"))),
    )
    .await;
}
