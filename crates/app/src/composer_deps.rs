//! The dependency list of a Composer project: what `composer.json` asks for and what
//! `composer.lock` resolved it to, so the Composer window can show both without a terminal.

use std::collections::HashMap;
use std::path::Path;

/// One entry of `require` / `require-dev` together with the version the lock file pinned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    /// The constraint written in `composer.json`, e.g. `^10.0`.
    pub constraint: String,
    /// What `composer.lock` says is installed, without the leading `v`; `None` when the lock
    /// file has no entry for it (a fresh clone before `composer install`, or a platform package).
    pub installed: Option<String>,
    /// Comes from `require-dev` rather than `require`.
    pub dev: bool,
}

/// The packages of `composer.json`, sorted by name with the dev ones after the runtime ones.
pub fn packages(root: &Path) -> Vec<Package> {
    let manifest = read_json(&root.join("composer.json"));
    let lock = read_json(&root.join("composer.lock"));
    let locked = installed_versions(lock.as_ref());
    let mut found = Vec::new();
    for (key, dev) in [("require", false), ("require-dev", true)] {
        let Some(section) = manifest.as_ref().and_then(|m| m.get(key)).and_then(|s| s.as_object()) else {
            continue;
        };
        for (name, constraint) in section {
            found.push(Package {
                name: name.clone(),
                constraint: constraint.as_str().unwrap_or_default().to_string(),
                installed: locked.get(name).cloned(),
                dev,
            });
        }
    }
    found.sort_by(|a, b| a.dev.cmp(&b.dev).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    found
}

/// `name → version` from both `packages` and `packages-dev`.
fn installed_versions(lock: Option<&serde_json::Value>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(lock) = lock else { return map };
    for key in ["packages", "packages-dev"] {
        let Some(list) = lock.get(key).and_then(|l| l.as_array()) else { continue };
        for entry in list {
            let (Some(name), Some(version)) = (
                entry.get("name").and_then(|n| n.as_str()),
                entry.get("version").and_then(|v| v.as_str()),
            ) else {
                continue;
            };
            map.insert(name.to_string(), version.trim_start_matches('v').to_string());
        }
    }
    map
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn project() -> std::path::PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "phpcraft-composer-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn constraints_and_locked_versions_meet() {
        let dir = project();
        std::fs::write(
            dir.join("composer.json"),
            r#"{"require":{"laravel/framework":"^11.0","php":"^8.2"},"require-dev":{"pestphp/pest":"^2.0"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("composer.lock"),
            r#"{"packages":[{"name":"laravel/framework","version":"v11.9.2"}],
                "packages-dev":[{"name":"pestphp/pest","version":"v2.34.7"}]}"#,
        )
        .unwrap();
        let list = packages(&dir);
        let names: Vec<&str> = list.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["laravel/framework", "php", "pestphp/pest"]);
        assert_eq!(list[0].installed.as_deref(), Some("11.9.2"));
        assert_eq!(list[0].constraint, "^11.0");
        // `php` is a platform package: nothing to install, nothing in the lock.
        assert_eq!(list[1].installed, None);
        assert!(list[2].dev);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_project_without_a_lock_still_lists_its_constraints() {
        let dir = project();
        std::fs::write(dir.join("composer.json"), r#"{"require":{"monolog/monolog":"^3.0"}}"#).unwrap();
        let list = packages(&dir);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].installed, None);
        assert_eq!(list[0].constraint, "^3.0");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
