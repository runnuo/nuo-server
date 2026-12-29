//! Resolve a live or dormant thread without starting a new agent.
use super::ThreadRegistry;
use crate::memory::lifecycle::{self, UNBOUND};
use nuo_protocol::knowledge::memory::{Reply, Request};

/// Called only after the transport has authenticated the local owner.
pub(crate) async fn manage(registry: &ThreadRegistry, request: Request) -> Result<Reply, String> {
    request.validate()?;
    let live = match registry.get(request.session()).await {
        Some(thread) => Some(thread.session.role_binding().await.ok_or(UNBOUND)?),
        None => None,
    };
    let storage = registry.storage.clone();
    let dirs = nuo_host::paths::get();
    tokio::task::spawn_blocking(move || {
        let binding = match live {
            Some(binding) => binding,
            // A single reader pins one catalog snapshot. Looking up a dormant
            // thread neither loads its transcript nor starts an agent.
            None => storage
                .database()?
                .with_reader(|reader| {
                    let id = request.session();
                    let Some(manifest) = reader.lookup_session_manifest(id)? else {
                        return Ok(None);
                    };
                    let Some((workspace, _)) = reader.lookup_session_workspace(id)? else {
                        return Ok(None);
                    };
                    Ok(Some((id.to_owned(), manifest, workspace.map(|w| w.root))))
                })
                .map_err(|e| e.to_string())?
                .ok_or(UNBOUND)?,
        };
        lifecycle::execute(&dirs, &binding, &request)
    })
    .await
    .map_err(|e| e.to_string())?
}
