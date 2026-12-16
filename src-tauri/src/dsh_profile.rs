//! DeepSeek Harness plugin installation.
//!
//! The bridge plugin ships as a DSH bundle published on npm. Agent Cat installs
//! it with DSH's own installer (`dsh plugin --profile <name> add
//! dsh-session-agent-cat@<version>`), so the profile manifest, the bundle list,
//! and the patch layer stay owned by DSH.
//!
//! Older Agent Cat releases copied the package into
//! `$DSH_HOME/profiles/node_modules` and inserted a row into `cordis.patch.yml`
//! by hand. That legacy state is swept on the next install or uninstall, after
//! which the npm bundle takes over.

use crate::{config, tr};
use serde::Serialize;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// npm package name of the bridge plugin.
pub const PLUGIN_NAME: &str = "dsh-session-agent-cat";
/// Plugin version this Agent Cat build installs and verifies. Keep it in sync
/// with `plugins/dsh-session-agent-cat/package.json`; the npm release is
/// published by the Release workflow.
pub const PLUGIN_VERSION: &str = "0.1.5";

/// Marker the legacy installer inserted into a user patch layer.
const PATCH_MARKER: &str = "- id: session-agent-cat";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DshHookStatus {
    pub harness_home: String,
    pub patch_path: String,
    pub patch_exists: bool,
    pub plugin_source_exists: bool,
    pub installed: bool,
    pub legacy: bool,
    pub message: String,
}

fn dsh_home() -> Result<PathBuf, String> {
    if let Some(value) = std::env::var_os("DSH_HOME") {
        let value = PathBuf::from(value);
        if value.as_os_str().is_empty() {
            return Ok(config::home_dir()?.join(".dsh"));
        }
        return Ok(value);
    }
    Ok(config::home_dir()?.join(".dsh"))
}

fn profiles_dir(home: &Path) -> PathBuf {
    home.join("profiles")
}

fn profile_dir(home: &Path, profile: &str) -> PathBuf {
    profiles_dir(home).join(profile)
}

fn profile_names(home: &Path) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(profiles_dir(home)) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if path.is_dir() && name != "node_modules" {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    names
}

/// Resolve the profile to install into: the profile Agent Cat runs under when
/// DSH launched it, otherwise the `web` profile, otherwise the first profile
/// directory on this machine.
fn resolve_profile_from(home: &Path, configured: Option<&str>) -> String {
    if let Some(profile) = configured
        .map(str::trim)
        .filter(|profile| !profile.is_empty())
    {
        return profile.to_string();
    }
    if profile_dir(home, "web").is_dir() {
        return "web".to_string();
    }
    profile_names(home)
        .into_iter()
        .next()
        .unwrap_or_else(|| "web".to_string())
}

fn resolve_profile(home: &Path) -> String {
    let configured = std::env::var("DSH_PROFILE").ok();
    resolve_profile_from(home, configured.as_deref())
}

fn contains_marker(bytes: &[u8]) -> bool {
    bytes
        .windows(PATCH_MARKER.len())
        .any(|window| window == PATCH_MARKER.as_bytes())
}

fn patch_contains_marker(path: &Path) -> bool {
    fs::read(path)
        .map(|bytes| contains_marker(&bytes))
        .unwrap_or(false)
}

fn profile_patch(home: &Path, profile: &str) -> PathBuf {
    profile_dir(home, profile).join("cordis.patch.yml")
}

fn legacy_marker_in_home_patch(home: &Path) -> bool {
    let path = home.join("cordis.patch.yml");
    path.is_file() && patch_contains_marker(&path)
}

fn legacy_marker_in_profile_patch(home: &Path, profile: &str) -> bool {
    let path = profile_patch(home, profile);
    path.is_file() && patch_contains_marker(&path)
}

/// Remove our `- insert:` block from one patch layer. Files without the marker
/// are left untouched, including unreadable or non-UTF-8 layers that belong to
/// the user.
fn remove_marker_from_patch(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Ok(());
    }
    let bytes = fs::read(path).map_err(|error| {
        tr!(
            "Failed to read {path}: {error}",
            path = path.display(),
            error = error
        )
    })?;
    if !contains_marker(&bytes) {
        return Ok(());
    }
    let content = String::from_utf8(bytes).map_err(|_| {
        tr!(
            "{path} is not UTF-8 text, so the legacy plugin entry cannot be cleaned automatically",
            path = path.display()
        )
    })?;
    let updated = remove_insert_block(&content);
    if updated == content {
        return Ok(());
    }
    config::atomic_write(path, updated.as_bytes()).map_err(|error| {
        tr!(
            "Failed to write {path}: {error}. Close the program that holds the file and try again",
            path = path.display(),
            error = error
        )
    })
}

/// A resolved way to run the DSH CLI. GUI launches inherit a minimal PATH, so
/// the launcher either points at `dsh` itself or at a Node runtime plus the
/// package entry, whichever the machine actually has.
struct DshLauncher {
    program: PathBuf,
    prefix_args: Vec<PathBuf>,
    prepend_paths: Vec<PathBuf>,
    via_shell: bool,
}

fn find_dsh_launcher() -> Option<DshLauncher> {
    if let Some(program) = find_dsh_program() {
        let mut prepend_paths = Vec::new();
        if let Some(parent) = program.parent() {
            prepend_paths.push(parent.to_path_buf());
        }
        // npm shims (`dsh.cmd` on Windows, the `/bin/sh` wrapper on Unix) run
        // `node` from PATH, so the runtime has to stay resolvable too.
        if let Some(node) = find_node() {
            if let Some(parent) = node.parent() {
                let parent = parent.to_path_buf();
                if !prepend_paths.contains(&parent) {
                    prepend_paths.push(parent);
                }
            }
        }
        return Some(DshLauncher {
            prepend_paths,
            via_shell: is_shell_script(&program),
            program,
            prefix_args: Vec::new(),
        });
    }
    let package = find_dsh_package()?;
    let node = find_node()?;
    let mut prepend_paths = Vec::new();
    if let Some(parent) = node.parent() {
        prepend_paths.push(parent.to_path_buf());
    }
    Some(DshLauncher {
        prepend_paths,
        via_shell: false,
        program: node,
        prefix_args: vec![package.join("lib").join("bin.js")],
    })
}

fn is_shell_script(program: &Path) -> bool {
    #[cfg(windows)]
    {
        program
            .extension()
            .map(|extension| {
                let extension = extension.to_string_lossy().to_ascii_lowercase();
                extension == "cmd" || extension == "bat"
            })
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        let _ = program;
        false
    }
}

fn find_dsh_program() -> Option<PathBuf> {
    path_program("dsh")
        .or_else(|| login_shell_program("dsh"))
        .or_else(|| dsh_candidates().into_iter().find(|path| path.is_file()))
}

fn find_node() -> Option<PathBuf> {
    if let Some(node) = std::env::var_os("DSH_NODE_EXECUTABLE")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
    {
        return Some(node);
    }
    path_program("node")
        .or_else(|| login_shell_program("node"))
        .or_else(|| node_candidates().into_iter().find(|path| path.is_file()))
}

#[cfg(windows)]
fn path_program(name: &str) -> Option<PathBuf> {
    let output = Command::new("where").arg(name).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .find_map(windows_launchable)
}

/// `where` also lists the extensionless npm shim, which is a shell script that
/// CreateProcess cannot start. Resolve it to the `.cmd` sibling and keep only
/// launchable files.
#[cfg(windows)]
fn windows_launchable(path: PathBuf) -> Option<PathBuf> {
    match path
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .as_deref()
    {
        Some("exe") | Some("com") | Some("cmd") | Some("bat") => Some(path),
        Some(_) => None,
        None => {
            let cmd = path.with_extension("cmd");
            cmd.is_file().then_some(cmd)
        }
    }
}

#[cfg(not(windows))]
fn path_program(name: &str) -> Option<PathBuf> {
    let output = Command::new("which").arg(name).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    path.is_file().then_some(path)
}

#[cfg(windows)]
fn login_shell_program(_name: &str) -> Option<PathBuf> {
    None
}

#[cfg(unix)]
fn login_shell_program(name: &str) -> Option<PathBuf> {
    // A GUI launch does not see the PATH a terminal builds from nvm, Volta,
    // Homebrew or a global npm prefix; ask the login shell instead.
    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/zsh".into());
    let output = Command::new(shell)
        .args(["-lc", &format!("command -v {name}")])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    first_existing_path(&String::from_utf8_lossy(&output.stdout))
}

/// Take the last non-empty line that names an existing file. Login shells print
/// banners and prompt text to stdout, so the whole output is not a path.
#[cfg(unix)]
fn first_existing_path(output: &str) -> Option<PathBuf> {
    output
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

#[cfg(windows)]
fn dsh_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for variable in ["APPDATA", "ProgramFiles", "LOCALAPPDATA"] {
        let Some(root) = std::env::var_os(variable) else {
            continue;
        };
        let root = PathBuf::from(root);
        candidates.push(root.join("npm").join("dsh.cmd"));
        candidates.push(root.join("nodejs").join("dsh.cmd"));
    }
    candidates
}

#[cfg(not(windows))]
fn dsh_candidates() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = [
        "/usr/local/bin/dsh",
        "/opt/homebrew/bin/dsh",
        "/usr/bin/dsh",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    let Some(home) = std::env::var_os("HOME") else {
        return candidates;
    };
    let home = PathBuf::from(home);
    candidates.push(home.join(".npm-global").join("bin").join("dsh"));
    candidates.push(home.join(".local").join("bin").join("dsh"));
    candidates.push(home.join(".volta").join("bin").join("dsh"));
    let versions = home.join(".nvm").join("versions").join("node");
    if let Ok(entries) = fs::read_dir(versions) {
        for entry in entries.flatten() {
            let candidate = entry.path().join("bin").join("dsh");
            if candidate.is_file() {
                candidates.push(candidate);
            }
        }
    }
    candidates
}

#[cfg(windows)]
fn node_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(variable) {
            candidates.push(PathBuf::from(root).join("nodejs").join("node.exe"));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        candidates.push(local.join("Volta").join("bin").join("node.exe"));
        let fnm = local.join("fnm").join("node-versions");
        if let Ok(entries) = fs::read_dir(fnm) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("installation").join("node.exe");
                if candidate.is_file() {
                    candidates.push(candidate);
                }
            }
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let nvm = PathBuf::from(appdata).join("nvm");
        if let Ok(entries) = fs::read_dir(nvm) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("node.exe");
                if candidate.is_file() {
                    candidates.push(candidate);
                }
            }
        }
    }
    candidates
}

#[cfg(not(windows))]
fn node_candidates() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = [
        "/usr/local/bin/node",
        "/opt/homebrew/bin/node",
        "/usr/bin/node",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    let Some(home) = std::env::var_os("HOME") else {
        return candidates;
    };
    let home = PathBuf::from(home);
    candidates.push(home.join(".volta").join("bin").join("node"));
    candidates.push(home.join(".npm-global").join("bin").join("node"));
    candidates.push(home.join(".local").join("bin").join("node"));
    // nvm keeps `bin/node` beside each version; fnm nests an `installation`
    // directory under it.
    if let Ok(entries) = fs::read_dir(home.join(".nvm").join("versions").join("node")) {
        for entry in entries.flatten() {
            let candidate = entry.path().join("bin").join("node");
            if candidate.is_file() {
                candidates.push(candidate);
            }
        }
    }
    if let Ok(entries) = fs::read_dir(
        home.join(".local")
            .join("share")
            .join("fnm")
            .join("node-versions"),
    ) {
        for entry in entries.flatten() {
            let candidate = entry.path().join("installation").join("bin").join("node");
            if candidate.is_file() {
                candidates.push(candidate);
            }
        }
    }
    candidates
}

/// Locate an installed `@deepseek-ai/dsh` package: the running installation's
/// directory when the environment exposes it, then the npx cache that
/// `npx @deepseek-ai/dsh` populates, then a global npm prefix.
fn find_dsh_package() -> Option<PathBuf> {
    if let Some(directory) = std::env::var_os("DSH_INSTALL_DIR")
        .map(PathBuf::from)
        .filter(|directory| is_dsh_package(directory))
    {
        return Some(directory);
    }
    let mut packages: Vec<PathBuf> = Vec::new();
    for cache in npm_cache_roots() {
        packages.extend(npx_packages(&cache));
    }
    for root in global_npm_roots() {
        let package = root.join("node_modules").join("@deepseek-ai").join("dsh");
        if is_dsh_package(&package) {
            packages.push(package);
        }
    }
    packages.into_iter().max_by_key(|package| {
        fs::metadata(package.join("package.json"))
            .and_then(|metadata| metadata.modified())
            .ok()
    })
}

fn is_dsh_package(directory: &Path) -> bool {
    if !directory.join("lib").join("bin.js").is_file() {
        return false;
    }
    let Ok(text) = fs::read_to_string(directory.join("package.json")) else {
        return false;
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|manifest| {
            manifest
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .as_deref()
        == Some("@deepseek-ai/dsh")
}

fn npx_packages(cache: &Path) -> Vec<PathBuf> {
    let mut packages = Vec::new();
    let Ok(entries) = fs::read_dir(cache.join("_npx")) else {
        return packages;
    };
    for entry in entries.flatten() {
        let package = entry
            .path()
            .join("node_modules")
            .join("@deepseek-ai")
            .join("dsh");
        if is_dsh_package(&package) {
            packages.push(package);
        }
    }
    packages
}

#[cfg(windows)]
fn npm_cache_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for variable in ["LOCALAPPDATA", "APPDATA"] {
        if let Some(root) = std::env::var_os(variable) {
            roots.push(PathBuf::from(root).join("npm-cache"));
        }
    }
    roots
}

#[cfg(not(windows))]
fn npm_cache_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".npm"));
    }
    roots
}

#[cfg(windows)]
fn global_npm_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(appdata).join("npm"));
    }
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        roots.push(PathBuf::from(program_files).join("nodejs"));
    }
    roots
}

#[cfg(not(windows))]
fn global_npm_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = ["/usr/local/lib", "/opt/homebrew/lib"]
        .into_iter()
        .map(PathBuf::from)
        .collect();
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        roots.push(home.join(".npm-global").join("lib"));
        roots.push(home.join(".local").join("lib"));
    }
    roots
}

fn dsh_plugin_args(profile: &str, action: &str, target: &str) -> Vec<String> {
    vec![
        "plugin".to_string(),
        "--profile".to_string(),
        profile.to_string(),
        action.to_string(),
        target.to_string(),
    ]
}

fn run_dsh(args: &[String]) -> Result<(), String> {
    let launcher = find_dsh_launcher().ok_or_else(|| {
        tr!("Could not find dsh or Node.js. Install Node.js and DeepSeek Harness (npx @deepseek-ai/dsh works too), or add the dsh directory to PATH and try again.")
    })?;
    let mut command = if launcher.via_shell {
        // `dsh` is a `.cmd` shim on Windows, which CreateProcess cannot launch
        // directly.
        let mut command = Command::new("cmd");
        command.arg("/C").arg(&launcher.program);
        command
    } else {
        Command::new(&launcher.program)
    };
    command.args(&launcher.prefix_args);
    // `dsh` is a Node script (or a `.cmd` shim that runs one), so the sibling
    // `node` has to resolve even when the GUI inherited a minimal PATH.
    if !launcher.prepend_paths.is_empty() {
        let mut paths = launcher.prepend_paths.clone();
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        if let Ok(joined) = std::env::join_paths(paths) {
            command.env("PATH", joined);
        }
    }
    let output = command.args(args).output().map_err(|error| {
        tr!(
            "Unable to run {program}: {error}",
            program = launcher.program.display(),
            error = error
        )
    })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let detail = if stderr.is_empty() { stdout } else { stderr };
    Err(tr!("dsh plugin failed: {detail}", detail = detail))
}

fn profile_manifest(home: &Path, profile: &str) -> Option<Value> {
    let text = fs::read_to_string(profile_dir(home, profile).join("package.json")).ok()?;
    serde_json::from_str(&text).ok()
}

fn installed_version(home: &Path, profile: &str) -> Option<String> {
    let manifest = profile_dir(home, profile)
        .join("node_modules")
        .join(PLUGIN_NAME)
        .join("package.json");
    let text = fs::read_to_string(manifest).ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    json.get("version")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn managed_entry(home: &Path, profile: &str) -> (bool, bool) {
    let manifest = profile_manifest(home, profile);
    let dependency = manifest
        .as_ref()
        .and_then(|json| json.get("dependencies"))
        .and_then(|dependencies| dependencies.get(PLUGIN_NAME))
        .is_some();
    let bundled = manifest
        .as_ref()
        .and_then(|json| json.pointer("/dsh/profile/bundles"))
        .and_then(Value::as_array)
        .is_some_and(|bundles| {
            bundles
                .iter()
                .any(|item| item.as_str() == Some(PLUGIN_NAME))
        });
    (dependency, bundled)
}

pub fn status() -> Result<DshHookStatus, String> {
    status_at(&dsh_home()?)
}

fn status_at(home: &Path) -> Result<DshHookStatus, String> {
    let profile = resolve_profile(home);
    let manifest_path = profile_dir(home, &profile).join("package.json");
    let (dependency, bundled) = managed_entry(home, &profile);
    let plugin_source_exists = profile_dir(home, &profile)
        .join("node_modules")
        .join(PLUGIN_NAME)
        .join("package.json")
        .is_file();
    let legacy_home = legacy_marker_in_home_patch(home);
    let legacy_profile = legacy_marker_in_profile_patch(home, &profile);
    let legacy = legacy_home || legacy_profile;
    let installed = dependency && bundled && plugin_source_exists && !legacy;
    let message = if legacy_home {
        tr!(
            "A legacy patch row was found at the home level: {path}. Delete its session-agent-cat row and try again",
            path = home.join("cordis.patch.yml").display()
        )
    } else if legacy_profile {
        tr!(
            "A legacy install was detected; connecting will clean up the old entry in {path}",
            path = profile_patch(home, &profile).display()
        )
    } else if installed {
        match installed_version(home, &profile).as_deref() {
            Some(version) if version == PLUGIN_VERSION => {
                tr!(
                    "DeepSeek Harness plugin {version} is installed",
                    version = PLUGIN_VERSION
                )
            }
            Some(version) => tr!(
                "Plugin version {installed} differs from the {expected} Agent Cat expects; reconnect to update",
                installed = version,
                expected = PLUGIN_VERSION
            ),
            None => tr!("The plugin installation is incomplete; reconnect to repair it"),
        }
    } else if dependency || bundled {
        tr!("The plugin installation is incomplete; reconnect to repair it")
    } else {
        tr!("The DeepSeek Harness plugin is not installed yet")
    };
    Ok(DshHookStatus {
        harness_home: home.to_string_lossy().to_string(),
        patch_path: manifest_path.to_string_lossy().to_string(),
        patch_exists: manifest_path.is_file(),
        plugin_source_exists,
        installed,
        legacy,
        message,
    })
}

pub fn install() -> Result<DshHookStatus, String> {
    install_at(&dsh_home()?)
}

fn install_at(home: &Path) -> Result<DshHookStatus, String> {
    let profile = resolve_profile(home);

    // A home-level row applies to every profile, so changing it is the user's
    // call. Installing beside it would duplicate the row id.
    let home_patch = home.join("cordis.patch.yml");
    if home_patch.is_file() && patch_contains_marker(&home_patch) {
        return Err(tr!(
            "A legacy patch row was found at the home level: {path}. A home-level patch affects every profile; delete its session-agent-cat row and try again.",
            path = home_patch.display()
        ));
    }

    // The legacy installer wrote the target profile's row by hand. Snapshot it
    // so a failed `dsh plugin add` can restore the working bridge.
    let patch = profile_patch(home, &profile);
    let previous = if patch.is_file() && patch_contains_marker(&patch) {
        Some(fs::read_to_string(&patch).map_err(|error| {
            tr!(
                "Failed to read the legacy plugin config {path}: {error}",
                path = patch.display(),
                error = error
            )
        })?)
    } else {
        None
    };
    remove_marker_from_patch(&patch)?;

    if let Err(error) = run_dsh(&dsh_plugin_args(
        &profile,
        "add",
        &format!("{PLUGIN_NAME}@{PLUGIN_VERSION}"),
    )) {
        if let Some(previous) = previous {
            let _ = config::atomic_write(&patch, previous.as_bytes());
        }
        return Err(error);
    }
    status_at(home)
}

pub fn uninstall() -> Result<DshHookStatus, String> {
    uninstall_at(&dsh_home()?)
}

fn uninstall_at(home: &Path) -> Result<DshHookStatus, String> {
    let profile = resolve_profile(home);
    // A profile that never had the bundle makes pnpm fail, but the legacy sweep
    // is still the right outcome. Report the dsh failure only when the profile
    // still records the managed install.
    let removed = run_dsh(&dsh_plugin_args(&profile, "remove", PLUGIN_NAME));
    remove_marker_from_patch(&profile_patch(home, &profile))?;
    let status = status_at(home)?;
    let (dependency, bundled) = managed_entry(home, &profile);
    match removed {
        Ok(()) => Ok(status),
        Err(_) if !dependency && !bundled => Ok(status),
        Err(error) => Err(error),
    }
}

/// Identity of the shipped plugin version. Hook verification bases "connected"
/// on this, so a plugin update invalidates previously persisted state.
pub fn source_fingerprint() -> String {
    format!("{PLUGIN_NAME}@{PLUGIN_VERSION}")
}

/// Remove our `- insert:` block from the patch text, restoring `[]` when the
/// result would otherwise be an empty list.
///
/// We locate the `- insert:` line that is immediately followed by our marker
/// and drop that row plus every following indented or blank line, stopping at
/// the next top-level line. Deleting by indentation boundary (instead of a
/// fixed line count) means a hand-edited block can never make us remove
/// unrelated user content. Line endings (LF or CRLF) are preserved for every
/// line we do not remove.
fn remove_insert_block(content: &str) -> String {
    if !content.contains(PATCH_MARKER) {
        return content.to_string();
    }
    let mut segments = Vec::new();
    let mut cursor = 0;
    while cursor < content.len() {
        let end = content[cursor..]
            .find('\n')
            .map(|offset| cursor + offset + 1)
            .unwrap_or(content.len());
        segments.push(&content[cursor..end]);
        cursor = end;
    }
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut kept = Vec::new();
    let mut index = 0;
    while index < segments.len() {
        let is_our_insert = segments[index].trim() == "- insert:"
            && segments
                .get(index + 1)
                .is_some_and(|next| next.trim_start().starts_with(PATCH_MARKER));
        if is_our_insert {
            // Consume the `- insert:` row, then every indented or blank line
            // that still belongs to it.
            index += 1;
            while index < segments.len() {
                let bare = segments[index].trim_end_matches(['\r', '\n']);
                let belongs_to_block =
                    bare.trim().is_empty() || bare.chars().next().is_some_and(char::is_whitespace);
                if !belongs_to_block {
                    break;
                }
                index += 1;
            }
            continue;
        }
        kept.push(segments[index]);
        index += 1;
    }
    // Drop trailing blank lines left by the removed block.
    while kept.last().is_some_and(|line| line.trim().is_empty()) {
        kept.pop();
    }
    let mut result = kept.concat();
    if !result.is_empty() && !result.ends_with('\n') {
        result.push_str(newline);
    }
    // If the list no longer has any entries (only comments/blank lines remain),
    // restore the canonical empty-list marker.
    let has_list_item = kept.iter().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with("- ") || trimmed == "[]" || trimmed.starts_with("- insert:")
    });
    if !has_list_item {
        let mut restored = result.trim_end().to_string();
        if !restored.is_empty() && !restored.ends_with('\n') {
            restored.push_str(newline);
        }
        restored.push_str("[]");
        restored.push_str(newline);
        return restored;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(name: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "agent-cat-dsh-{name}-{}-{nonce}",
            std::process::id()
        ))
    }

    fn write_profile(home: &Path, profile: &str, bundled: bool) {
        let dir = profile_dir(home, profile);
        let package = dir.join("node_modules").join(PLUGIN_NAME);
        fs::create_dir_all(&package).unwrap();
        fs::write(
            package.join("package.json"),
            format!(r#"{{"name":"{PLUGIN_NAME}","version":"{PLUGIN_VERSION}"}}"#),
        )
        .unwrap();
        let bundles = if bundled {
            format!(r#"["@deepseek-ai/dsh-base","{PLUGIN_NAME}"]"#)
        } else {
            r#"["@deepseek-ai/dsh-base"]"#.to_string()
        };
        let manifest = format!(
            r#"{{"name":"dsh-profile-{profile}","private":true,"dependencies":{{"{PLUGIN_NAME}":"{PLUGIN_VERSION}"}},"dsh":{{"profile":{{"bundles":{bundles}}}}}}}"#
        );
        fs::write(dir.join("package.json"), manifest).unwrap();
    }

    #[test]
    fn resolve_profile_prefers_the_configured_profile() {
        let home = temp_home("resolve-configured");
        fs::create_dir_all(profile_dir(&home, "web")).unwrap();
        fs::create_dir_all(profile_dir(&home, "desktop")).unwrap();

        assert_eq!(resolve_profile_from(&home, Some("desktop")), "desktop");

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn resolve_profile_falls_back_to_web_then_the_first_profile() {
        let home = temp_home("resolve-fallback");
        fs::create_dir_all(profile_dir(&home, "headless")).unwrap();
        assert_eq!(resolve_profile_from(&home, None), "headless");

        fs::create_dir_all(profile_dir(&home, "web")).unwrap();
        assert_eq!(resolve_profile_from(&home, None), "web");

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn status_requires_the_dependency_and_the_bundle_row() {
        let home = temp_home("status");
        write_profile(&home, "web", true);

        let status = status_at(&home).unwrap();
        assert!(status.installed);
        assert!(status.plugin_source_exists);
        assert_eq!(
            status.patch_path,
            profile_dir(&home, "web")
                .join("package.json")
                .to_string_lossy()
        );
        assert!(status.message.contains(PLUGIN_VERSION));

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn status_reports_a_missing_bundle_row_as_incomplete() {
        let home = temp_home("status-unlisted");
        write_profile(&home, "web", false);

        let status = status_at(&home).unwrap();
        assert!(!status.installed);
        assert!(status.message.contains("incomplete"));

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn status_reports_an_absent_plugin() {
        let home = temp_home("status-absent");
        fs::create_dir_all(profile_dir(&home, "web")).unwrap();

        let status = status_at(&home).unwrap();
        assert!(!status.installed);
        assert!(!status.plugin_source_exists);
        assert!(status.message.contains("not installed"));

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn profile_patch_marker_keeps_the_managed_state_incomplete_until_cleanup() {
        let home = temp_home("legacy-profile");
        write_profile(&home, "web", true);
        let patch = profile_patch(&home, "web");
        fs::write(
            &patch,
            "# comment\n- insert:\n    - id: session-agent-cat\n      name: 'dsh-session-agent-cat'\n      config:\n        enabled: true\n",
        )
        .unwrap();

        let status = status_at(&home).unwrap();
        assert!(status.legacy);
        assert!(!status.installed);
        assert!(status.message.contains("legacy"));

        remove_marker_from_patch(&patch).unwrap();
        let cleaned = fs::read_to_string(&patch).unwrap();
        assert!(!cleaned.contains(PATCH_MARKER));
        assert!(cleaned.contains("# comment"));
        assert!(status_at(&home).unwrap().installed);

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn home_patch_marker_refuses_to_install() {
        let home = temp_home("legacy-home");
        fs::create_dir_all(profile_dir(&home, "web")).unwrap();
        let home_patch = home.join("cordis.patch.yml");
        fs::write(
            &home_patch,
            "- insert:\n    - id: session-agent-cat\n      name: 'dsh-session-agent-cat'\n",
        )
        .unwrap();

        let error = install_at(&home).unwrap_err();
        assert!(error.contains("home"));
        assert!(fs::read_to_string(&home_patch)
            .unwrap()
            .contains(PATCH_MARKER));

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn binary_patch_without_marker_is_ignored() {
        let home = temp_home("binary-patch");
        let patch = profile_patch(&home, "web");
        fs::create_dir_all(patch.parent().unwrap()).unwrap();
        fs::write(&patch, [0xFF, 0xFE, 0x00, 0x01]).unwrap();

        assert!(!patch_contains_marker(&patch));
        remove_marker_from_patch(&patch).unwrap();

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn npx_cache_package_is_discovered() {
        let home = temp_home("npx-cache");
        let package = home
            .join("_npx")
            .join("abc123")
            .join("node_modules")
            .join("@deepseek-ai")
            .join("dsh");
        fs::create_dir_all(package.join("lib")).unwrap();
        fs::write(package.join("lib").join("bin.js"), "").unwrap();
        fs::write(
            package.join("package.json"),
            r#"{"name":"@deepseek-ai/dsh","version":"0.3.0-rc.2"}"#,
        )
        .unwrap();

        assert_eq!(npx_packages(&home), vec![package.clone()]);
        assert!(is_dsh_package(&package));

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn npx_cache_ignores_packages_without_the_dsh_name() {
        let home = temp_home("npx-other");
        let package = home
            .join("_npx")
            .join("abc")
            .join("node_modules")
            .join("@deepseek-ai")
            .join("dsh");
        fs::create_dir_all(package.join("lib")).unwrap();
        fs::write(package.join("lib").join("bin.js"), "").unwrap();
        fs::write(package.join("package.json"), r#"{"name":"other"}"#).unwrap();

        assert!(npx_packages(&home).is_empty());

        fs::remove_dir_all(&home).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_launcher_skips_the_extensionless_npm_shim() {
        let home = temp_home("win-launcher");
        fs::create_dir_all(&home).unwrap();
        let shim = home.join("dsh");
        let cmd = home.join("dsh.cmd");
        fs::write(&shim, "").unwrap();
        fs::write(&cmd, "").unwrap();

        assert_eq!(windows_launchable(shim), Some(cmd));

        let exe = home.join("dsh.exe");
        fs::write(&exe, "").unwrap();
        assert_eq!(windows_launchable(exe.clone()), Some(exe));

        let ps1 = home.join("dsh.ps1");
        fs::write(&ps1, "").unwrap();
        assert_eq!(windows_launchable(ps1), None);

        fs::remove_dir_all(&home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn login_shell_output_skips_printed_banners() {
        let home = temp_home("login-shell");
        fs::create_dir_all(&home).unwrap();
        let node = home.join("node");
        fs::write(&node, "").unwrap();

        let output = format!("welcome to zsh\n{}\n", node.display());
        assert_eq!(first_existing_path(&output), Some(node));
        assert_eq!(first_existing_path("banner only\n"), None);

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn plugin_manifest_matches_the_installed_version() {
        let manifest: Value = serde_json::from_str(include_str!(
            "../../plugins/dsh-session-agent-cat/package.json"
        ))
        .expect("plugin manifest is valid JSON");

        assert_eq!(manifest["name"], PLUGIN_NAME);
        assert_eq!(manifest["version"], PLUGIN_VERSION);
        assert_eq!(manifest["dsh"]["bundle"]["patch"], "./cordis.patch.yml");
    }

    #[test]
    fn add_and_remove_commands_target_the_resolved_profile() {
        assert_eq!(
            dsh_plugin_args("web", "add", "dsh-session-agent-cat@0.1.5"),
            vec![
                "plugin",
                "--profile",
                "web",
                "add",
                "dsh-session-agent-cat@0.1.5"
            ]
        );
        assert_eq!(
            dsh_plugin_args("desktop", "remove", PLUGIN_NAME),
            vec!["plugin", "--profile", "desktop", "remove", PLUGIN_NAME]
        );
    }

    #[test]
    fn remove_restores_an_empty_list() {
        let content = "# comment\n- insert:\n    - id: session-agent-cat\n      name: 'dsh-session-agent-cat'\n      config:\n        enabled: true\n";
        let updated = remove_insert_block(content);
        assert!(!updated.contains(PATCH_MARKER));
        assert!(updated.contains("[]"));
    }

    #[test]
    fn remove_is_idempotent_without_our_marker() {
        let content = "# user comment\n[]\n";
        assert_eq!(remove_insert_block(content), content);
    }

    #[test]
    fn remove_preserves_crlf_line_endings() {
        let content = "# comment\r\n- insert:\r\n    - id: session-agent-cat\r\n      name: 'dsh-session-agent-cat'\r\n";
        let updated = remove_insert_block(content);
        assert!(!updated.contains(PATCH_MARKER));
        assert!(updated.ends_with("[]\r\n"));
    }

    #[test]
    fn remove_stops_at_the_next_top_level_line_after_a_hand_edited_block() {
        let content = "- insert:\n    - id: session-agent-cat\n      name: 'dsh-session-agent-cat'\n\n- disable:\n    id: some-plugin\n";
        let updated = remove_insert_block(content);
        assert_eq!(updated, "- disable:\n    id: some-plugin\n");
    }
}
