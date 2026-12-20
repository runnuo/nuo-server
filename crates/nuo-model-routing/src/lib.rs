//! Server connection profiles, authentication, discovery and route construction.
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, unsafe_code)
)]

pub mod adapters;
pub mod auth;
pub mod catalog;
pub mod credentials;
pub mod effort_ladders;
pub mod factory;
pub mod routing;
pub mod spec;
pub use catalog::{
    CatalogDiscovery, CatalogSignature, CatalogSigning, RemoteCatalogOptions, RemoteCatalogRequest,
    RemoteCatalogUpdate, build_catalog_signer, catalog_root_for_connection, fetch_remote_catalog,
    register_catalog_discovery, register_catalog_signer_builder,
};
pub use credentials::{
    CredentialHost, CredentialSession, CredentialStore, CredentialStoreError, DeviceIdentity,
    FileCredentialStore, FileDeviceIdentity, InMemoryCredentialStore, PerProcessIdentity, TokenSet,
};
pub use factory::{
    ProviderFactory, build_credential_source, build_provider_for_channel, register_provider_factory,
};
pub use spec::{
    DisplayPolicy, HeaderList, ModelIdList, ModelProtocolList, ModelProviderSpec, QuotaPort,
    endpoint_for, model_provider_spec, model_provider_spec_from_manifest, plugin_provider_spec,
    provider_catalog_specs, register_user_declared_provider, sync_provider_plugin_specs,
    sync_user_declared_providers, user_declared_provider_spec,
};

pub use auth::*;
