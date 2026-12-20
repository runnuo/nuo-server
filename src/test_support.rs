use nuo_model_routing::sync_user_declared_providers;
include!("../tests/fixtures/providers.rs");

pub(crate) fn database() -> nuo_persistence::db::PersistenceHandle {
    nuo_persistence::db::PersistenceHandle::for_instance(&nuo_host::paths::get(), None)
}
#[cfg(test)]
pub(crate) fn sandboxed_paths() -> (nuo_host::paths::TestDirsGuard, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dirs = nuo_host::paths::Dirs {
        config_dir: tmp.path().join("config"),
        data_dir: tmp.path().join("data"),
        state_dir: tmp.path().join("state"),
        cache_dir: tmp.path().join("cache"),
        runtime_dir: None,
    };
    (nuo_host::paths::TestDirsGuard::install(dirs), tmp)
}
