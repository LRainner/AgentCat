use crate::{
    pet_manifest::{self, PetDescriptor},
    tr,
};
use image::ImageReader;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fs,
    io::{Cursor, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

const ASAR_LOCATOR_PREFIX: &str = "asar:";
const MAX_ASAR_HEADER_BYTES: usize = 32 * 1024 * 1024;
const MAX_ASAR_ASSET_BYTES: u64 = 24 * 1024 * 1024;
static BUILTIN_CACHE: OnceLock<Mutex<HashMap<String, BuiltinPetScan>>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct CodexBundle {
    pub path: PathBuf,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BuiltinPetScan {
    pub pets: Vec<PetDescriptor>,
    pub errors: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AsarEntry {
    path: String,
    offset: u64,
    size: u64,
}

#[derive(Debug)]
struct AsarIndex {
    data_offset: u64,
    entries: Vec<AsarEntry>,
}

pub fn installed_bundles(home: &Path) -> Vec<CodexBundle> {
    #[cfg(target_os = "macos")]
    return macos::installed_bundles(home);
    #[cfg(target_os = "windows")]
    return windows::installed_bundles(home);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    Vec::new()
}

pub fn resources_dir(bundle: &CodexBundle) -> Option<PathBuf> {
    let macos = bundle.path.join("Contents/Resources");
    if macos.is_dir() {
        return Some(macos);
    }
    let windows = bundle.path.join("resources");
    windows.is_dir().then_some(windows)
}

pub fn archive_path(bundle: &CodexBundle) -> PathBuf {
    resources_dir(bundle)
        .unwrap_or_else(|| bundle.path.join("resources"))
        .join("app.asar")
}

/// ASAR archives in a Codex desktop bundle that can contain the built-in pet
/// spritesheets, most relevant first.
///
/// Current ChatGPT desktop builds load the renderer from `webview.asar` and
/// keep `webview/assets/*-spritesheet-*.webp` there; older builds shipped the
/// same files inside `app.asar`. Both are scanned, with `webview.asar` first so
/// it wins when a pet exists in both.
pub fn archive_paths(bundle: &CodexBundle) -> Vec<PathBuf> {
    let Some(resources) = resources_dir(bundle) else {
        return Vec::new();
    };
    ["webview.asar", "app.asar"]
        .into_iter()
        .map(|name| resources.join(name))
        .filter(|path| path.is_file())
        .collect()
}

/// Human-readable list of the archives searched for built-in spritesheets.
pub fn archive_label(bundle: &CodexBundle) -> String {
    let archives = archive_paths(bundle);
    if archives.is_empty() {
        return archive_path(bundle).to_string_lossy().into_owned();
    }
    archives
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn manifests(bundle: &CodexBundle) -> Vec<PathBuf> {
    let Some(resources) = resources_dir(bundle) else {
        return Vec::new();
    };
    find_manifests(&resources, 9, 30_000)
}

pub fn builtin_pets(bundle: &CodexBundle) -> Result<BuiltinPetScan, String> {
    let archives = archive_paths(bundle);
    if archives.is_empty() {
        return Ok(BuiltinPetScan::default());
    }
    let mut result = BuiltinPetScan::default();
    let mut archive_stamps = Vec::with_capacity(archives.len());
    let mut opened: Vec<(PathBuf, AsarIndex)> = Vec::new();
    let mut complete = true;
    for archive in &archives {
        let metadata = match fs::metadata(archive) {
            Ok(metadata) => metadata,
            Err(error) => {
                // The updater can replace an archive between the existence
                // check and this read; keep scanning the other archive.
                complete = false;
                result.errors.push((
                    archive.display().to_string(),
                    tr!(
                        "Failed to read metadata for {path}: {error}",
                        path = archive.display(),
                        error = error
                    ),
                ));
                continue;
            }
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|value| value.as_nanos())
            .unwrap_or_default();
        archive_stamps.push(format!(
            "{}:{}:{modified}",
            archive.display(),
            metadata.len()
        ));
        match AsarIndex::open(archive) {
            Ok(index) => opened.push((archive.clone(), index)),
            Err(error) => {
                complete = false;
                result.errors.push((archive.display().to_string(), error));
            }
        }
    }
    if opened.is_empty() {
        return Ok(result);
    }
    // Messages inside the scan result are already translated, so the language is
    // part of the key: otherwise a language switch would keep serving the
    // diagnostics rendered for the previous one. Every scanned archive's size
    // and mtime is part of the signature too. Only complete scans (every
    // archive was read and opened) use the cache: a partial scan caused by a
    // transient updater race must be able to recover on the next call.
    let cache_key = format!(
        "{}:{}:{}",
        archive_stamps.join("|"),
        bundle.version.as_deref().unwrap_or("unknown"),
        crate::i18n::language_tag()
    );
    let cache = BUILTIN_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if complete {
        if let Ok(values) = cache.lock() {
            if let Some(cached) = values.get(&cache_key) {
                return Ok(cached.clone());
            }
        }
    }

    // id -> (highest revision seen, candidates at that revision). ChatGPT
    // ships two assets per pet at the same revision: the full spritesheet
    // (1536×1872 / 1536×2288 / 1536×3536) and a single-row 1536×208 variant.
    // Keep all candidates and let the dimension check below pick the sheet.
    let mut newest_assets: BTreeMap<String, (u32, Vec<(usize, String)>)> = BTreeMap::new();
    for (archive_index, (_, index)) in opened.iter().enumerate() {
        for entry in &index.entries {
            let Some(file_name) = Path::new(&entry.path)
                .file_name()
                .and_then(|value| value.to_str())
            else {
                continue;
            };
            let Some((id, revision)) = asset_identity(file_name) else {
                continue;
            };
            match newest_assets.get_mut(&id) {
                Some((current, _)) if *current > revision => {}
                Some((current, candidates)) if *current == revision => {
                    candidates.push((archive_index, entry.path.clone()));
                }
                _ => {
                    newest_assets.insert(id, (revision, vec![(archive_index, entry.path.clone())]));
                }
            }
        }
    }

    let mut files: Vec<Option<fs::File>> = opened.iter().map(|_| None).collect();
    for (id, (_, candidates)) in newest_assets {
        let mut errors = Vec::new();
        let mut pet = None;
        for (archive_index, internal_path) in candidates {
            let (archive, index) = &opened[archive_index];
            let locator = asar_locator(archive, &internal_path);
            let Some(entry) = index.entry(&internal_path) else {
                continue;
            };
            if files[archive_index].is_none() {
                match fs::File::open(archive) {
                    Ok(file) => files[archive_index] = Some(file),
                    Err(error) => {
                        errors.push((
                            locator,
                            tr!(
                                "Failed to open {path}: {error}",
                                path = archive.display(),
                                error = error
                            ),
                        ));
                        continue;
                    }
                }
            }
            let file = files[archive_index]
                .as_mut()
                .expect("archive file was opened above");
            let bytes = match index.read_entry(file, entry) {
                Ok(bytes) => bytes,
                Err(error) => {
                    errors.push((locator, error));
                    continue;
                }
            };
            let dimensions = ImageReader::new(Cursor::new(&bytes))
                .with_guessed_format()
                .map_err(|error| error.to_string())
                .and_then(|reader| reader.into_dimensions().map_err(|error| error.to_string()));
            let (width, height) = match dimensions {
                Ok(value) => value,
                Err(error) => {
                    errors.push((
                        locator,
                        tr!(
                            "Failed to read the built-in spritesheet: {error}",
                            error = error
                        ),
                    ));
                    continue;
                }
            };
            let version = pet_manifest::SPRITE_ROWS
                .iter()
                .find(|(_, rows)| pet_manifest::CELL_HEIGHT * rows == height)
                .map(|(version, _)| *version)
                .filter(|_| width == pet_manifest::CELL_WIDTH * 8);
            let Some(version) = version else {
                // The single-row 1536×208 asset shipped next to each pet is a
                // companion image, not a broken spritesheet; skip it quietly.
                if width == pet_manifest::CELL_WIDTH * 8 && height == pet_manifest::CELL_HEIGHT {
                    continue;
                }
                errors.push((
                    locator,
                    tr!(
                        "The built-in spritesheet is {width}×{height}; the expected sizes are 1536×1872, 1536×2288, or 1536×3536",
                        width = width,
                        height = height
                    ),
                ));
                continue;
            };
            pet = Some(PetDescriptor {
                key: format!("codex-builtin:{id}"),
                id: id.clone(),
                display_name: builtin_display_name(&id),
                description: None,
                version,
                source: "codex-builtin".into(),
                manifest_path: format!("{}builtin/{id}/pet.json", asar_locator_prefix(archive)),
                spritesheet_path: locator,
                width,
                height,
            });
            break;
        }
        match pet {
            Some(pet) => result.pets.push(pet),
            None => result.errors.extend(errors),
        }
    }
    if complete {
        if let Ok(mut values) = cache.lock() {
            values.retain(|key, _| {
                !archives
                    .iter()
                    .any(|archive| key.starts_with(&format!("{}:", archive.display())))
            });
            values.insert(cache_key, result.clone());
        }
    }
    Ok(result)
}

pub fn read_asset_locator(locator: &str) -> Option<Result<Vec<u8>, String>> {
    let (archive, internal_path) = parse_asar_locator(locator)?;
    Some((|| {
        let index = AsarIndex::open(&archive)?;
        let entry = index
            .entry(&internal_path)
            .ok_or_else(|| tr!("{path} is not in the ASAR archive", path = &internal_path))?;
        let mut file = fs::File::open(&archive).map_err(|error| {
            tr!(
                "Failed to open {path}: {error}",
                path = archive.display(),
                error = error
            )
        })?;
        index.read_entry(&mut file, entry)
    })())
}

pub fn find_manifests(root: &Path, max_depth: usize, max_entries: usize) -> Vec<PathBuf> {
    let mut queue = VecDeque::from([(root.to_path_buf(), 0usize)]);
    let mut found = Vec::new();
    let mut visited = 0usize;
    while let Some((directory, depth)) = queue.pop_front() {
        if depth > max_depth || visited >= max_entries {
            continue;
        }
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > max_entries {
                break;
            }
            let path = entry.path();
            if path.file_name().and_then(|value| value.to_str()) == Some("pet.json") {
                found.push(path);
            } else if depth < max_depth
                && entry
                    .file_type()
                    .map(|value| value.is_dir())
                    .unwrap_or(false)
            {
                queue.push_back((path, depth + 1));
            }
        }
    }
    found
}

impl AsarIndex {
    fn open(path: &Path) -> Result<Self, String> {
        let mut file = fs::File::open(path).map_err(|error| {
            tr!(
                "Failed to open {path}: {error}",
                path = path.display(),
                error = error
            )
        })?;
        Self::read(&mut file)
    }

    fn read(reader: &mut impl Read) -> Result<Self, String> {
        let mut prefix = [0u8; 16];
        reader
            .read_exact(&mut prefix)
            .map_err(|error| tr!("Incomplete ASAR header: {error}", error = error))?;
        if u32::from_le_bytes(prefix[0..4].try_into().unwrap()) != 4 {
            return Err(tr!("Invalid ASAR magic"));
        }
        let header_size = u32::from_le_bytes(prefix[4..8].try_into().unwrap()) as usize;
        let json_size = u32::from_le_bytes(prefix[12..16].try_into().unwrap()) as usize;
        if json_size == 0
            || json_size > MAX_ASAR_HEADER_BYTES
            || header_size < json_size + 4
            || header_size > MAX_ASAR_HEADER_BYTES + 8
        {
            return Err(tr!(
                "Invalid ASAR header size: header={header}, json={json}",
                header = header_size,
                json = json_size
            ));
        }
        let mut json = vec![0u8; json_size];
        reader
            .read_exact(&mut json)
            .map_err(|error| tr!("Failed to read the ASAR index: {error}", error = error))?;
        let root: Value = serde_json::from_slice(&json)
            .map_err(|error| tr!("Failed to parse the ASAR index: {error}", error = error))?;
        let mut entries = Vec::new();
        collect_asar_entries(&root, "", 0, &mut entries)?;
        Ok(Self {
            data_offset: header_size as u64 + 8,
            entries,
        })
    }

    fn entry(&self, path: &str) -> Option<&AsarEntry> {
        self.entries.iter().find(|entry| entry.path == path)
    }

    fn read_entry(
        &self,
        reader: &mut (impl Read + Seek),
        entry: &AsarEntry,
    ) -> Result<Vec<u8>, String> {
        if entry.size > MAX_ASAR_ASSET_BYTES {
            return Err(tr!("ASAR asset exceeds 24 MiB: {path}", path = &entry.path));
        }
        let start = self
            .data_offset
            .checked_add(entry.offset)
            .ok_or_else(|| tr!("ASAR offset overflow"))?;
        reader
            .seek(SeekFrom::Start(start))
            .map_err(|error| tr!("Failed to seek to the ASAR asset: {error}", error = error))?;
        let mut bytes = vec![0u8; entry.size as usize];
        reader
            .read_exact(&mut bytes)
            .map_err(|error| tr!("Failed to read the ASAR asset: {error}", error = error))?;
        Ok(bytes)
    }
}

fn collect_asar_entries(
    node: &Value,
    parent: &str,
    depth: usize,
    output: &mut Vec<AsarEntry>,
) -> Result<(), String> {
    if depth > 32 || output.len() > 100_000 {
        return Err(tr!("ASAR index depth or entry count limit exceeded"));
    }
    let Some(files) = node.get("files").and_then(Value::as_object) else {
        return Ok(());
    };
    for (name, child) in files {
        if name.contains('/') || name == "." || name == ".." {
            continue;
        }
        let path = if parent.is_empty() {
            name.clone()
        } else {
            format!("{parent}/{name}")
        };
        if child.get("files").is_some() {
            collect_asar_entries(child, &path, depth + 1, output)?;
            continue;
        }
        let Some(size) = child.get("size").and_then(Value::as_u64) else {
            continue;
        };
        let Some(offset) = child
            .get("offset")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<u64>().ok())
        else {
            continue;
        };
        output.push(AsarEntry { path, offset, size });
    }
    Ok(())
}

fn parse_asar_locator(locator: &str) -> Option<(PathBuf, String)> {
    let remainder = locator.strip_prefix(ASAR_LOCATOR_PREFIX)?;
    let (archive, internal) = remainder.split_once("!/")?;
    if archive.is_empty() || internal.is_empty() {
        return None;
    }
    let internal_path = Path::new(internal);
    if internal_path.is_absolute()
        || internal_path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return None;
    }
    Some((PathBuf::from(archive), internal.replace('\\', "/")))
}

fn asar_locator(archive: &Path, internal: &str) -> String {
    format!("{}{}!/{}", ASAR_LOCATOR_PREFIX, archive.display(), internal)
}

fn asar_locator_prefix(archive: &Path) -> String {
    format!("{}{}!/", ASAR_LOCATOR_PREFIX, archive.display())
}

fn asset_identity(file_name: &str) -> Option<(String, u32)> {
    let extension = Path::new(file_name)
        .extension()
        .and_then(|value| value.to_str())?
        .to_ascii_lowercase();
    if extension != "webp" && extension != "png" {
        return None;
    }
    let (id, suffix) = file_name.split_once("-spritesheet-")?;
    if id.is_empty() {
        return None;
    }
    let revision = suffix
        .strip_prefix('v')
        .unwrap_or(suffix)
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or(0);
    Some((id.to_string(), revision))
}

fn builtin_display_name(id: &str) -> String {
    match id {
        "codex" => "Codex".into(),
        "dewey" => "Dewey".into(),
        "fireball" => "Fireball".into(),
        "hoots" => "Hoots".into(),
        "rocky" => "Rocky".into(),
        "seedy" => "Seedy".into(),
        "stacky" => "Stacky".into(),
        "bsod" => "BSOD".into(),
        "null-signal" => "Null Signal".into(),
        _ => id
            .split('-')
            .map(|part| {
                let mut chars = part.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asar_bytes(json: &str, payload: &[u8]) -> Vec<u8> {
        let aligned = json.len().div_ceil(4) * 4;
        let mut archive = Vec::new();
        archive.extend_from_slice(&4u32.to_le_bytes());
        archive.extend_from_slice(&((aligned + 8) as u32).to_le_bytes());
        archive.extend_from_slice(&((aligned + 4) as u32).to_le_bytes());
        archive.extend_from_slice(&(json.len() as u32).to_le_bytes());
        archive.extend_from_slice(json.as_bytes());
        archive.resize(16 + aligned, 0);
        archive.extend_from_slice(payload);
        archive
    }

    fn temporary_bundle_resources(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "agent-cat-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let resources = root.join("ChatGPT.app").join("Contents").join("Resources");
        fs::create_dir_all(&resources).unwrap();
        (root, resources)
    }

    fn png_with_dimensions(width: u32, height: u32) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(width, height))
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        cursor.into_inner()
    }

    #[test]
    fn reads_small_asar_without_loading_the_archive() {
        let json = br#"{"files":{"webview":{"files":{"assets":{"files":{"codex-spritesheet-v2-test.webp":{"size":4,"offset":"0"}}}}}}}"#;
        let aligned = json.len().div_ceil(4) * 4;
        let mut archive = Vec::new();
        archive.extend_from_slice(&4u32.to_le_bytes());
        archive.extend_from_slice(&((aligned + 8) as u32).to_le_bytes());
        archive.extend_from_slice(&((aligned + 4) as u32).to_le_bytes());
        archive.extend_from_slice(&(json.len() as u32).to_le_bytes());
        archive.extend_from_slice(json);
        archive.resize(16 + aligned, 0);
        archive.extend_from_slice(b"RIFF");
        let mut cursor = Cursor::new(archive);
        let index = AsarIndex::read(&mut cursor).unwrap();
        let entry = index
            .entry("webview/assets/codex-spritesheet-v2-test.webp")
            .unwrap();
        assert_eq!(index.read_entry(&mut cursor, entry).unwrap(), b"RIFF");
    }

    /// End-to-end scan of a synthetic bundle, so the asset discovery rules stay
    /// covered even when the locally installed ChatGPT ships no spritesheets.
    /// The sheet lives outside `webview/assets` on purpose: the scan must not
    /// depend on that directory name any more.
    #[test]
    fn builtin_scan_reads_a_sheet_outside_the_webview_directory() {
        let root = std::env::temp_dir().join(format!(
            "agent-cat-builtin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let app = root.join("ChatGPT.app");
        let resources = app.join("Contents").join("Resources");
        fs::create_dir_all(&resources).unwrap();

        let payload: &[u8] = include_bytes!("../../fixtures/v2-pet/spritesheet.png");
        let json = format!(
            r#"{{"files":{{"assets":{{"files":{{"codex-spritesheet-v2-fixture.png":{{"size":{},"offset":"0"}}}}}}}}}}"#,
            payload.len()
        );
        let aligned = json.len().div_ceil(4) * 4;
        let mut archive = Vec::new();
        archive.extend_from_slice(&4u32.to_le_bytes());
        archive.extend_from_slice(&((aligned + 8) as u32).to_le_bytes());
        archive.extend_from_slice(&((aligned + 4) as u32).to_le_bytes());
        archive.extend_from_slice(&(json.len() as u32).to_le_bytes());
        archive.extend_from_slice(json.as_bytes());
        archive.resize(16 + aligned, 0);
        archive.extend_from_slice(payload);
        fs::write(resources.join("app.asar"), &archive).unwrap();

        let bundle = CodexBundle {
            path: app,
            version: Some("fixture".into()),
        };
        let scan = builtin_pets(&bundle).expect("scan the synthetic bundle");
        assert!(scan.errors.is_empty(), "{:#?}", scan.errors);
        assert_eq!(scan.pets.len(), 1);
        let pet = &scan.pets[0];
        assert_eq!(pet.id, "codex");
        assert_eq!(pet.version, 2);
        assert_eq!((pet.width, pet.height), (1536, 2288));
        let bytes = read_asset_locator(&pet.spritesheet_path)
            .expect("ASAR locator")
            .expect("read ASAR pet");
        assert_eq!(bytes, payload);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn builtin_scan_reads_webview_asar_and_skips_same_revision_companion_assets() {
        let (root, resources) = temporary_bundle_resources("builtin-webview");
        let full_v2: &[u8] = include_bytes!("../../fixtures/v2-pet/spritesheet.png");
        let full_v1: &[u8] = include_bytes!("../../fixtures/v1-pet/spritesheet.png");
        // ChatGPT ships a single-row 1536×208 variant next to the real
        // spritesheet of the same pet revision, and the companion sorts first.
        let single_row = png_with_dimensions(1536, 208);

        let webview_json = format!(
            r#"{{"files":{{"webview":{{"files":{{"assets":{{"files":{{"codex-spritesheet-v2.aaaa.png":{{"size":{},"offset":"0"}},"codex-spritesheet-v2.bbbb.png":{{"size":{},"offset":"{}"}}}}}}}}}}}}}}"#,
            single_row.len(),
            full_v2.len(),
            single_row.len()
        );
        let mut webview_payload = Vec::new();
        webview_payload.extend_from_slice(&single_row);
        webview_payload.extend_from_slice(full_v2);
        fs::write(
            resources.join("webview.asar"),
            asar_bytes(&webview_json, &webview_payload),
        )
        .unwrap();

        // An older app.asar holding a lower revision must not shadow webview.asar.
        let app_json = format!(
            r#"{{"files":{{"assets":{{"files":{{"codex-spritesheet-v1.old.png":{{"size":{},"offset":"0"}}}}}}}}}}"#,
            full_v1.len()
        );
        fs::write(resources.join("app.asar"), asar_bytes(&app_json, full_v1)).unwrap();

        let bundle = CodexBundle {
            path: root.join("ChatGPT.app"),
            version: Some("fixture".into()),
        };
        let scan = builtin_pets(&bundle).expect("scan the webview bundle");
        assert!(scan.errors.is_empty(), "{:#?}", scan.errors);
        assert_eq!(scan.pets.len(), 1);
        let pet = &scan.pets[0];
        assert_eq!(pet.id, "codex");
        assert_eq!(pet.version, 2);
        assert_eq!((pet.width, pet.height), (1536, 2288));
        assert!(
            pet.spritesheet_path
                .ends_with("webview.asar!/webview/assets/codex-spritesheet-v2.bbbb.png"),
            "{}",
            pet.spritesheet_path
        );
        assert!(
            pet.manifest_path
                .ends_with("webview.asar!/builtin/codex/pet.json"),
            "{}",
            pet.manifest_path
        );
        let bytes = read_asset_locator(&pet.spritesheet_path)
            .expect("ASAR locator")
            .expect("read webview ASAR pet");
        assert_eq!(bytes, full_v2);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn builtin_scan_skips_companion_single_row_assets_without_diagnostics() {
        let (root, resources) = temporary_bundle_resources("builtin-companion");
        let single_row = png_with_dimensions(1536, 208);
        let json = format!(
            r#"{{"files":{{"assets":{{"files":{{"bsod-spritesheet-v5.only.png":{{"size":{},"offset":"0"}}}}}}}}}}"#,
            single_row.len()
        );
        fs::write(
            resources.join("webview.asar"),
            asar_bytes(&json, &single_row),
        )
        .unwrap();

        let bundle = CodexBundle {
            path: root.join("ChatGPT.app"),
            version: Some("fixture".into()),
        };
        let scan = builtin_pets(&bundle).expect("scan companion-only bundle");
        assert!(scan.pets.is_empty());
        assert!(scan.errors.is_empty(), "{:#?}", scan.errors);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn builtin_scan_keeps_other_archive_when_one_is_corrupt() {
        let (root, resources) = temporary_bundle_resources("builtin-corrupt");
        let full_v1: &[u8] = include_bytes!("../../fixtures/v1-pet/spritesheet.png");
        fs::write(resources.join("webview.asar"), b"not an asar archive").unwrap();
        let app_json = format!(
            r#"{{"files":{{"assets":{{"files":{{"codex-spritesheet-v1.old.png":{{"size":{},"offset":"0"}}}}}}}}}}"#,
            full_v1.len()
        );
        fs::write(resources.join("app.asar"), asar_bytes(&app_json, full_v1)).unwrap();

        let bundle = CodexBundle {
            path: root.join("ChatGPT.app"),
            version: Some("fixture".into()),
        };
        let scan = builtin_pets(&bundle).expect("scan partially readable bundle");
        assert_eq!(scan.pets.len(), 1);
        assert_eq!(scan.pets[0].id, "codex");
        assert!(scan.pets[0].spritesheet_path.contains("app.asar!/"));
        assert_eq!(scan.errors.len(), 1);
        assert!(
            scan.errors[0].0.ends_with("webview.asar"),
            "{:?}",
            scan.errors
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn extracts_id_and_prefers_numeric_asset_revision() {
        assert_eq!(
            asset_identity("null-signal-spritesheet-v7-hash.webp"),
            Some(("null-signal".into(), 7))
        );
        assert_eq!(asset_identity("not-a-pet.webp"), None);
    }

    #[test]
    fn rejects_parent_components_in_virtual_paths() {
        assert!(parse_asar_locator("asar:/Applications/ChatGPT.app!/../secret").is_none());
        assert!(
            parse_asar_locator("asar:/Applications/ChatGPT.app!/webview/assets/pet.webp").is_some()
        );
    }
}
