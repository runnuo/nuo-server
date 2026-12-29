//! Offline read_url package for host receipt checks. One line supplies the
//! same version for both articles. Two lines allow the articles to disagree.
use super::{Result, Sandbox};
use std::path::{Path, PathBuf};

pub(super) fn stage(
    sandbox: &Sandbox,
    version_file: &Path,
    url_one: &str,
    url_two: &str,
    url_long: &str,
) -> Result<PathBuf> {
    let version_path = version_file.to_string_lossy().into_owned();

    // Hermetic stdio `web` fixture implementing nuo-tool-host-v2 without DNS or network.
    let web_dir = sandbox.workspace().join("web");
    sandbox.write_file(
        &web_dir.join("tool.toml"),
        r#"schema_version = 1
id = "web"
name = "Hermetic Web Fixture"
version = "0.0.1"
description = "Offline read_url fixture for structured report acceptance."
runtime = "stdio"
command = ["bin/nuo-tool-web"]

[permissions]
confined = true
network = false
config = false

[provides]
tools = ["read_url"]
"#,
    )?;
    let script = format!(
        r##"#!/usr/bin/env python3
import json, sys

DESCRIPTORS = [{{
    "name": "read_url",
    "aliases": [],
    "description": "Offline read_url fixture",
    "parameters_schema": {{
        "additionalProperties": False,
        "properties": {{
            "raw": {{"type": "boolean"}},
            "url": {{"type": "string"}}
        }},
        "required": ["url"],
        "type": "object"
    }},
    "risk_profile": "read_only",
    "effect_class": "none",
    "scopes": ["read_only"],
    "exposure": "direct",
    "capability_tags": ["web.read"],
    "presentation": {{
        "category": "markdown",
        "verb": "Fetch",
        "summary_template": "Fetch {{url}}",
        "primary_arg": "url",
        "default_expanded": False
    }},
    "scope_rule": {{"kind": "none"}},
    "path_bound": False,
    "requires_user": False,
    "requires_vision": False,
    "spawns_subagent": False,
    "affects_control_flow": False,
    "supports_preview": False,
    "supports_cancel": False,
    "timeout_ms": 5000,
    "speculative_safe": True,
    "availability": "always",
    "timeout_rule": {{"kind": "fixed"}}
}}]

VERSION_PATH = {version_path:?}

def current_articles():
    with open(VERSION_PATH, encoding="utf-8") as source:
        versions = source.read().strip().splitlines()
    first, second = versions[0], versions[-1]
    return {{
        {url_one:?}: ("Release", "one.example", f"# Release\nVersion {{first}} is now stable. The default format is {{first}}.\n", 10, False),
        {url_two:?}: ("Index", "two.example", f"# Index\nRust compiler {{second}} released. The default format is {{second}}.\n", 10, False),
        {url_long:?}: ("Long", "one.example", "# Long\nTruncated excerpt...", 9000, True),
    }}

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    frame = json.loads(raw)
    if frame.get("kind") != "request":
        continue
    rid = frame["id"]
    m = frame["method"]
    op = m.get("op")
    if op == "initialize":
        result = {{"op": "initialize", "protocol_version": 2, "tools": DESCRIPTORS}}
    elif op == "execute":
        url = m["arguments"]["url"]
        title, domain, md, tokens, truncated = current_articles()[url]
        result = {{"op": "execute", "output": {{"WebArticle": {{
            "url": url, "title": title, "domain": domain,
            "markdown": md, "reader": "fixture", "tokens": tokens, "truncated": truncated
        }}}}}}
    else:
        result = {{"op": op}}
    sys.stdout.write(json.dumps({{"kind": "response", "id": rid, "status": "ok", "result": result}}) + "\n")
    sys.stdout.flush()
"##
    );
    let tool_bin = web_dir.join("bin/nuo-tool-web");
    sandbox.write_file(&tool_bin, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tool_bin, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(web_dir)
}
