//! Sources covered by server workspace attestation.
use nuo_protocol::TrustDomain;
/// Every file whose contents are injected into the model's system prompt as
/// "project rules", in load order.
///
/// The **single** definition, shared by the loader
/// (`nuo_server::workspace::context::loader::load_project_rules`) and the attestation digest
/// (`crate::security::workspace`). These used to be two independent
/// lists, and they had drifted: the loader read three files while the digest
/// covered only `AGENTS.md`, so a trusted workspace could have `.cursorrules` and
/// `.windsurfrules` injected into the prompt without either ever being
/// attested — the exact prompt-injection-by-clone hazard the trust gate exists
/// to prevent. Sharing the constant makes the two impossible to separate.
pub const PROJECT_RULE_FILES: &[&str] = &["AGENTS.md", ".cursorrules", ".windsurfrules"];

/// Repository-owned scoped instruction directory.
pub const PROJECT_INSTRUCTIONS_DIR: &str = ".nuo/instructions";

/// One admitted source: a [`TrustDomain`] and the project-relative paths it reads.
///
/// The inventory is data rather than a `match` arm so the governance check can
/// walk it and compare it against what the build actually reads
/// (`[INV-SEC-18]`). Editing one table entry is the only change that can change
/// what a domain covers. Every [`TrustDomain`] has exactly one entry (1:1).
#[derive(Debug, Clone, Copy)]
pub struct AssetSource {
    /// Which trust domain this entry belongs to.
    pub domain: TrustDomain,
    /// Paths relative to the workspace root. A directory is walked.
    pub paths: &'static [&'static str],
    /// The `.nuo/config.toml` table this domain also digests.
    ///
    /// A domain that lives partially in a shared config file needs the *table*
    /// projected into its digest, not the whole file — otherwise editing `[mcp]`
    /// would invalidate the hooks grant. Keeping the key here means the digest
    /// pipeline reads one inventory instead of a `match` that can drift.
    pub projection: Projection,
}

/// A domain's contribution from the shared project configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Projection {
    /// The domain is file-tree only.
    None,
    /// The domain digests one top-level table of `.nuo/config.toml`.
    ConfigTable(&'static str),
    /// The domain lives under the user's XDG directory, not the workspace, so it
    /// has no project-relative path to declare.
    UserPlane,
}

/// The shared project configuration file whose tables [`ASSET_SOURCES`] projects.
///
/// It is read, but it is not an asset: each *table* is admitted by its domain's
/// digest, so the file appears in the inventory as a [`Projection`], not as a
/// path. Naming it once lets the governance scan recognize the literal instead
/// of treating it as an unrecorded project path.
pub const PROJECT_CONFIG_FILE: &str = ".nuo/config.toml";

/// Shared skills are scanned first so a Nuo-specific project skill wins.
pub const SHARED_SKILLS: &str = ".agents/skills";
pub const PROJECT_SKILLS: &str = ".nuo/skills";

/// Every project surface the shipped build reads, 1:1 with [`TrustDomain::ALL`].
///
/// `nuo-persistence`'s digest projection derives its path sets from this table
/// instead of keeping four constants of its own; the two used to drift, and a
/// drift meant trusted content that was never attested.
pub const ASSET_SOURCES: &[AssetSource] = &[
    AssetSource {
        domain: TrustDomain::Instructions,
        paths: &[
            "AGENTS.md",
            ".cursorrules",
            ".windsurfrules",
            PROJECT_INSTRUCTIONS_DIR,
        ],
        projection: Projection::None,
    },
    AssetSource {
        domain: TrustDomain::Skills,
        paths: &[SHARED_SKILLS, PROJECT_SKILLS],
        projection: Projection::None,
    },
    AssetSource {
        domain: TrustDomain::Hooks,
        paths: &[".nuo/hooks"],
        projection: Projection::ConfigTable("hooks"),
    },
    AssetSource {
        domain: TrustDomain::Mcp,
        paths: &[".nuo/mcp.json"],
        projection: Projection::ConfigTable("mcp"),
    },
    // The root list is a `[workspace]` table, not a file tree.
    AssetSource {
        domain: TrustDomain::ExWorkspace,
        paths: &[],
        projection: Projection::ConfigTable("workspace"),
    },
    // User-plane assets live under the XDG config dir, not the workspace.
    AssetSource {
        domain: TrustDomain::UserAssets,
        paths: &[],
        projection: Projection::UserPlane,
    },
];

/// A project path or namespace the build deliberately does **not** read, with
/// the reason.
///
/// Without this table, a doc comment describing a loader that does not exist is
/// indistinguishable from documentation. With it, the claim is checkable: a
/// comment that names a reader the census cannot find is a defect (D10).
#[derive(Debug, Clone, Copy)]
pub struct ExcludedSource {
    /// The project-relative path that is not read.
    pub path: &'static str,
    /// Why it is not read, and what would end the exclusion.
    pub reason: &'static str,
}

/// Project surfaces that are deliberately not admitted.
pub const EXCLUDED_SOURCES: &[ExcludedSource] = &[
    ExcludedSource {
        path: ".nuo/commands",
        reason: "no loader ships; the markdown-template claims in slash_handler.rs, \
                 thread_driver/driver/mod.rs, project.rs, bootstrap.rs and paths.rs were false \
                 (D10). A domain and its loader land in the same change that justifies both",
    },
    ExcludedSource {
        path: ".nuo/roles",
        reason: "roles come from `$XDG_CONFIG_HOME/nuo-server/roles/`, not the project",
    },
    ExcludedSource {
        path: ".nuo/themes",
        reason: "themes come from `$XDG_CONFIG_HOME/nuo-cli/themes`, not the project \
                 (user presentation preference, parallel to for roles)",
    },
    ExcludedSource {
        path: ".nuo/agents",
        reason: "no reader in this build; subagents are declared per call, not per project",
    },
    ExcludedSource {
        path: ".nuo/virtual",
        reason: "in-memory spool namespace, not on-disk project content",
    },
    ExcludedSource {
        path: ".nuo/sessions",
        reason: "session transcripts are durable state this build writes, not admitted content",
    },
    ExcludedSource {
        path: ".nuo/session.json",
        reason: "legacy single-session file: written by older builds, never read as an asset",
    },
];

/// Check each component below the workspace. WalkDir and symlink_metadata
/// only protect the last component when given a nested skill root.
pub(crate) fn checked_skill_root(
    workspace: &std::path::Path,
    relative: &str,
) -> Result<std::path::PathBuf, String> {
    let mut path = workspace.to_path_buf();
    for part in std::path::Path::new(relative) {
        path.push(part);
        match path.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => {
                return Err(format!(
                    "workspace skill path '{}' is a symlink",
                    path.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => {
                return Err(format!(
                    "cannot inspect skill path '{}': {e}",
                    path.display()
                ));
            }
        }
    }
    Ok(workspace.join(relative))
}

/// The paths one [`TrustDomain`] covers, from the asset inventory.
///
/// This is the projection `nuo-persistence` digests. A domain with no paths and
/// no config projection has nothing to attest, which is why the function returns
/// an empty set for `UserAssets` and `ExWorkspace` rather than inventing one.
#[must_use]
pub fn domain_paths(domain: TrustDomain) -> Vec<&'static str> {
    ASSET_SOURCES
        .iter()
        .filter(|source| source.domain == domain)
        .flat_map(|source| source.paths.iter().copied())
        .collect()
}

/// The `.nuo/config.toml` table one [`TrustDomain`] digests, if any.
///
/// `None` means "this domain is not represented in the shared config file", not
/// "not yet implemented": a domain that gains a table adds it to its
/// [`AssetSource`] entry, which is the only change that can make the digest see
/// it.
#[must_use]
pub fn config_projection_key(domain: TrustDomain) -> Option<&'static str> {
    ASSET_SOURCES
        .iter()
        .filter(|source| source.domain == domain)
        .find_map(|source| match source.projection {
            Projection::ConfigTable(key) => Some(key),
            Projection::None | Projection::UserPlane => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_trust_domain_has_exactly_one_inventory_entry() {
        assert_eq!(ASSET_SOURCES.len(), TrustDomain::ALL.len());
        for domain in TrustDomain::ALL {
            let count = ASSET_SOURCES
                .iter()
                .filter(|source| source.domain == domain)
                .count();
            assert_eq!(
                count,
                1,
                "TrustDomain::{} must have exactly one ASSET_SOURCES entry; a variant with no \
                 entry is a classifier with a dead member",
                domain.as_str()
            );
        }
    }

    #[test]
    fn every_excluded_source_states_a_reason() {
        for excluded in EXCLUDED_SOURCES {
            assert!(
                !excluded.reason.trim().is_empty(),
                "{} is excluded with no reason, which is indistinguishable from forgotten",
                excluded.path
            );
        }
    }

    #[test]
    fn the_instructions_domain_covers_the_loaded_rule_surface() {
        // The loader reads the flat rule files and walks the instruction dir;
        // the digest must cover exactly that set, or a trusted workspace could
        // inject un-attested prompt content.
        let paths = domain_paths(TrustDomain::Instructions);
        let mut expected: Vec<&str> = PROJECT_RULE_FILES.to_vec();
        expected.push(PROJECT_INSTRUCTIONS_DIR);
        assert_eq!(
            paths, expected,
            "the attested instruction surface must be exactly what the loader reads"
        );
    }

    #[test]
    fn config_projections_come_from_the_inventory_not_a_second_match() {
        assert_eq!(config_projection_key(TrustDomain::Mcp), Some("mcp"));
        assert_eq!(config_projection_key(TrustDomain::Hooks), Some("hooks"));
        assert_eq!(
            config_projection_key(TrustDomain::ExWorkspace),
            Some("workspace")
        );
        assert_eq!(config_projection_key(TrustDomain::Skills), None);
        assert_eq!(config_projection_key(TrustDomain::Instructions), None);
        for source in ASSET_SOURCES {
            if let Projection::ConfigTable(key) = source.projection {
                assert!(
                    !key.is_empty(),
                    "TrustDomain::{} names an empty config table",
                    source.domain.as_str()
                );
            }
        }
    }

    #[test]
    fn domains_without_paths_are_config_projections_not_forgotten_entries() {
        // A domain entry with no paths is honest only when its content is a
        // config table rather than a file tree.
        for domain in [TrustDomain::ExWorkspace, TrustDomain::UserAssets] {
            assert!(domain_paths(domain).is_empty());
        }
    }
}
