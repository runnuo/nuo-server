//! Icons are opaque package assets. Never resolve a publisher-supplied URI.
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path};

pub(crate) fn parse(bytes: &[u8]) -> Result<nuo_protocol::extension::ExtensionMetadata, String> {
    let raw = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let metadata: nuo_protocol::extension::ExtensionMetadata =
        toml::from_str(raw).map_err(|e| e.to_string())?;
    metadata.validate()?;
    Ok(metadata)
}

pub(crate) fn icon(dir: &Path) -> Result<Vec<u8>, String> {
    const LIMIT: u64 = 256 * 1024;
    let path = dir.join("icon.png");
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= LIMIT)
    {
        return Err("expected a regular icon.png up to 256 KiB".into());
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(LIMIT + 1).read_to_end(&mut data))
        .map_err(|e| format!("reading icon.png: {e}"))?;
    if data.len() as u64 > LIMIT || !data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("invalid icon.png size or PNG signature".into());
    }
    Ok(data)
}

pub(crate) fn hash_icon(hash: &mut Sha256, dir: &Path) -> Result<(), String> {
    let bytes = icon(dir)?;
    hash.update(b"\0icon.png\0");
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
    Ok(())
}
