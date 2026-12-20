//! Local package authoring. No implicit installation or admission.
use std::{
    fs,
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn init(dir: &Path, options: &[String]) -> Result<()> {
    let mut kind = None;
    let mut id = dir.file_name().and_then(|s| s.to_str());
    // SDKs live in the adjacent shared workspace.
    let mut sdk = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../nuo-lib");
    let mut args = options.iter();
    while let Some(flag) = args.next() {
        let arg = args.next().ok_or("missing option value")?.as_str();
        match flag.as_str() {
            "--kind" => kind = Some(arg),
            "--id" => id = Some(arg),
            "--sdk-path" => sdk = arg.into(),
            _ => return Err(format!("unknown option {flag}").into()),
        }
    }
    let id = id
        .filter(|id| nuo_protocol::is_valid_role_id(id))
        .ok_or("invalid plugin ID")?;
    let name = id.replace('-', "_");
    macro_rules! file {
        ($kind:literal,$path:literal) => {
            (
                $path,
                include_str!(concat!("../templates/", $kind, "/", $path, ".in")),
            )
        };
    }
    let files: &[(&str, &str)] = match kind {
        Some("role") => &[file!("role", "role.toml"), file!("role", "prompt.md")],
        Some("provider") => &[
            file!("provider", "provider.toml"),
            file!("provider", "wasm/Cargo.toml"),
            file!("provider", "wasm/src/lib.rs"),
        ],
        Some("tool-stdio") if nuo_protocol::is_valid_tool_name(&name) => &[
            file!("tool-stdio", "tool.toml"),
            file!("tool-stdio", "Cargo.toml"),
            file!("tool-stdio", "src/main.rs"),
        ],
        _ => return Err("use --kind provider|role|tool-stdio".into()),
    };
    let mut output = Vec::new();
    for &(path, text) in files {
        let mut source = text.replace("@ID@", id).replace("@NAME@", &name);
        for (tag, krate) in [("@SDK@", "nuo-provider-sdk"), ("@TOOL@", "nuo-tool-sdk")] {
            if source.contains(tag) {
                let dep = sdk.join("crates").join(krate);
                if !dep.join("Cargo.toml").is_file() {
                    return Err("supply --sdk-path pointing to nuo-lib".into());
                }
                source = source.replace(tag, &serde_json::to_string(&dep.canonicalize()?)?);
            }
        }
        output.push((path, source));
    }
    // Exclusive creation protects an existing project, including symlinks.
    fs::create_dir(dir)?;
    for (path, text) in output {
        let file = dir.join(path);
        fs::create_dir_all(file.parent().ok_or("missing parent")?)?;
        std::io::Write::write_all(&mut fs::File::create_new(file)?, text.as_bytes())?;
    }
    println!("Initialized {id} at {}", dir.display());
    Ok(())
}

pub fn test(dir: &Path, options: &[String]) -> Result<()> {
    let mut hook = None;
    let mut input = serde_json::json!({});
    let mut args = options.iter();
    while let Some(key) = args.next() {
        let value = args.next().ok_or("missing option value")?;
        match key.as_str() {
            "--hook" => hook = Some(value.as_str()),
            "--input" => input = serde_json::from_str(value)?,
            _ => return Err(format!("unknown option {key}").into()),
        }
    }
    let id = dir
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("missing package ID")?;
    let plugin = crate::provider_plugins::load_plugin_package(dir, id)?;
    let hook = hook.ok_or("supply --hook NAME")?;
    let result = crate::provider::test_offline_hook(&plugin, hook, &input)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
