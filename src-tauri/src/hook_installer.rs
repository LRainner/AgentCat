use crate::{config, tr};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

// Codex CLI and the Codex runtime bundled in the ChatGPT desktop app share
// the same hook file and the same event list (`Interrupt` included).
const CODEX_EVENTS: [&str; 12] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "PermissionRequest",
    "Stop",
    "Interrupt",
    "SessionEnd",
];

// Claude Code added the `Interrupt` hook event in 2.1.335. Agent Cat installs it
// for the current Claude Code releases; older CLIs (e.g. 2.1.265) simply ignore
// the unknown hook entry with an "Unknown hook event ... was ignored" warning.
const CLAUDE_CODE_EVENTS: [&str; 15] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "PermissionRequest",
    "Notification",
    "Stop",
    "StopFailure",
    "Interrupt",
    "SessionEnd",
];

// DeepSeek Harness 由独立插件（dsh-session-agent-cat）在进程内直接向本地
// socket 发送已映射的 AgentEvent。这里的白名单必须与插件实际产出的事件
// 精确一致：
//   turn/start         → SessionStart
//   user/message       → UserPromptSubmit
//   tool/call          → PreToolUse
//   tool/result        → PostToolUse / PostToolUseFailure
//   approval/asked     → PermissionRequest
//   approval/decided   → PostToolUse
//   compaction/start   → PreCompact
//   compaction/end     → PostCompact
//   turn/end           → Stop / StopFailure / TurnInterrupted
//   session/disposed   → SessionEnd
const DSH_EVENTS: [&str; 12] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "PreCompact",
    "PostCompact",
    "Stop",
    "StopFailure",
    "TurnInterrupted",
    "SessionEnd",
];

pub const CODEX: &str = "codex";
pub const CLAUDE_CODE: &str = "claude-code";
pub const DSH: &str = "dsh";

mod claude_code;
mod codex;

struct HookSpec {
    agent: &'static str,
    display_name: &'static str,
    path: PathBuf,
    events: &'static [&'static str],
}

#[cfg(not(windows))]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
use unix as platform;
#[cfg(windows)]
use windows as platform;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookStatus {
    pub path: String,
    pub exists: bool,
    pub valid: bool,
    pub globally_disabled: bool,
    pub installed_events: usize,
    pub expected_events: usize,
    /// Codex only: installed Agent Cat handlers whose declaration hash matches
    /// Codex's persisted `trusted_hash`. `None` for agents without a hook
    /// trust model.
    pub trusted_events: Option<usize>,
    pub message: String,
}

fn spec(agent: &str) -> Result<HookSpec, String> {
    match agent {
        CODEX => codex::spec(),
        CLAUDE_CODE => claude_code::spec(),
        _ => Err(tr!("Unsupported agent: {agent}", agent = agent)),
    }
}

/// Hook event names an agent accepts in its configuration file.
///
/// Some agents call the interrupt event `Interrupt` while Agent Cat's
/// canonical event vocabulary calls the same thing `TurnInterrupted` (DSH's
/// plugin emits that name directly). `supports_hook_event` validates the raw
/// name from a hook payload against the agent's installed event list,
/// `canonical_event` maps raw or canonical spellings of installed events onto
/// the canonical vocabulary, and `supports_event` answers for that vocabulary
/// (including test events sent from the settings window).
pub fn supports_hook_event(agent: &str, event: &str) -> bool {
    match agent {
        CODEX => CODEX_EVENTS.contains(&event),
        CLAUDE_CODE => CLAUDE_CODE_EVENTS.contains(&event),
        DSH => DSH_EVENTS.contains(&event),
        _ => false,
    }
}

/// Map a hook event name (or an already canonical event name) onto Agent Cat's
/// canonical event vocabulary. Codex and Claude Code name the interrupted-turn
/// hook `Interrupt`; it is reported as `TurnInterrupted`, which is what the
/// status bubble, ledger and animation layers already understand.
pub fn canonical_event(agent: &str, event: &str) -> Option<String> {
    match agent {
        CODEX => match event {
            "Interrupt" | "TurnInterrupted" => Some("TurnInterrupted".to_string()),
            other => CODEX_EVENTS.contains(&other).then(|| other.to_string()),
        },
        CLAUDE_CODE => match event {
            "Interrupt" | "TurnInterrupted" => Some("TurnInterrupted".to_string()),
            other => CLAUDE_CODE_EVENTS
                .contains(&other)
                .then(|| other.to_string()),
        },
        DSH => DSH_EVENTS.contains(&event).then(|| event.to_string()),
        _ => None,
    }
}

pub fn supports_event(agent: &str, event: &str) -> bool {
    canonical_event(agent, event).is_some()
}

pub(crate) fn transcript_root(agent: &str) -> Result<Option<PathBuf>, String> {
    match agent {
        CODEX => Ok(None),
        DSH => Ok(None),
        CLAUDE_CODE => claude_code::resolved_config_root().map(Some),
        _ => Err(tr!("Unsupported agent: {agent}", agent = agent)),
    }
}

pub fn status(agent: &str) -> Result<HookStatus, String> {
    let spec = spec(agent)?;
    let path = &spec.path;
    if !path.exists() {
        return Ok(HookStatus {
            path: path.to_string_lossy().to_string(),
            exists: false,
            valid: true,
            globally_disabled: false,
            installed_events: 0,
            expected_events: spec.events.len(),
            trusted_events: (spec.agent == CODEX).then_some(0),
            message: tr!(
                "Agent Cat hooks for {agent} are not installed yet",
                agent = spec.display_name
            ),
        });
    }
    let value = parse_existing(path)?;
    let command = expected_command(spec.agent)?;
    let globally_disabled = hooks_globally_disabled(spec.agent, &value);
    let installed_events = spec
        .events
        .iter()
        .filter(|event| event_contains_command(&value, event, &command))
        .count();
    // Codex does not run a handler until the user trusts it; surface how many
    // of the installed handlers match Codex's persisted trust hashes.
    let trusted_events = (spec.agent == CODEX)
        .then(|| crate::hook_trust::codex_trust(path, &value, &command, spec.events).trusted);
    Ok(HookStatus {
        path: path.to_string_lossy().to_string(),
        exists: true,
        valid: true,
        globally_disabled,
        installed_events,
        expected_events: spec.events.len(),
        trusted_events,
        message: if globally_disabled {
            tr!("Claude Code has disabled all hooks globally")
        } else if installed_events == spec.events.len() {
            tr!(
                "Agent Cat hooks for {agent} are installed",
                agent = spec.display_name
            )
        } else {
            tr!(
                "{installed}/{expected} events installed, repair required",
                installed = installed_events,
                expected = spec.events.len()
            )
        },
    })
}

pub(crate) fn verification_fingerprint(agent: &str) -> Result<Option<String>, String> {
    // DeepSeek Harness has no hooks/settings file to fingerprint. Its plugin is
    // "installed" when our insert entry is present in the user patch layer, so
    // a fingerprint records that fact plus the identity of the embedded plugin
    // source. Basing it on the shipped source means an Agent Cat update that
    // changes the plugin invalidates stale persisted verification.
    if agent == DSH {
        return Ok(if crate::dsh_profile::status()?.installed {
            Some(crate::dsh_profile::source_fingerprint())
        } else {
            None
        });
    }
    let spec = spec(agent)?;
    let path = &spec.path;
    if !path.exists() {
        return Ok(None);
    }
    let value = parse_existing(path)?;
    let command = expected_command(spec.agent)?;
    Ok(fingerprint_for_agent(
        spec.agent,
        &value,
        &command,
        spec.events,
    ))
}

fn hooks_globally_disabled(agent: &str, root: &Value) -> bool {
    agent == CLAUDE_CODE && root.get("disableAllHooks").and_then(Value::as_bool) == Some(true)
}

fn fingerprint_for_agent(
    agent: &str,
    root: &Value,
    expected_command: &str,
    events: &[&str],
) -> Option<String> {
    let hook_fingerprint = fingerprint_for(root, expected_command, events)?;
    if agent != CLAUDE_CODE {
        return Some(hook_fingerprint);
    }
    fingerprint_value(&json!({
        "hookFingerprint": hook_fingerprint,
        "disableAllHooks": hooks_globally_disabled(agent, root),
    }))
}

fn fingerprint_for(root: &Value, expected_command: &str, events: &[&str]) -> Option<String> {
    let mut definitions = Vec::with_capacity(events.len());
    for event in events {
        let groups = root
            .get("hooks")?
            .get(event)?
            .as_array()?
            .iter()
            .filter_map(|group| {
                let handlers = group
                    .get("hooks")?
                    .as_array()?
                    .iter()
                    .filter(|handler| {
                        handler.get("command").and_then(Value::as_str) == Some(expected_command)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                if handlers.is_empty() {
                    return None;
                }
                let mut definition = group.clone();
                definition
                    .as_object_mut()?
                    .insert("hooks".into(), Value::Array(handlers));
                Some(definition)
            })
            .collect::<Vec<_>>();
        if groups.is_empty() {
            return None;
        }
        definitions.push(json!({ "event": event, "groups": groups }));
    }

    fingerprint_value(&definitions)
}

fn fingerprint_value(value: &impl Serialize) -> Option<String> {
    let bytes = serde_json::to_vec(value).ok()?;
    let hash = bytes.iter().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    });
    Some(format!("v1-{hash:016x}"))
}

pub fn install(agent: &str) -> Result<HookStatus, String> {
    let spec = spec(agent)?;
    let path = &spec.path;
    let mut root = if path.exists() {
        parse_existing(path)?
    } else {
        json!({})
    };
    if !root.is_object() {
        return Err(tr!(
            "{path} must be a JSON object at the top level; the original file was left untouched",
            path = path.display()
        ));
    }
    let command = expected_command(spec.agent)?;
    remove_agent_cat_entries(&mut root, &spec);
    add_agent_cat_entries(&mut root, &spec, &command)?;
    let bytes = serde_json::to_vec_pretty(&root).map_err(|error| error.to_string())?;
    config::atomic_write(path, &bytes)?;
    status(agent)
}

fn expected_command(agent: &str) -> Result<String, String> {
    let executable = std::env::current_exe().map_err(|error| {
        tr!(
            "Unable to determine the Agent Cat executable: {error}",
            error = error
        )
    })?;
    Ok(build_hook_command(&executable, agent))
}

fn build_hook_command(executable: &Path, agent: &str) -> String {
    platform::build_hook_command(executable, agent)
}

fn command_handler(command: &str, agent: &str) -> Value {
    let mut handler = json!({
        "type": "command",
        "command": command,
        "timeout": 2
    });
    if agent == CODEX {
        platform::add_platform_fields(handler.as_object_mut().unwrap(), command);
    }
    handler
}

fn add_agent_cat_entries(root: &mut Value, spec: &HookSpec, command: &str) -> Result<(), String> {
    let missing: Vec<&str> = spec
        .events
        .iter()
        .copied()
        .filter(|event| !event_contains_agent_cat(root, event, spec.agent))
        .collect();
    let root_object = root.as_object_mut().unwrap();
    let hooks = root_object.entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        return Err(tr!(
            "The hooks field in {path} must be an object; the original file was left untouched",
            path = spec.path.display()
        ));
    }
    for event in missing {
        let event_groups = hooks
            .as_object_mut()
            .unwrap()
            .entry(event)
            .or_insert_with(|| json!([]));
        let groups = event_groups.as_array_mut().ok_or_else(|| {
            tr!(
                "hooks.{event} must be an array; the original file was left untouched",
                event = event
            )
        })?;
        groups.push(json!({ "hooks": [command_handler(command, spec.agent)] }));
    }
    Ok(())
}

pub fn uninstall(agent: &str) -> Result<HookStatus, String> {
    let spec = spec(agent)?;
    let path = &spec.path;
    if !path.exists() {
        return status(agent);
    }
    let mut root = parse_existing(path)?;
    remove_agent_cat_entries(&mut root, &spec);
    let bytes = serde_json::to_vec_pretty(&root).map_err(|error| error.to_string())?;
    config::atomic_write(path, &bytes)?;
    status(agent)
}

fn remove_agent_cat_entries(root: &mut Value, spec: &HookSpec) {
    if let Some(events) = root.get_mut("hooks").and_then(Value::as_object_mut) {
        for event in spec.events {
            let Some(groups) = events.get_mut(*event).and_then(Value::as_array_mut) else {
                continue;
            };
            for group in groups.iter_mut() {
                if let Some(commands) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                    commands.retain(|command| !is_agent_cat_command(command, spec.agent));
                }
            }
            groups.retain(|group| {
                group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .map(|items| !items.is_empty())
                    .unwrap_or(true)
            });
        }
        events.retain(|_, groups| {
            groups
                .as_array()
                .map(|items| !items.is_empty())
                .unwrap_or(true)
        });
    }
}

fn parse_existing(path: &std::path::Path) -> Result<Value, String> {
    let bytes = fs::read(path).map_err(|error| {
        tr!(
            "Failed to read {path}: {error}",
            path = path.display(),
            error = error
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        tr!(
            "{path} could not be parsed: {error}. Agent Cat will not overwrite it, to protect existing hooks.",
            path = path.display(),
            error = error
        )
    })
}

fn event_contains_agent_cat(root: &Value, event: &str, agent: &str) -> bool {
    root.get("hooks")
        .and_then(|value| value.get(event))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|group| {
            group
                .get("hooks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|handler| is_agent_cat_command(handler, agent))
        })
}

fn event_contains_command(root: &Value, event: &str, expected: &str) -> bool {
    root.get("hooks")
        .and_then(|value| value.get(event))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|group| {
            group
                .get("hooks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|command| command.get("command").and_then(Value::as_str) == Some(expected))
        })
}

fn is_agent_cat_command(value: &Value, agent: &str) -> bool {
    ["command", "commandWindows"].into_iter().any(|field| {
        value
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|command| is_agent_cat_command_text(command, agent))
    })
}

fn is_agent_cat_command_text(command: &str, agent: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    if lower.contains("agent-cat")
        && (lower.contains(&format!("hook --agent {agent}"))
            || lower.contains(&format!("hook --agent '{agent}'")))
    {
        return true;
    }
    platform::is_encoded_agent_cat_command(command, agent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codex_spec() -> HookSpec {
        HookSpec {
            agent: CODEX,
            display_name: "Codex",
            path: PathBuf::from("hooks.json"),
            events: &CODEX_EVENTS,
        }
    }

    #[test]
    fn marker_detection_is_narrow() {
        assert!(is_agent_cat_command(
            &json!({"command": "'/Applications/Agent Cat.app/Contents/MacOS/agent-cat' hook --agent codex"}),
            CODEX
        ));
        assert!(!is_agent_cat_command(
            &json!({"command": "other-tool hook --agent codex"}),
            CODEX
        ));
    }

    #[test]
    fn install_is_idempotent_and_uninstall_preserves_other_hooks() {
        let mut root = json!({
            "futureTopLevel": true,
            "hooks": { "SessionStart": [{ "matcher": "startup", "hooks": [{ "type": "command", "command": "other-tool notify" }] }] }
        });
        let spec = codex_spec();
        add_agent_cat_entries(
            &mut root,
            &spec,
            "'/Applications/Agent Cat.app/Contents/MacOS/agent-cat' hook --agent codex",
        )
        .unwrap();
        add_agent_cat_entries(
            &mut root,
            &spec,
            "'/Applications/Agent Cat.app/Contents/MacOS/agent-cat' hook --agent codex",
        )
        .unwrap();
        assert_eq!(
            CODEX_EVENTS
                .iter()
                .filter(|event| event_contains_agent_cat(&root, event, CODEX))
                .count(),
            CODEX_EVENTS.len()
        );
        for event in CODEX_EVENTS {
            let agent_cat_handler = root["hooks"][event]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|group| group["hooks"].as_array().into_iter().flatten())
                .find(|handler| is_agent_cat_command(handler, CODEX))
                .unwrap();
            assert!(agent_cat_handler.get("async").is_none());
            assert_eq!(agent_cat_handler["timeout"], 2);
        }
        let session_groups = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(session_groups.len(), 2);
        remove_agent_cat_entries(&mut root, &spec);
        assert_eq!(root["futureTopLevel"], true);
        assert_eq!(
            root["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            "other-tool notify"
        );
        assert!(CODEX_EVENTS
            .iter()
            .all(|event| !event_contains_agent_cat(&root, event, CODEX)));
    }

    #[test]
    fn exact_command_detection_marks_moved_apps_for_repair() {
        let root = json!({
            "hooks": {
                "SessionStart": [{
                    "hooks": [{
                        "type": "command",
                        "command": "'/Applications/Old Agent Cat.app/Contents/MacOS/agent-cat' hook --agent codex"
                    }]
                }]
            }
        });
        assert!(event_contains_agent_cat(&root, "SessionStart", CODEX));
        assert!(!event_contains_command(
            &root,
            "SessionStart",
            "'/Applications/Agent Cat.app/Contents/MacOS/agent-cat' hook --agent codex"
        ));
    }

    #[test]
    fn verification_fingerprint_tracks_agent_cat_hook_definitions() {
        let command = "'/Applications/Agent Cat.app/Contents/MacOS/agent-cat' hook --agent codex";
        let mut root = json!({});
        let spec = codex_spec();
        add_agent_cat_entries(&mut root, &spec, command).unwrap();
        let original = fingerprint_for(&root, command, &CODEX_EVENTS).unwrap();

        root["unrelated"] = json!(true);
        assert_eq!(
            fingerprint_for(&root, command, &CODEX_EVENTS).as_deref(),
            Some(original.as_str())
        );

        root["hooks"]["Stop"][0]["hooks"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "type": "command",
                "command": "other-tool notify",
                "timeout": 30
            }));
        assert_eq!(
            fingerprint_for(&root, command, &CODEX_EVENTS).as_deref(),
            Some(original.as_str())
        );

        root["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(3);
        assert_ne!(
            fingerprint_for(&root, command, &CODEX_EVENTS).as_deref(),
            Some(original.as_str())
        );
    }

    #[test]
    fn claude_verification_fingerprint_tracks_global_hook_disable_without_changing_codex() {
        let command = "agent-cat hook --agent claude-code";
        let mut root = json!({});
        let spec = HookSpec {
            agent: CLAUDE_CODE,
            display_name: "Claude Code",
            path: PathBuf::from("settings.json"),
            events: &CLAUDE_CODE_EVENTS,
        };
        add_agent_cat_entries(&mut root, &spec, command).unwrap();

        let codex_before = fingerprint_for_agent(CODEX, &root, command, &CLAUDE_CODE_EVENTS);
        let claude_before = fingerprint_for_agent(CLAUDE_CODE, &root, command, &CLAUDE_CODE_EVENTS);
        root["disableAllHooks"] = json!(true);

        assert_eq!(
            fingerprint_for_agent(CODEX, &root, command, &CLAUDE_CODE_EVENTS),
            codex_before
        );
        assert_ne!(
            fingerprint_for_agent(CLAUDE_CODE, &root, command, &CLAUDE_CODE_EVENTS),
            claude_before
        );
        assert!(hooks_globally_disabled(CLAUDE_CODE, &root));
        assert!(!hooks_globally_disabled(CODEX, &root));
    }

    #[test]
    fn codex_event_list_includes_interrupt_and_canonicalizes_only_it() {
        assert_eq!(CODEX_EVENTS.len(), 12);
        assert!(CODEX_EVENTS.contains(&"Interrupt"));
        assert!(!CODEX_EVENTS.contains(&"TurnInterrupted"));
        assert_eq!(
            canonical_event(CODEX, "Interrupt").as_deref(),
            Some("TurnInterrupted")
        );
        assert_eq!(
            canonical_event(CODEX, "TurnInterrupted").as_deref(),
            Some("TurnInterrupted")
        );
        assert_eq!(
            canonical_event(CODEX, "PreToolUse").as_deref(),
            Some("PreToolUse")
        );
        assert_eq!(canonical_event(CODEX, "Notification"), None);
        // DSH's plugin already emits the canonical vocabulary.
        assert_eq!(
            canonical_event(DSH, "TurnInterrupted").as_deref(),
            Some("TurnInterrupted")
        );
        assert!(!DSH_EVENTS.contains(&"Interrupt"));
    }

    #[test]
    fn claude_event_list_includes_notification_and_interrupt() {
        assert_eq!(CLAUDE_CODE_EVENTS.len(), 15);
        assert!(CLAUDE_CODE_EVENTS.contains(&"Notification"));
        assert!(CLAUDE_CODE_EVENTS.contains(&"Interrupt"));
        assert!(!CLAUDE_CODE_EVENTS.contains(&"TurnInterrupted"));
        assert!(supports_hook_event(CLAUDE_CODE, "Notification"));
        assert!(supports_hook_event(CLAUDE_CODE, "Interrupt"));
        assert_eq!(
            canonical_event(CLAUDE_CODE, "Interrupt").as_deref(),
            Some("TurnInterrupted")
        );
        assert_eq!(
            canonical_event(CLAUDE_CODE, "TurnInterrupted").as_deref(),
            Some("TurnInterrupted")
        );
        assert_eq!(
            canonical_event(CLAUDE_CODE, "PreToolUse").as_deref(),
            Some("PreToolUse")
        );
        assert!(supports_event(CLAUDE_CODE, "Notification"));
        assert!(!supports_event(CODEX, "Notification"));
        assert!(supports_event(CLAUDE_CODE, "TurnInterrupted"));
        // Codex and DSH keep their own vocabularies.
        assert_eq!(
            canonical_event(DSH, "TurnInterrupted").as_deref(),
            Some("TurnInterrupted")
        );
        assert_eq!(
            canonical_event(CODEX, "Interrupt").as_deref(),
            Some("TurnInterrupted")
        );
        assert_eq!(canonical_event(CODEX, "Notification"), None);
    }

    #[test]
    fn claude_settings_keep_existing_preferences_and_include_failure_events() {
        let spec = HookSpec {
            agent: CLAUDE_CODE,
            display_name: "Claude Code",
            path: PathBuf::from("settings.json"),
            events: &CLAUDE_CODE_EVENTS,
        };
        let command = "agent-cat hook --agent claude-code";
        let mut root = json!({
            "model": "claude-opus-4-1",
            "permissions": { "allow": ["Bash(git status)"] },
            "hooks": { "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "other-tool" }] }] }
        });
        add_agent_cat_entries(&mut root, &spec, command).unwrap();
        assert_eq!(root["model"], "claude-opus-4-1");
        assert_eq!(root["permissions"]["allow"][0], "Bash(git status)");
        assert!(event_contains_agent_cat(
            &root,
            "PostToolUseFailure",
            CLAUDE_CODE
        ));
        assert!(event_contains_agent_cat(&root, "StopFailure", CLAUDE_CODE));
        let handler = root["hooks"]["StopFailure"][0]["hooks"][0]
            .as_object()
            .unwrap();
        assert!(handler.get("commandWindows").is_none());
        remove_agent_cat_entries(&mut root, &spec);
        assert_eq!(
            root["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "other-tool"
        );
    }
}
