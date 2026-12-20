// Unit tests need validated declarations only. Integration tests load actual packages.
use nuo_protocol::ProviderPluginManifest;
use std::{fs, path::Path, sync::OnceLock};

pub(crate) fn manifests(fixtures: &str) -> &'static [ProviderPluginManifest] {
    static MANIFESTS: OnceLock<Vec<ProviderPluginManifest>> = OnceLock::new();
    MANIFESTS.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(fixtures).join("providers");
        let mut manifests = Vec::new();
        for entry in fs::read_dir(root).unwrap() {
            let dir = entry.unwrap().path();
            let path = dir.join("provider.toml");
            if !path.is_file() {
                continue;
            }
            let id = dir.file_name().unwrap().to_str().unwrap();
            let mut manifest: ProviderPluginManifest =
                toml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            manifest
                .validate(id)
                .unwrap_or_else(|error| panic!("{id}: {error}"));
            manifests.push(manifest);
        }
        manifests.sort_by(|a, b| a.id.cmp(&b.id));
        assert!(!manifests.is_empty());
        manifests
    })
}

pub(crate) fn register_mock_provider(
    id: &'static str,
    base_url: &str,
    protocol: nuo_protocol::WireProtocol,
    models: &'static [&'static str],
    catalog_protocol: nuo_protocol::CatalogShape,
) {
    let mut store = nuo_persistence::model_providers::ModelProviders::load();
    store.set_provider(
        id,
        nuo_persistence::model_providers::UserDeclaredProvider {
            label: Some(id.to_string()),
            root_url: base_url.to_string(),
            default_protocol: Some(protocol),
            user_agent: None,
            headers: None,
            session_headers: None,
            realm_headers: None,
            api_key_env: None,
            catalog: Some(nuo_protocol::RemoteCatalogSource::Endpoint(
                catalog_protocol,
            )),
            dialect: None,
            protocol_roots: vec![],
            catalog_root_url: None,
            prompt_cache: None,
            retry_profile: None,
        },
    );
    store.get_or_create_mut(id).include = models
        .iter()
        .map(|id| nuo_protocol::DeclaredModel {
            id: id.to_string(),
            ..Default::default()
        })
        .collect();
    nuo_persistence::model_providers::ModelProviders::save(&store).unwrap();
    sync_user_declared_providers(
        &nuo_persistence::model_providers::ModelProviders::load(),
    )
    .unwrap();
}
