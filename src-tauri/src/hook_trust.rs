//! Codex hook trust status.
//!
//! Codex (both the standalone CLI and the runtime bundled inside the ChatGPT
//! desktop app) only executes a user hook after it has been trusted:
//! `~/.codex/config.toml` stores a `trusted_hash` under
//! `[hooks.state."<hooks.json>:<event>:<group>:<handler>"]` and compares it
//! with a hash of the normalized hook declaration. A new or edited hook is
//! reported as review-required in Codex's Hooks page and does not run.
//!
//! Agent Cat cannot ask Codex for that state (`codex` has no `hooks`
//! subcommand; the TUI/app-server only expose it over their own RPC), so this
//! module reproduces the two pieces that matter: the declaration hash and the
//! `[hooks.state]` table. The hash shape was verified against a real
//! `hooks.json` / `config.toml` pair: sha256 over the compact, key-sorted JSON
//! of `{event_name, matcher?, hooks: [{async: false, command, timeout, type: "command"}]}`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{collections::HashMap, fs, path::Path};

/// Codex uses 600 seconds when a command hook leaves `timeout` out.
const DEFAULT_COMMAND_TIMEOUT_SEC: u64 = 600;
/// `SessionEnd` and `Interrupt` hooks default to 1 second and clamp to at most
/// 3 seconds (`codex-rs/hooks/src/events/session_end.rs`).
const SESSION_END_DEFAULT_TIMEOUT_SEC: u64 = 1;
const SESSION_END_MAX_TIMEOUT_SEC: u64 = 3;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexTrustSummary {
    /// Agent Cat handlers found in `hooks.json` for the expected events.
    pub installed: usize,
    /// Handlers whose declaration hash equals the `trusted_hash` Codex stored.
    pub trusted: usize,
    /// Installed events Codex will not run until the user trusts them.
    pub untrusted_events: Vec<String>,
}

/// Compare Agent Cat's installed Codex handlers with Codex's persisted trust
/// state. Missing or unreadable trust state counts as untrusted.
pub fn codex_trust(
    hooks_path: &Path,
    root: &Value,
    expected_command: &str,
    events: &[&str],
) -> CodexTrustSummary {
    let config_path = hooks_path.with_file_name("config.toml");
    let states = fs::read_to_string(&config_path)
        .map(|text| parse_hook_state(&text))
        .unwrap_or_default();
    let host_path = hooks_path.to_string_lossy().to_string();
    let mut summary = CodexTrustSummary::default();

    for event in events {
        let Some(groups) = root
            .get("hooks")
            .and_then(|hooks| hooks.get(event))
            .and_then(Value::as_array)
        else {
            continue;
        };
        'find_handler: for (group_index, group) in groups.iter().enumerate() {
            let Some(handlers) = group.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for (handler_index, handler) in handlers.iter().enumerate() {
                let Some(declared_command) = handler.get("command").and_then(Value::as_str) else {
                    continue;
                };
                let windows_command = handler.get("commandWindows").and_then(Value::as_str);
                let ours = declared_command == expected_command
                    || windows_command == Some(expected_command);
                if !ours || handler.get("type").and_then(Value::as_str) != Some("command") {
                    continue;
                }
                // Codex hashes the command it would actually run on this host.
                let normalized_command = if cfg!(windows) {
                    windows_command.unwrap_or(declared_command)
                } else {
                    declared_command
                };
                let raw_matcher = group.get("matcher").and_then(Value::as_str);
                let matcher = identity_matcher(event, raw_matcher);
                let timeout = handler
                    .get("timeout")
                    .and_then(Value::as_u64)
                    .or_else(|| handler.get("timeout_sec").and_then(Value::as_u64));
                let is_async = handler
                    .get("async")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let expected =
                    declaration_hash(event, normalized_command, timeout, matcher, is_async);
                let key = format!(
                    "{host_path}:{}:{}:{}",
                    event_label(event),
                    group_index,
                    handler_index
                );
                let trusted =
                    state_hash(&states, &key, hooks_path, event, group_index, handler_index)
                        .is_some_and(|recorded| recorded == expected);
                summary.installed += 1;
                if trusted {
                    summary.trusted += 1;
                } else {
                    summary.untrusted_events.push(event.to_string());
                }
                break 'find_handler;
            }
        }
    }
    summary
}

fn state_hash<'a>(
    states: &'a HashMap<String, String>,
    exact_key: &str,
    hooks_path: &Path,
    event: &str,
    group_index: usize,
    handler_index: usize,
) -> Option<&'a str> {
    if let Some(hash) = states.get(exact_key) {
        return Some(hash.as_str());
    }
    // Path spelling can differ between what Codex wrote and what we read
    // (separators, drive-letter case on Windows). Fall back to matching the
    // event/indices suffix and comparing the path portion loosely.
    let suffix = format!(":{}:{}:{}", event_label(event), group_index, handler_index);
    let wanted = normalize_path(&hooks_path.to_string_lossy());
    states
        .iter()
        .find(|(key, _)| {
            key.strip_suffix(suffix.as_str())
                .is_some_and(|prefix| normalize_path(prefix) == wanted)
        })
        .map(|(_, hash)| hash.as_str())
}

fn normalize_path(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

/// `PreToolUse` -> `pre_tool_use`, matching Codex's `hook_event_key_label`.
pub fn event_label(event: &str) -> String {
    let mut label = String::with_capacity(event.len() + 4);
    for (index, character) in event.char_indices() {
        if character.is_ascii_uppercase() && index > 0 {
            label.push('_');
        }
        label.push(character.to_ascii_lowercase());
    }
    label
}

/// Codex normalizes the matcher per event before hashing
/// (`matcher_pattern_for_event`); these events always match everything and
/// drop any configured matcher from the hook identity.
fn identity_matcher<'a>(event: &str, matcher: Option<&'a str>) -> Option<&'a str> {
    match event {
        "UserPromptSubmit" | "Stop" | "Interrupt" => None,
        _ => matcher,
    }
}

/// Codex's `hook_hash` for one Agent Cat command handler: `sha256:` followed by
/// the hex digest of the normalized declaration.
pub fn declaration_hash(
    event: &str,
    command: &str,
    timeout: Option<u64>,
    matcher: Option<&str>,
    is_async: bool,
) -> String {
    let mut handler = Map::new();
    handler.insert("async".into(), Value::Bool(is_async));
    handler.insert("command".into(), Value::String(command.to_string()));
    handler.insert(
        "timeout".into(),
        Value::from(normalized_timeout(event, timeout)),
    );
    handler.insert("type".into(), Value::String("command".to_string()));
    let mut identity = Map::new();
    identity.insert("event_name".into(), Value::String(event_label(event)));
    identity.insert("hooks".into(), Value::Array(vec![Value::Object(handler)]));
    if let Some(matcher) = matcher {
        identity.insert("matcher".into(), Value::String(matcher.to_string()));
    }
    let serialized = serde_json::to_string(&Value::Object(identity))
        .expect("a hook identity without non-string map keys always serializes");
    format!("sha256:{}", sha256_hex(serialized.as_bytes()))
}

fn normalized_timeout(event: &str, timeout: Option<u64>) -> u64 {
    match event {
        "SessionEnd" | "Interrupt" => timeout
            .unwrap_or(SESSION_END_DEFAULT_TIMEOUT_SEC)
            .clamp(1, SESSION_END_MAX_TIMEOUT_SEC),
        _ => timeout.unwrap_or(DEFAULT_COMMAND_TIMEOUT_SEC).max(1),
    }
}

/// Read `[hooks.state."<key>"] trusted_hash = "..."` entries from a Codex
/// `config.toml`. Only the subset Codex itself writes is parsed, so the crate
/// does not need a full TOML parser for one lookup table.
pub fn parse_hook_state(text: &str) -> HashMap<String, String> {
    let mut states = HashMap::new();
    let mut current: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            current = None;
            let Some(rest) = line.strip_prefix("[hooks.state.") else {
                continue;
            };
            let Some(key_literal) = rest.strip_suffix(']') else {
                continue;
            };
            let Some(key) = parse_toml_string(key_literal) else {
                continue;
            };
            current = Some(key);
            continue;
        }
        let Some(key) = current.as_ref() else {
            continue;
        };
        let Some(rest) = line.strip_prefix("trusted_hash") else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        if let Some(value) = parse_toml_string(value) {
            states.insert(key.clone(), value);
        }
    }
    states
}

/// Parse a TOML string literal: a basic `"..."` string (escapes processed) or
/// a literal `'...'` string (no escapes; `toml_edit` picks this form for keys
/// containing backslashes such as Windows paths).
fn parse_toml_string(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if let Some(inner) = strip_basic_string(raw) {
        return Some(unescape_basic_string(inner));
    }
    let inner = raw.strip_prefix('\'')?;
    let end = inner.find('\'')?;
    let rest = &inner[end + 1..];
    if rest.is_empty() || rest.trim_start().starts_with('#') {
        Some(inner[..end].to_string())
    } else {
        None
    }
}

fn strip_basic_string(value: &str) -> Option<&str> {
    let inner = value.strip_prefix('"')?;
    // Walk to the closing unescaped quote instead of using rsplit so a string
    // containing an escaped quote cannot swallow the end of the line.
    let mut escaped = false;
    for (index, character) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' {
            escaped = true;
        } else if character == '"' {
            return Some(&inner[..index]);
        }
    }
    None
}

fn unescape_basic_string(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => output.push('\n'),
            Some('r') => output.push('\r'),
            Some('t') => output.push('\t'),
            Some('"') => output.push('"'),
            Some('\\') => output.push('\\'),
            Some('b') => output.push('\u{8}'),
            Some('f') => output.push('\u{c}'),
            Some(other) => {
                // Unknown escape (including \uXXXX, which paths do not need):
                // keep the escaped character rather than dropping it.
                output.push(other);
            }
            None => output.push('\\'),
        }
    }
    output
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Self-contained SHA-256 (FIPS 180-4) so trust checks need no extra crate.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.as_chunks::<64>().0 {
        let mut words = [0u32; 64];
        for (index, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            words[index] = u32::from_be_bytes(*word);
        }
        for index in 16..64 {
            let s0 = words[index - 15].rotate_right(7)
                ^ words[index - 15].rotate_right(18)
                ^ (words[index - 15] >> 3);
            let s1 = words[index - 2].rotate_right(17)
                ^ words[index - 2].rotate_right(19)
                ^ (words[index - 2] >> 10);
            words[index] = words[index - 16]
                .wrapping_add(s0)
                .wrapping_add(words[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(choose)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(words[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    state.iter().map(|word| format!("{word:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SAMPLE_COMMAND: &str =
        "'/Applications/Agent Cat.app/Contents/MacOS/agent-cat' hook --agent codex >/dev/null 2>&1 || true";

    #[test]
    fn sha256_matches_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn event_labels_match_codex_snake_case_keys() {
        assert_eq!(event_label("PreToolUse"), "pre_tool_use");
        assert_eq!(event_label("PostToolUse"), "post_tool_use");
        assert_eq!(event_label("UserPromptSubmit"), "user_prompt_submit");
        assert_eq!(event_label("SessionEnd"), "session_end");
        assert_eq!(event_label("Interrupt"), "interrupt");
    }

    #[test]
    fn declaration_hash_matches_a_real_codex_trusted_hash() {
        // The same command and event produced this trusted_hash in a real
        // ~/.codex/config.toml written by Codex 0.178.
        assert_eq!(
            declaration_hash("PreToolUse", SAMPLE_COMMAND, Some(2), None, false),
            "sha256:fcccc8301df4121db56b88625963a690cf5dcd050dd5abe9c30fc4edc69d1084"
        );
        assert_ne!(
            declaration_hash("PreToolUse", SAMPLE_COMMAND, Some(3), None, false),
            declaration_hash("PreToolUse", SAMPLE_COMMAND, Some(2), None, false)
        );
        assert_ne!(
            declaration_hash("PreToolUse", SAMPLE_COMMAND, Some(2), None, false),
            declaration_hash("PreToolUse", SAMPLE_COMMAND, Some(2), Some("Bash"), false)
        );
        // Extra handlers that omit `timeout` normalize to Codex's 600 seconds.
        assert_eq!(
            declaration_hash("PreToolUse", SAMPLE_COMMAND, None, None, false),
            declaration_hash("PreToolUse", SAMPLE_COMMAND, Some(600), None, false)
        );
    }

    #[test]
    fn parses_hooks_state_tables_from_config_toml() {
        let text = r#"
model = "gpt-5"

[hooks.state]

[hooks.state."/Users/lrainner/.codex/hooks.json:pre_tool_use:0:0"]
trusted_hash = "sha256:fcccc8301df4121db56b88625963a690cf5dcd050dd5abe9c30fc4edc69d1084"

[hooks.state."/Users/lrainner/.codex/hooks.json:stop:0:0"]
trusted_hash = "sha256:27210a46e9315a7f562260a25406258e0ffec25ef5512bef0dc13ef6a94f2580"
enabled = true

[profiles.default]
model = "gpt-5"
"#;
        let states = parse_hook_state(text);
        assert_eq!(states.len(), 2);
        assert_eq!(
            states
                .get("/Users/lrainner/.codex/hooks.json:pre_tool_use:0:0")
                .map(String::as_str),
            Some("sha256:fcccc8301df4121db56b88625963a690cf5dcd050dd5abe9c30fc4edc69d1084")
        );
        assert_eq!(
            states
                .get("/Users/lrainner/.codex/hooks.json:stop:0:0")
                .map(String::as_str),
            Some("sha256:27210a46e9315a7f562260a25406258e0ffec25ef5512bef0dc13ef6a94f2580")
        );
        assert!(parse_hook_state("").is_empty());
    }

    #[test]
    fn unescapes_windows_style_paths_in_state_keys() {
        let text = "[hooks.state.\"C:\\\\Users\\\\me\\\\.codex\\\\hooks.json:stop:0:0\"]\ntrusted_hash = \"sha256:abc\"\n";
        let states = parse_hook_state(text);
        assert_eq!(
            states
                .get("C:\\Users\\me\\.codex\\hooks.json:stop:0:0")
                .map(String::as_str),
            Some("sha256:abc")
        );
    }

    fn toml_escape(value: &str) -> String {
        value.replace('\\', "\\\\").replace('"', "\\\"")
    }

    #[test]
    fn compares_installed_handlers_with_trusted_hashes() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("agent-cat-trust-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let hooks_path = dir.join("hooks.json");
        let hooks = json!({
            "hooks": {
                "PreToolUse": [{ "hooks": [{ "type": "command", "command": SAMPLE_COMMAND, "timeout": 2 }] }],
                "Stop": [{ "hooks": [{ "type": "command", "command": SAMPLE_COMMAND, "timeout": 2 }] }],
                "Interrupt": [{ "hooks": [{ "type": "command", "command": SAMPLE_COMMAND, "timeout": 2 }] }]
            }
        });
        let pre_tool_hash = declaration_hash("PreToolUse", SAMPLE_COMMAND, Some(2), None, false);
        // TOML basic strings interpret backslashes, so a Windows path has to be
        // escaped the same way Codex escapes it when it writes config.toml.
        let escaped_path = toml_escape(&hooks_path.display().to_string());
        let config = format!(
            "[hooks.state.\"{escaped_path}:pre_tool_use:0:0\"]\ntrusted_hash = \"{pre_tool_hash}\"\n\n[hooks.state.\"{escaped_path}:stop:0:0\"]\ntrusted_hash = \"sha256:stale\"\n"
        );
        fs::write(dir.join("config.toml"), config).unwrap();

        let events = ["PreToolUse", "Stop", "Interrupt"];
        let summary = codex_trust(&hooks_path, &hooks, SAMPLE_COMMAND, &events);
        assert_eq!(summary.installed, 3);
        assert_eq!(summary.trusted, 1);
        assert_eq!(
            summary.untrusted_events,
            vec!["Stop".to_string(), "Interrupt".to_string()]
        );

        // Without a config.toml nothing is trusted yet.
        fs::remove_file(dir.join("config.toml")).unwrap();
        let summary = codex_trust(&hooks_path, &hooks, SAMPLE_COMMAND, &events);
        assert_eq!(summary.installed, 3);
        assert_eq!(summary.trusted, 0);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn session_end_and_interrupt_use_codex_timeout_defaults_and_clamp() {
        // SessionEnd/Interrupt: omitted timeout means 1s, values above 3s clamp to 3s.
        assert_eq!(
            declaration_hash("SessionEnd", SAMPLE_COMMAND, None, None, false),
            declaration_hash("SessionEnd", SAMPLE_COMMAND, Some(1), None, false)
        );
        assert_eq!(
            declaration_hash("Interrupt", SAMPLE_COMMAND, Some(10), None, false),
            declaration_hash("Interrupt", SAMPLE_COMMAND, Some(3), None, false)
        );
        assert_ne!(
            declaration_hash("SessionEnd", SAMPLE_COMMAND, Some(2), None, false),
            declaration_hash("SessionEnd", SAMPLE_COMMAND, Some(3), None, false)
        );
        // The timeout Agent Cat writes (2s) is inside the clamp window and
        // stays 2 seconds (distinct from both 1s and the 3s upper bound).
        for other in [1, 3] {
            assert_ne!(
                declaration_hash("Interrupt", SAMPLE_COMMAND, Some(2), None, false),
                declaration_hash("Interrupt", SAMPLE_COMMAND, Some(other), None, false)
            );
        }
        // Other command hooks still default to 600s.
        assert_eq!(
            declaration_hash("PreToolUse", SAMPLE_COMMAND, None, None, false),
            declaration_hash("PreToolUse", SAMPLE_COMMAND, Some(600), None, false)
        );
    }

    #[test]
    fn matcher_is_ignored_for_events_that_codex_ignores_it_on() {
        for event in ["UserPromptSubmit", "Stop", "Interrupt"] {
            assert_eq!(identity_matcher(event, Some("*")), None);
            assert_eq!(identity_matcher(event, Some("Bash")), None);
        }
        assert_eq!(identity_matcher("PreToolUse", Some("Bash")), Some("Bash"));
        assert_eq!(identity_matcher("SessionEnd", Some("x")), Some("x"));
        assert_eq!(identity_matcher("PermissionRequest", None), None);
    }

    #[test]
    fn parse_hook_state_accepts_literal_single_quoted_keys_and_values() {
        let text = "[hooks.state.'C:\\Users\\me\\.codex\\hooks.json:stop:0:0']\ntrusted_hash = 'sha256:abc'\n";
        let states = parse_hook_state(text);
        assert_eq!(
            states
                .get("C:\\Users\\me\\.codex\\hooks.json:stop:0:0")
                .map(String::as_str),
            Some("sha256:abc")
        );
        // Literal strings cannot contain a single quote; a malformed header is skipped.
        assert!(
            parse_hook_state("[hooks.state.'unterminated]\ntrusted_hash = \"sha256:abc\"\n")
                .is_empty()
        );
        // Empty literal key is valid TOML.
        assert_eq!(
            parse_hook_state("[hooks.state.'']\ntrusted_hash = \"sha256:empty\"\n")
                .get("")
                .map(String::as_str),
            Some("sha256:empty")
        );
    }

    #[test]
    fn trust_matches_codex_identity_with_matcher_async_and_clamped_timeouts() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "agent-cat-trust-identity-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let hooks_path = dir.join("hooks.json");

        // Codex hashes the normalized identity: `Stop` drops its matcher,
        // `PreToolUse` keeps `matcher: "Bash"` and the declared `async: true`,
        // and `SessionEnd` without a timeout normalizes to 1 second.
        let pre_tool_hash =
            declaration_hash("PreToolUse", SAMPLE_COMMAND, Some(2), Some("Bash"), true);
        let stop_hash = declaration_hash("Stop", SAMPLE_COMMAND, Some(2), None, false);
        let session_end_hash = declaration_hash("SessionEnd", SAMPLE_COMMAND, None, None, false);
        assert_ne!(
            stop_hash,
            declaration_hash("Stop", SAMPLE_COMMAND, Some(2), Some("*"), false)
        );
        // Literal (single-quoted) entries are what toml_edit writes for keys
        // containing backslashes, as on Windows.
        let config = format!(
            "[hooks.state.'{}:pre_tool_use:0:0']\ntrusted_hash = \"{pre_tool_hash}\"\n\n[hooks.state.'{}:stop:0:0']\ntrusted_hash = \"{stop_hash}\"\n\n[hooks.state.'{}:session_end:0:0']\ntrusted_hash = \"{session_end_hash}\"\n",
            hooks_path.display(),
            hooks_path.display(),
            hooks_path.display()
        );
        fs::write(dir.join("config.toml"), config).unwrap();

        let hooks = json!({
            "hooks": {
                "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": SAMPLE_COMMAND, "timeout": 2, "async": true }] }],
                "Stop": [{ "matcher": "*", "hooks": [{ "type": "command", "command": SAMPLE_COMMAND, "timeout": 2 }] }],
                "SessionEnd": [{ "hooks": [{ "type": "command", "command": SAMPLE_COMMAND }] }],
                "Interrupt": [{ "hooks": [{ "type": "command", "command": SAMPLE_COMMAND, "timeout": 2 }] }]
            }
        });
        let events = ["PreToolUse", "Stop", "SessionEnd", "Interrupt"];
        let summary = codex_trust(&hooks_path, &hooks, SAMPLE_COMMAND, &events);
        assert_eq!(summary.installed, 4);
        // Interrupt has no trust record in this fixture, so it stays untrusted.
        assert_eq!(summary.trusted, 3);
        assert_eq!(summary.untrusted_events, vec!["Interrupt".to_string()]);

        fs::remove_dir_all(&dir).unwrap();
    }
}
