use crate::tr;
use image::ImageReader;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const CELL_WIDTH: u32 = 192;
pub const CELL_HEIGHT: u32 = 208;

/// Grid rows per supported sprite version.
///
/// Codex/ChatGPT grew the sheet without moving the first nine animation rows:
/// v1 is the nine animation rows, v2 appends two rows of look directions, and
/// v3 keeps both while adding rows Agent Cat does not drive yet (it renders the
/// shared animation rows and skips the rest).
pub const SPRITE_ROWS: [(u8, u32); 3] = [(1, 9), (2, 11), (3, 17)];

pub fn sheet_height(version: u8) -> Option<u32> {
    SPRITE_ROWS
        .iter()
        .find(|(supported, _)| *supported == version)
        .map(|(_, rows)| CELL_HEIGHT * rows)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PetManifest {
    /// ChatGPT writes custom pets without an id and derives it from the folder
    /// name, so both identity fields are optional here.
    id: Option<String>,
    display_name: Option<String>,
    description: Option<String>,
    sprite_version_number: Option<u8>,
    #[serde(default)]
    spritesheet_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PetDescriptor {
    pub key: String,
    pub id: String,
    pub display_name: String,
    pub description: Option<String>,
    pub version: u8,
    pub source: String,
    pub manifest_path: String,
    pub spritesheet_path: String,
    pub width: u32,
    pub height: u32,
}

pub fn load(path: &Path, source: &str, key_prefix: &str) -> Result<PetDescriptor, String> {
    let bytes = fs::read(path)
        .map_err(|error| tr!("Failed to read the manifest: {error}", error = error))?;
    if bytes.len() > 256 * 1024 {
        return Err(tr!("pet.json exceeds 256 KiB"));
    }
    let manifest: PetManifest = serde_json::from_slice(&bytes)
        .map_err(|error| tr!("Invalid pet.json: {error}", error = error))?;
    let parent = path
        .parent()
        .ok_or_else(|| tr!("pet.json has no parent directory"))?;
    let id = resolve_id(manifest.id.as_deref(), parent)
        .ok_or_else(|| tr!("The pet directory has no usable name"))?;
    let display_name = manifest
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&id)
        .to_string();
    if id.len() > 128 || display_name.len() > 256 {
        return Err(tr!("The pet id or displayName is too long"));
    }
    let spritesheet_path = manifest
        .spritesheet_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("spritesheet.webp")
        .to_string();
    if manifest.description.as_ref().map(String::len).unwrap_or(0) > 4096
        || spritesheet_path.len() > 4096
    {
        return Err(tr!("description or spritesheetPath is too long"));
    }
    let version = manifest.sprite_version_number.unwrap_or(1);
    let Some(expected_height) = sheet_height(version) else {
        return Err(tr!(
            "Unsupported spriteVersionNumber={version}",
            version = version
        ));
    };
    let relative = PathBuf::from(&spritesheet_path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(tr!(
            "spritesheetPath must be a relative path inside the pet directory"
        ));
    }
    let spritesheet = parent.join(relative);
    let extension = spritesheet
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if extension != "png" && extension != "webp" {
        return Err(tr!("spritesheet must be a PNG or WebP file"));
    }
    let reader = ImageReader::open(&spritesheet)
        .map_err(|error| tr!("Failed to open the spritesheet: {error}", error = error))?;
    let (width, height) = reader.into_dimensions().map_err(|error| {
        tr!(
            "Failed to read the spritesheet size: {error}",
            error = error
        )
    })?;
    if width != CELL_WIDTH * 8 || height != expected_height {
        return Err(tr!(
            "The spritesheet is {width}×{height}; version {version} must be 1536×{expected}",
            width = width,
            height = height,
            version = version,
            expected = expected_height
        ));
    }
    let manifest_path = canonical_string(path);
    let spritesheet_path = canonical_string(&spritesheet);
    let key = if source == "user-folder" {
        format!("user-folder:{manifest_path}")
    } else {
        format!("{key_prefix}:{id}")
    };
    Ok(PetDescriptor {
        key,
        id,
        display_name,
        description: manifest.description,
        version,
        source: source.to_string(),
        manifest_path,
        spritesheet_path,
        width,
        height,
    })
}

/// Resolve the pet id from the manifest, falling back to the folder name.
///
/// The folder name is only needed when the manifest omits `id`: a `pet.json`
/// placed directly in a filesystem root has no folder name but is still fully
/// identified by its own manifest.
fn resolve_id(explicit: Option<&str>, parent: &Path) -> Option<String> {
    explicit
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            parent
                .file_name()
                .and_then(|value| value.to_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
}

fn canonical_string(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures")
            .join(name)
            .join("pet.json")
    }

    #[test]
    fn constants_match_codex_grid() {
        assert_eq!(CELL_WIDTH * 8, 1536);
        assert_eq!(CELL_HEIGHT * 9, 1872);
        assert_eq!(CELL_HEIGHT * 11, 2288);
        assert_eq!(CELL_HEIGHT * 17, 3536);
        assert_eq!(sheet_height(1), Some(1872));
        assert_eq!(sheet_height(2), Some(2288));
        assert_eq!(sheet_height(3), Some(3536));
        assert_eq!(sheet_height(4), None);
    }

    #[test]
    fn loads_v1_when_version_is_missing_and_ignores_unknown_fields() {
        let pet = load(&fixture("v1-pet"), "codex-custom", "codex-custom").unwrap();
        assert_eq!(pet.version, 1);
        assert_eq!((pet.width, pet.height), (1536, 1872));
    }

    #[test]
    fn loads_v2_grid() {
        let pet = load(&fixture("v2-pet"), "user-folder", "user-folder").unwrap();
        assert_eq!(pet.version, 2);
        assert_eq!((pet.width, pet.height), (1536, 2288));
        assert_eq!(pet.key, format!("user-folder:{}", pet.manifest_path));
    }

    #[test]
    fn loads_v3_grid() {
        let pet = load(&fixture("v3-pet"), "user-folder", "user-folder").unwrap();
        assert_eq!(pet.version, 3);
        assert_eq!((pet.width, pet.height), (1536, 3536));
    }

    #[test]
    fn derives_identity_from_the_folder_like_chatgpt_does() {
        let pet = load(
            &fixture("chatgpt-style-pet"),
            "codex-custom",
            "codex-custom",
        )
        .unwrap();
        assert_eq!(pet.id, "chatgpt-style-pet");
        assert_eq!(pet.display_name, "chatgpt-style-pet");
        assert_eq!(pet.key, "codex-custom:chatgpt-style-pet");
    }

    #[test]
    fn a_manifest_keeps_its_explicit_id_even_without_a_folder_name() {
        // The parent of a `pet.json` sitting in a filesystem root has no file
        // name, so the manifest has to be enough on its own.
        let root = if cfg!(windows) {
            Path::new("D:\\")
        } else {
            Path::new("/")
        };
        assert_eq!(
            resolve_id(Some("explicit-pet"), root).as_deref(),
            Some("explicit-pet")
        );
        assert_eq!(resolve_id(Some("   "), root), None);
        assert_eq!(resolve_id(None, root), None);
        assert_eq!(
            resolve_id(None, Path::new("/tmp/some-pet")).as_deref(),
            Some("some-pet")
        );
    }

    #[test]
    fn rejects_unsupported_version_and_path_traversal() {
        assert!(load(
            &fixture("invalid-pets/unsupported-version"),
            "user-folder",
            "user-folder"
        )
        .unwrap_err()
        .contains("spriteVersionNumber=9"));
        assert!(load(
            &fixture("invalid-pets/path-traversal"),
            "user-folder",
            "user-folder"
        )
        .unwrap_err()
        .contains("relative path"));
    }

    #[test]
    fn rejects_a_sheet_that_does_not_match_its_version() {
        let error = load(
            &fixture("invalid-pets/sheet-size-mismatch"),
            "user-folder",
            "user-folder",
        )
        .unwrap_err();
        assert!(error.contains("1536×1872"), "{error}");
        assert!(error.contains("3536"), "{error}");
    }
}
