use crate::{
    codex_source, config,
    pet_manifest::{self, PetDescriptor},
    tr,
};
use serde::Serialize;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogDiagnostic {
    pub path: String,
    pub source: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogResult {
    pub pets: Vec<PetDescriptor>,
    pub diagnostics: Vec<CatalogDiagnostic>,
    pub codex_bundles: Vec<CodexBundleSummary>,
    /// Informational notes about the scan itself (for example a Codex build that
    /// ships no spritesheets). They are not errors, so they stay out of
    /// `diagnostics`, which counts resources that failed to load.
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexBundleSummary {
    pub path: String,
    pub version: Option<String>,
}

pub fn scan(
    app_config: &config::AppConfig,
    bundled_resource_dir: Option<&Path>,
) -> Result<CatalogResult, String> {
    let home = config::home_dir()?;
    let mut candidates: Vec<(PathBuf, &str, &str)> = Vec::new();
    let mut pets = Vec::new();
    let mut diagnostics = Vec::new();
    let mut notices = Vec::new();
    if let Some(resource_dir) = bundled_resource_dir {
        candidates.push((
            resource_dir
                .join("assets")
                .join("pets")
                .join("monthly-salary-cat")
                .join("pet.json"),
            "agent-cat-builtin",
            "agent-cat-builtin",
        ));
    }
    let bundles = if app_config.pet_sources.scan_codex_builtin {
        codex_source::installed_bundles(&home)
    } else {
        Vec::new()
    };
    for bundle in &bundles {
        match codex_source::builtin_pets(bundle) {
            Ok(scan) => {
                if scan.pets.is_empty() && scan.errors.is_empty() {
                    // A bundle without spritesheets is normal for recent ChatGPT
                    // builds; say so instead of silently showing no built-in pets.
                    notices.push(tr!(
                        "Built-in pet scanning found no spritesheets under {path}",
                        path = codex_source::archive_path(bundle).to_string_lossy()
                    ));
                }
                pets.extend(scan.pets);
                diagnostics.extend(scan.errors.into_iter().map(|(path, message)| {
                    CatalogDiagnostic {
                        path,
                        source: "codex-builtin".into(),
                        message,
                    }
                }));
            }
            Err(message) => diagnostics.push(CatalogDiagnostic {
                path: codex_source::archive_path(bundle)
                    .to_string_lossy()
                    .to_string(),
                source: "codex-builtin".into(),
                message,
            }),
        }
        candidates.extend(
            codex_source::manifests(bundle)
                .into_iter()
                .map(|path| (path, "codex-builtin", "codex-builtin")),
        );
    }
    if app_config.pet_sources.scan_codex_custom {
        let root = home.join(".codex/pets");
        candidates.extend(
            direct_pet_manifests(&root)
                .into_iter()
                .map(|path| (path, "codex-custom", "codex-custom")),
        );
    }
    for directory in &app_config.pet_sources.extra_directories {
        let root = expand_home(directory, &home);
        candidates.extend(
            codex_source::find_manifests(&root, 4, 10_000)
                .into_iter()
                .map(|path| (path, "user-folder", "user-folder")),
        );
    }

    let mut seen = HashSet::new();
    for (manifest, source, prefix) in candidates {
        let canonical = std::fs::canonicalize(&manifest).unwrap_or_else(|_| manifest.clone());
        if !seen.insert(canonical) {
            continue;
        }
        match pet_manifest::load(&manifest, source, prefix) {
            Ok(pet) => pets.push(pet),
            Err(message) => diagnostics.push(CatalogDiagnostic {
                path: manifest.to_string_lossy().to_string(),
                source: source.to_string(),
                message,
            }),
        }
    }
    let mut seen_keys = HashSet::new();
    pets.retain(|pet| seen_keys.insert(pet.key.clone()));
    pets.sort_by(|a, b| {
        source_rank(&a.source)
            .cmp(&source_rank(&b.source))
            .then_with(|| {
                a.display_name
                    .to_lowercase()
                    .cmp(&b.display_name.to_lowercase())
            })
    });
    Ok(CatalogResult {
        pets,
        diagnostics,
        notices,
        codex_bundles: bundles
            .into_iter()
            .map(|bundle| CodexBundleSummary {
                path: bundle.path.to_string_lossy().to_string(),
                version: bundle.version,
            })
            .collect(),
    })
}

fn direct_pet_manifests(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let manifest = entry.path().join("pet.json");
            manifest.is_file().then_some(manifest)
        })
        .collect()
}

fn expand_home(value: &str, home: &Path) -> PathBuf {
    if value == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return home.join(rest);
    }
    if let Some(rest) = value.strip_prefix("~\\") {
        return home.join(rest);
    }
    PathBuf::from(value)
}

fn source_rank(source: &str) -> u8 {
    match source {
        "agent-cat-builtin" => 0,
        "codex-builtin" => 1,
        "codex-custom" => 2,
        _ => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_valid_fixtures_and_isolates_invalid_pets() {
        let mut value = config::AppConfig::default();
        value.pet_sources.scan_codex_builtin = false;
        value.pet_sources.scan_codex_custom = false;
        value.pet_sources.extra_directories = vec![PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures")
            .to_string_lossy()
            .to_string()];
        let result = scan(&value, None).unwrap();
        assert!(result.notices.is_empty());
        assert_eq!(result.pets.len(), 4);
        assert_eq!(result.diagnostics.len(), 3);
        assert_eq!(
            result
                .pets
                .iter()
                .map(|pet| pet.version)
                .collect::<Vec<_>>(),
            vec![1, 1, 2, 3]
        );
    }

    #[test]
    fn bundles_monthly_salary_cat_as_the_default_pet() {
        let mut value = config::AppConfig::default();
        value.pet_sources.scan_codex_builtin = false;
        value.pet_sources.scan_codex_custom = false;
        let resource_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");

        let result = scan(&value, Some(&resource_dir)).unwrap();
        let pet = result.pets.first().expect("bundled monthly salary cat");

        assert_eq!(pet.id, "monthly-salary-cat");
        assert_eq!(pet.source, "agent-cat-builtin");
        assert_eq!(pet.version, 1);
        assert_eq!((pet.width, pet.height), (1536, 1872));
    }
}
