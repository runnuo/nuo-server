//! Recheck owner decisions at credential resolution, including on retries and
//! on providers retained by an already open conversation.
use super::plugin_database;
use futures::future::BoxFuture;
use nuo_persistence::db::PersistenceHandle;
use nuo_plugin_host::provider_plugins::{ProviderPluginRegistry, provider_plugin_revoked};
use nuo_protocol::{CredentialSource, ResolvedAuth, SecretString};
use std::sync::Arc;

const CHANGED: &str = "provider plugin removed or changed";
const UNAVAILABLE: &str = "provider plugin authorization unavailable";

pub(super) fn bind(id: &str, source: Arc<dyn CredentialSource>) -> Arc<dyn CredentialSource> {
    let Some(spec) = nuo_model_routing::model_provider_spec(id)
        .filter(|spec| nuo_model_routing::plugin_provider_spec(&spec.id).is_some())
    else {
        return source;
    };
    let snapshot = ProviderPluginRegistry::snapshot().unwrap_or_default();
    Arc::new(ChatCredentials::capture(&spec, &snapshot, source))
}

#[derive(Clone, Debug)]
pub(super) struct ChatCredentials {
    id: String,
    digest: Option<String>,
    source: Arc<dyn CredentialSource>,
}

impl ChatCredentials {
    pub(super) fn capture(
        spec: &nuo_model_routing::ModelProviderSpec,
        snapshot: &ProviderPluginRegistry,
        source: Arc<dyn CredentialSource>,
    ) -> Self {
        // Discovery publishes the package snapshot just before the route specs.
        // A partially refreshed pair must never authorize a stale endpoint.
        let digest = snapshot
            .plugins
            .get(spec.id.as_ref())
            .filter(|p| {
                p.manifest.root_url == spec.root_url
                    && p.manifest
                        .protocol_roots
                        .iter()
                        .map(|r| (r.protocol, r.root_url.as_str()))
                        .eq(spec
                            .protocol_roots
                            .iter()
                            .map(|(protocol, root)| (*protocol, root.as_ref())))
            })
            .map(|p| p.content_digest.clone());
        Self {
            id: spec.id.to_string(),
            digest,
            source,
        }
    }

    pub(super) fn authorize(
        &self,
        db: &PersistenceHandle,
        registry: &ProviderPluginRegistry,
    ) -> Result<(), String> {
        let plugin = registry
            .plugins
            .get(&self.id)
            .filter(|p| Some(&p.content_digest) == self.digest.as_ref())
            .ok_or(CHANGED)?;
        // Elevated hooks retain their independent, digest-bound admission.
        if provider_plugin_revoked(db, plugin)? {
            return Err("provider plugin revoked".into());
        }
        Ok(())
    }

    async fn check(&self) -> Result<(), String> {
        let revision = self.clone();
        tokio::task::spawn_blocking(move || {
            revision.authorize(&plugin_database(), &ProviderPluginRegistry::load())
        })
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    fn checked<'a>(
        &'a self,
        fetch: impl FnOnce() -> BoxFuture<'a, Result<ResolvedAuth, String>> + Send + 'a,
    ) -> BoxFuture<'a, Result<ResolvedAuth, String>> {
        Box::pin(async move {
            // An OAuth refresh can itself contact a remote service.
            if self.is_negotiated() {
                self.check().await?;
            }
            let auth = fetch().await?;
            self.check().await?;
            Ok(auth)
        })
    }
}

impl CredentialSource for ChatCredentials {
    fn resolve_auth(&self) -> BoxFuture<'_, Result<ResolvedAuth, String>> {
        self.checked(|| self.source.resolve_auth())
    }

    fn force_refresh(&self) -> BoxFuture<'_, Result<ResolvedAuth, String>> {
        self.checked(|| self.source.force_refresh())
    }

    fn force_refresh_after_rejection<'a>(
        &'a self,
        rejected: &'a SecretString,
    ) -> BoxFuture<'a, Result<ResolvedAuth, String>> {
        self.checked(move || self.source.force_refresh_after_rejection(rejected))
    }

    fn is_negotiated(&self) -> bool {
        self.source.is_negotiated()
    }

    fn is_ready(&self) -> bool {
        self.source.is_ready()
    }
}
