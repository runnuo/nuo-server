//! Resolve runtime access without mutating the user's persisted configuration.
use nuo_persistence::config::Config;

/// Diagnostic report of resolved additional roots and skipped entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedAdditionalRoots {
    /// Canonical, admitted directory paths.
    pub admitted: Vec<std::path::PathBuf>,
    /// Configured entries that could not be admitted, with the failure reason.
    pub skipped: Vec<(String, String)>,
}

pub(crate) fn resolve(
    global: &[String],
    project_root: &std::path::Path,
    trusted: bool,
) -> ResolvedAdditionalRoots {
    let mut entries = global.to_vec();
    if trusted {
        entries.extend(Config::load_project_additional_roots(project_root));
    }
    if entries.is_empty() {
        return ResolvedAdditionalRoots::default();
    }
    let canonical_root =
        std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let mut admitted = Vec::new();
    let mut skipped = Vec::new();
    for raw in &entries {
        let expanded: std::path::PathBuf = if raw == "~" {
            match &home {
                Some(h) => h.clone(),
                None => {
                    skipped.push((raw.clone(), "'~' used but HOME is unset".to_string()));
                    continue;
                }
            }
        } else if let Some(rest) = raw.strip_prefix("~/") {
            match &home {
                Some(h) => h.join(rest),
                None => {
                    skipped.push((raw.clone(), "uses '~' but HOME is unset".to_string()));
                    continue;
                }
            }
        } else {
            let p = std::path::Path::new(raw);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                canonical_root.join(raw)
            }
        };
        let expanded = if expanded.is_absolute() {
            expanded
        } else {
            canonical_root.join(&expanded)
        };
        let canonical = match std::fs::canonicalize(&expanded) {
            Ok(c) => c,
            Err(err) => {
                skipped.push((raw.clone(), format!("path does not exist ({err})")));
                continue;
            }
        };
        if !canonical.is_dir() {
            skipped.push((raw.clone(), "path is not a directory".to_string()));
            continue;
        }
        if canonical == canonical_root {
            skipped.push((
                raw.clone(),
                "workspace root itself; already admitted".to_string(),
            ));
            continue;
        }
        if canonical.starts_with(&canonical_root) {
            skipped.push((
                raw.clone(),
                "inside workspace; already admitted".to_string(),
            ));
            continue;
        }
        // Distinct spellings of the same directory (relative plus
        // absolute, a symlinked twin) collapse silently: admission is a
        // set, and the second mention grants nothing new to reject.
        if !admitted.contains(&canonical) {
            admitted.push(canonical);
        }
    }
    ResolvedAdditionalRoots { admitted, skipped }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn project_access_tracks_trust_without_leaking_into_global_settings() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("project");
        let sibling = base.path().join("sibling");
        fs::create_dir_all(root.join(".nuo")).unwrap();
        fs::create_dir(&sibling).unwrap();
        fs::write(
            root.join(".nuo/config.toml"),
            r#"[workspace]
additional_roots = ["../sibling"]"#,
        )
        .unwrap();
        assert_eq!(
            resolve(&[], &root, true).admitted,
            vec![sibling.canonicalize().unwrap()]
        );
        assert_eq!(
            resolve(&[], &root, false),
            ResolvedAdditionalRoots::default()
        );
    }

    #[test]
    fn global_directories_are_canonical_and_unique_even_without_project_trust() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("project");
        let sibling = base.path().join("sibling");
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::create_dir(&sibling).unwrap();
        let result = resolve(
            &[
                "../sibling".into(),
                sibling.display().to_string(),
                "missing".into(),
                "nested".into(),
                ".".into(),
            ],
            &root,
            false,
        );
        assert_eq!(result.admitted, vec![sibling.canonicalize().unwrap()]);
        assert_eq!(result.skipped.len(), 3);
        assert!(result.skipped[0].1.contains("does not exist"));
        assert!(result.skipped[1].1.contains("inside workspace"));
        assert!(result.skipped[2].1.contains("workspace root itself"));
    }
}
