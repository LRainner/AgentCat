pub use crate::agent_events::AgentEvent;
use crate::{agent_events, config, hook_installer, tr};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::AppHandle;

mod transcript_observer;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as transport;
#[cfg(windows)]
use windows as transport;

const DISPLAY_EVENTS: [&str; 15] = [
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
    "Stop",
    "StopFailure",
    "SessionEnd",
    "TurnInterrupted",
    "HookParseError",
];

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookWirePayload {
    wire_version: u8,
    event: AgentEvent,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcript_path: Option<String>,
}

#[derive(Debug)]
struct DecodedHookPayload {
    event: AgentEvent,
    transcript_path: Option<PathBuf>,
}

static LATEST_REAL_EVENTS: OnceLock<Mutex<std::collections::HashMap<String, AgentEvent>>> =
    OnceLock::new();
static RECEIVER_RUNNING: AtomicBool = AtomicBool::new(false);
static OWNS_SOCKET: AtomicBool = AtomicBool::new(false);
const HEALTH_CHECK_PAYLOAD: &[u8] = b"agent-cat-hook-health-v1";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookRuntimeStatus {
    pub receiver_running: bool,
    pub socket_path: String,
    pub verified_at: Option<u64>,
    pub last_real_event_at: Option<u64>,
    pub last_real_event: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HookInput {
    session_id: Option<String>,
    hook_event_name: Option<String>,
    turn_id: Option<String>,
    agent_id: Option<String>,
    #[serde(default)]
    background_tasks: Vec<serde::de::IgnoredAny>,
    transcript_path: Option<PathBuf>,
    display_title: Option<String>,
    source: Option<String>,
    trigger: Option<String>,
    prompt: Option<String>,
    tool_name: Option<String>,
    /// Claude Code `Notification` hooks carry a short `message` (and optional
    /// `title`, which is not forwarded: the session title stays the task title).
    message: Option<String>,
}

pub fn socket_path() -> Result<PathBuf, String> {
    Ok(config::config_dir()?.join(transport::ENDPOINT_NAME))
}

pub fn run_cli_hook(agent: &str) {
    let agent = agent.to_string();
    let result = (|| -> Result<(), String> {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(1024 * 1024)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        let input: HookInput = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        let app_config = config::load().ok();
        let show_task_summary = app_config
            .as_ref()
            .is_some_and(|value| match agent.as_str() {
                hook_installer::CODEX => value.codex.show_task_summary,
                hook_installer::CLAUDE_CODE => value.claude_code.show_task_summary,
                _ => false,
            });
        let transcript_path = app_config
            .as_ref()
            .is_some_and(|value| match agent.as_str() {
                hook_installer::CODEX => value.codex.hooks_enabled,
                hook_installer::CLAUDE_CODE => value.claude_code.hooks_enabled,
                _ => false,
            })
            .then(|| input.transcript_path.clone())
            .flatten();
        let event = build_event(&agent, input, show_task_summary, now_ms())?;
        let mut stream = transport::connect(&socket_path()?)?;
        stream
            .set_write_timeout(Some(Duration::from_millis(150)))
            .map_err(|error| error.to_string())?;
        let payload = serde_json::to_vec(&HookWirePayload {
            wire_version: 2,
            event,
            transcript_path: transcript_path.map(|path| path.to_string_lossy().to_string()),
        })
        .map_err(|error| error.to_string())?;
        stream
            .write_all(&payload)
            .map_err(|error| error.to_string())?;
        let _ = stream.shutdown(std::net::Shutdown::Write);
        Ok(())
    })();
    // Hooks are real-time hints only. Never write to stdout/stderr and never block Codex.
    let _ = result;
}

pub fn start(app: AppHandle) -> Result<bool, String> {
    let socket = socket_path()?;
    if let Some(parent) = socket.parent() {
        config::ensure_private_dir(parent)?;
    }
    if socket.exists() && notify_existing_receiver(&socket) {
        return Ok(false);
    }
    let listener = transport::bind(&socket)?;
    transcript_observer::start(app.clone())?;
    OWNS_SOCKET.store(true, Ordering::Release);
    RECEIVER_RUNNING.store(true, Ordering::Release);
    let spawn_result = std::thread::Builder::new()
        .name("agent-cat-hook".into())
        .spawn(move || {
            for connection in listener.incoming() {
                let Ok(stream) = connection else { continue };
                let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                let mut bytes = Vec::new();
                match stream
                    .take(1024 * 1024)
                    .read_to_end(&mut bytes)
                    .map(|_| decode_wire_payload(&bytes))
                {
                    Ok(Ok(Some(payload))) => {
                        transcript_observer::handle_hook_event(
                            &payload.event,
                            payload.transcript_path.as_deref(),
                        );
                        emit_event(&app, payload.event);
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(_)) | Err(_) => {
                        let agent = incoming_agent_hint(&bytes)
                            .unwrap_or_else(|| hook_installer::CODEX.to_string());
                        emit_parse_error(&app, &agent);
                    }
                }
            }
            RECEIVER_RUNNING.store(false, Ordering::Release);
        })
        .map_err(|error| tr!("Failed to start the hook service: {error}", error = error));
    if spawn_result.is_err() {
        RECEIVER_RUNNING.store(false, Ordering::Release);
        transcript_observer::cleanup();
        cleanup_owned_socket();
    }
    spawn_result.map(|_| true)
}

pub fn cleanup() {
    RECEIVER_RUNNING.store(false, Ordering::Release);
    transcript_observer::cleanup();
    cleanup_owned_socket();
}

pub fn sync_transcript_observers(codex_enabled: bool, claude_code_enabled: bool) {
    transcript_observer::sync_enabled_agents(codex_enabled, claude_code_enabled);
}

fn cleanup_owned_socket() {
    if !OWNS_SOCKET.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Ok(socket) = socket_path() {
        transport::remove_owned_endpoint(&socket);
    }
}

fn notify_existing_receiver(socket: &std::path::Path) -> bool {
    let Ok(mut stream) = transport::connect(socket) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(150)));
    let _ = stream.write_all(HEALTH_CHECK_PAYLOAD);
    let _ = stream.shutdown(std::net::Shutdown::Write);
    true
}

fn decode_wire_payload(bytes: &[u8]) -> Result<Option<DecodedHookPayload>, String> {
    if bytes == HEALTH_CHECK_PAYLOAD {
        return Ok(None);
    }
    if let Ok(payload) = serde_json::from_slice::<HookWirePayload>(bytes) {
        if payload.wire_version != 2 {
            return Err("unsupported hook wire version".into());
        }
        let event = validate_incoming_event(payload.event)?;
        return Ok(Some(DecodedHookPayload {
            event,
            transcript_path: payload.transcript_path.map(PathBuf::from),
        }));
    }
    let event = serde_json::from_slice::<AgentEvent>(bytes).map_err(|error| error.to_string())?;
    Ok(Some(DecodedHookPayload {
        event: validate_incoming_event(event)?,
        transcript_path: None,
    }))
}

fn incoming_agent_hint(bytes: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    value
        .get("event")
        .filter(|event| event.is_object())
        .unwrap_or(&value)
        .get("agent")?
        .as_str()
        .filter(|agent| {
            matches!(
                *agent,
                hook_installer::CODEX | hook_installer::CLAUDE_CODE | hook_installer::DSH
            )
        })
        .map(str::to_string)
}

pub fn test_event(app: &AppHandle, agent: &str, event: &str) -> Result<(), String> {
    if !DISPLAY_EVENTS.contains(&event) || !hook_installer::supports_event(agent, event) {
        return Err(tr!("Unsupported test event"));
    }
    emit_event(
        app,
        AgentEvent {
            version: 1,
            agent: agent.into(),
            session_id: "agent-cat-test".into(),
            event: event.into(),
            timestamp: now_ms(),
            title: (event == "UserPromptSubmit").then(|| tr!("Agent Cat live status test")),
            tool_name: matches!(event, "PreToolUse" | "PostToolUse" | "PostToolUseFailure")
                .then(|| "Bash".into()),
            message: None,
            turn_id: None,
            session_source: None,
            compact_trigger: None,
            is_subagent: None,
            has_active_background_tasks: None,
        },
    );
    Ok(())
}

pub fn runtime_status(agent: &str) -> HookRuntimeStatus {
    let verified_at = crate::hook_verification::verified_at(agent);
    let latest_real = verified_at.and_then(|_| latest_real_event(agent));
    HookRuntimeStatus {
        receiver_running: RECEIVER_RUNNING.load(Ordering::Acquire),
        socket_path: socket_path()
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_default(),
        verified_at,
        last_real_event_at: latest_real.as_ref().map(|event| event.timestamp),
        last_real_event: latest_real.as_ref().map(|event| event.event.clone()),
    }
}

pub fn probe_hook(agent: &str) -> Result<HookRuntimeStatus, String> {
    if !matches!(
        agent,
        hook_installer::CODEX | hook_installer::CLAUDE_CODE | hook_installer::DSH
    ) {
        return Err(tr!("Unsupported agent: {agent}", agent = agent));
    }
    if !RECEIVER_RUNNING.load(Ordering::Acquire) {
        return Err(tr!(
            "The hook status receiver is not running; restart Agent Cat"
        ));
    }
    let timestamp = now_ms();
    let session_id = format!("agent-cat-probe-{timestamp}");
    let turn_id = format!("probe-turn-{timestamp}");
    relay_probe_event(
        agent,
        serde_json::json!({
            "session_id": &session_id,
            "hook_event_name": "Stop",
            "turn_id": &turn_id,
            "display_title": tr!("Agent Cat connection test")
        }),
    )?;
    if !wait_for_probe_event(agent, &session_id, "Stop") {
        return Err(tr!(
            "The hook test completion event never reached Agent Cat; try restarting the app"
        ));
    }
    Ok(runtime_status(agent))
}

fn relay_probe_event(agent: &str, payload: serde_json::Value) -> Result<(), String> {
    let payload = serde_json::to_vec(&payload).map_err(|error| error.to_string())?;
    let executable = std::env::current_exe().map_err(|error| {
        tr!(
            "Unable to determine the Agent Cat executable: {error}",
            error = error
        )
    })?;
    let mut child = Command::new(executable)
        .args(["hook", "--agent", agent])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| tr!("Unable to start the hook test: {error}", error = error))?;
    child
        .stdin
        .take()
        .ok_or_else(|| tr!("Unable to write the hook test input"))?
        .write_all(&payload)
        .map_err(|error| tr!("Failed to write the hook test: {error}", error = error))?;
    let result = child.wait().map_err(|error| {
        tr!(
            "Failed while waiting for the hook test: {error}",
            error = error
        )
    })?;
    if !result.success() {
        return Err(tr!("The hook test process exited abnormally"));
    }
    Ok(())
}

fn wait_for_probe_event(agent: &str, session_id: &str, event: &str) -> bool {
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if latest_event()
            .as_ref()
            .map(|value| {
                value.agent == agent && value.session_id == session_id && value.event == event
            })
            .unwrap_or(false)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn emit_parse_error(app: &AppHandle, agent: &str) {
    emit_event(
        app,
        AgentEvent {
            version: 1,
            agent: agent.into(),
            session_id: "unknown".into(),
            event: "HookParseError".into(),
            timestamp: now_ms(),
            title: None,
            tool_name: None,
            message: None,
            turn_id: None,
            session_source: None,
            compact_trigger: None,
            is_subagent: None,
            has_active_background_tasks: None,
        },
    );
}

fn emit_event(app: &AppHandle, event: AgentEvent) {
    if is_real_agent_event(&event) {
        if let Ok(mut latest) = LATEST_REAL_EVENTS
            .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
            .lock()
        {
            latest.insert(event.agent.clone(), event.clone());
        }
        let _ = crate::hook_verification::record(&event.agent, event.timestamp);
    }
    agent_events::publish(app, event);
}

pub fn latest_event() -> Option<AgentEvent> {
    agent_events::latest()
}

fn latest_real_event(agent: &str) -> Option<AgentEvent> {
    LATEST_REAL_EVENTS
        .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
        .lock()
        .ok()
        .and_then(|events| events.get(agent).cloned())
}

fn is_real_agent_event(event: &AgentEvent) -> bool {
    event.event != "HookParseError"
        && !event.session_id.starts_with("agent-cat-test")
        && !event.session_id.starts_with("agent-cat-probe")
}

fn build_event(
    agent: &str,
    input: HookInput,
    show_task_summary: bool,
    timestamp: u64,
) -> Result<AgentEvent, String> {
    let raw_event = input
        .hook_event_name
        .ok_or_else(|| "hook_event_name missing".to_string())?;
    if !hook_installer::supports_hook_event(agent, &raw_event) {
        return Err("unsupported hook event".into());
    }
    // Codex (CLI and the desktop app's bundled runtime) and Claude Code name
    // the interrupt hook `Interrupt`; downstream logic handles the canonical
    // `TurnInterrupted`, so normalize at ingestion.
    let event = hook_installer::canonical_event(agent, &raw_event)
        .ok_or_else(|| "unsupported hook event".to_string())?;
    let title = input
        .display_title
        .as_deref()
        .and_then(sanitize_display_text)
        .or_else(|| {
            if show_task_summary && event == "UserPromptSubmit" {
                input.prompt.as_deref().and_then(summarize_prompt)
            } else {
                None
            }
        });
    let is_subagent = (agent == hook_installer::CLAUDE_CODE
        && input
            .agent_id
            .as_deref()
            .and_then(sanitize_identifier)
            .is_some())
    .then_some(true);
    let has_active_background_tasks = (!input.background_tasks.is_empty()).then_some(true);
    Ok(AgentEvent {
        version: 1,
        agent: agent.into(),
        session_id: input.session_id.unwrap_or_else(|| "unknown".into()),
        event,
        timestamp,
        title,
        tool_name: input.tool_name.as_deref().and_then(sanitize_tool_name),
        message: input.message.as_deref().and_then(sanitize_display_text),
        turn_id: input.turn_id.as_deref().and_then(sanitize_identifier),
        session_source: input.source.as_deref().and_then(sanitize_hook_token),
        compact_trigger: input.trigger.as_deref().and_then(sanitize_hook_token),
        is_subagent,
        has_active_background_tasks,
    })
}

fn validate_incoming_event(mut event: AgentEvent) -> Result<AgentEvent, String> {
    if event.version != 1
        || !matches!(
            event.agent.as_str(),
            hook_installer::CODEX | hook_installer::CLAUDE_CODE | hook_installer::DSH
        )
    {
        return Err("unsupported event envelope".into());
    }
    let Some(canonical) = hook_installer::canonical_event(&event.agent, &event.event) else {
        return Err("unsupported hook event".into());
    };
    event.event = canonical;
    if event.session_id.is_empty() || event.session_id.chars().count() > 256 {
        return Err("invalid session id".into());
    }
    event.title = event.title.as_deref().and_then(sanitize_display_text);
    event.tool_name = event.tool_name.as_deref().and_then(sanitize_tool_name);
    event.message = event.message.as_deref().and_then(sanitize_display_text);
    event.turn_id = event.turn_id.as_deref().and_then(sanitize_identifier);
    event.session_source = event
        .session_source
        .as_deref()
        .and_then(sanitize_hook_token);
    event.compact_trigger = event
        .compact_trigger
        .as_deref()
        .and_then(sanitize_hook_token);
    if event.agent == hook_installer::CLAUDE_CODE {
        event.is_subagent = (event.is_subagent == Some(true)).then_some(true);
        event.has_active_background_tasks =
            (event.has_active_background_tasks == Some(true)).then_some(true);
    } else {
        event.is_subagent = None;
        event.has_active_background_tasks = None;
    }
    Ok(event)
}

fn summarize_prompt(prompt: &str) -> Option<String> {
    let mut skipping_files = false;
    let line = prompt.lines().find_map(|line| {
        let value = line.trim();
        if value.eq_ignore_ascii_case("# Files mentioned by the user:") {
            skipping_files = true;
            return None;
        }
        if value.eq_ignore_ascii_case("# My request for Codex:") {
            skipping_files = false;
            return None;
        }
        if skipping_files || value.is_empty() || value.starts_with("```") {
            return None;
        }
        let value = value.trim_start_matches(|character: char| {
            character.is_whitespace() || matches!(character, '#' | '>' | '-' | '*' | '`')
        });
        (!value.is_empty()).then_some(value)
    })?;
    let normalized = line.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&normalized, 80)
}

fn sanitize_tool_name(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || !value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | ':' | '.')
        })
    {
        return None;
    }
    truncate_chars(value, 64)
}

fn sanitize_identifier(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.chars().count() > 256
        || !value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        return None;
    }
    Some(value.to_string())
}

fn sanitize_hook_token(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.chars().count() > 32
        || !value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

fn sanitize_display_text(value: &str) -> Option<String> {
    let normalized = value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&normalized, 80)
}

fn truncate_chars(value: &str, limit: usize) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    let mut characters = value.chars();
    let prefix: String = characters.by_ref().take(limit).collect();
    if characters.next().is_some() {
        let mut shortened: String = prefix.chars().take(limit.saturating_sub(1)).collect();
        shortened.push('…');
        Some(shortened)
    } else {
        Some(prefix)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_summary_skips_attachment_wrapper_and_limits_unicode() {
        let prompt =
            "# Files mentioned by the user:\n\n/tmp/private.png\n\n# My request for Codex:\n\n"
                .to_string()
                + &"猫".repeat(100);
        let summary = summarize_prompt(&prompt).unwrap();
        assert_eq!(summary.chars().count(), 80);
        assert!(summary.ends_with('…'));
        assert!(!summary.contains("private"));
    }

    #[test]
    fn event_only_includes_opted_in_summary_and_safe_tool_name() {
        let input = HookInput {
            session_id: Some("session".into()),
            hook_event_name: Some("UserPromptSubmit".into()),
            turn_id: Some("turn-1".into()),
            agent_id: None,
            background_tasks: Vec::new(),
            transcript_path: None,
            display_title: None,
            source: None,
            trigger: None,
            prompt: Some("修复实时状态显示".into()),
            tool_name: Some("bad tool name".into()),
            message: None,
        };
        let event = build_event(hook_installer::CODEX, input, false, 42).unwrap();
        assert_eq!(event.timestamp, 42);
        assert_eq!(event.title, None);
        assert_eq!(event.tool_name, None);
        assert_eq!(event.turn_id.as_deref(), Some("turn-1"));
    }

    #[test]
    fn explicit_display_title_is_sanitized_without_task_summaries() {
        let input: HookInput = serde_json::from_value(serde_json::json!({
            "session_id": "agent-cat-probe-1",
            "hook_event_name": "Stop",
            "turn_id": "probe-turn-1",
            "display_title": " Agent Cat\n连接测试 "
        }))
        .unwrap();
        let event = build_event(hook_installer::CODEX, input, false, 42).unwrap();
        assert_eq!(event.title.as_deref(), Some("Agent Cat 连接测试"));
    }

    #[test]
    fn rejects_unknown_events_and_sanitizes_socket_payloads() {
        let unknown = HookInput {
            session_id: Some("session".into()),
            hook_event_name: Some("FutureEvent".into()),
            turn_id: None,
            agent_id: None,
            background_tasks: Vec::new(),
            transcript_path: None,
            display_title: None,
            source: None,
            trigger: None,
            prompt: None,
            tool_name: None,
            message: None,
        };
        assert!(build_event(hook_installer::CODEX, unknown, false, 42).is_err());

        let event = validate_incoming_event(AgentEvent {
            version: 1,
            agent: "codex".into(),
            session_id: "session".into(),
            event: "PreToolUse".into(),
            timestamp: 42,
            title: Some("  hello\nworld  ".into()),
            tool_name: Some("bad tool".into()),
            message: None,
            turn_id: Some("turn-1".into()),
            session_source: Some("COMPACT".into()),
            compact_trigger: Some("manual".into()),
            is_subagent: None,
            has_active_background_tasks: None,
        })
        .unwrap();
        assert_eq!(event.title.as_deref(), Some("hello world"));
        assert_eq!(event.tool_name, None);
        assert_eq!(event.session_source.as_deref(), Some("compact"));
    }

    #[test]
    fn health_check_does_not_emit_a_parse_error() {
        assert!(decode_wire_payload(HEALTH_CHECK_PAYLOAD).unwrap().is_none());
        assert!(decode_wire_payload(b"").is_err());
    }

    #[test]
    fn only_real_codex_events_can_verify_the_integration() {
        let event = |session_id: &str, name: &str| AgentEvent {
            version: 1,
            agent: "codex".into(),
            session_id: session_id.into(),
            event: name.into(),
            timestamp: 42,
            title: None,
            tool_name: None,
            message: None,
            turn_id: None,
            session_source: None,
            compact_trigger: None,
            is_subagent: None,
            has_active_background_tasks: None,
        };

        assert!(is_real_agent_event(&event("session-1", "SessionStart")));
        assert!(!is_real_agent_event(&event("agent-cat-test", "Stop")));
        assert!(!is_real_agent_event(&event("agent-cat-probe-1", "Stop")));
        assert!(!is_real_agent_event(&event("unknown", "HookParseError")));
    }

    #[test]
    fn versioned_wire_payload_keeps_observer_path_inside_the_backend() {
        let payload = HookWirePayload {
            wire_version: 2,
            event: AgentEvent {
                version: 1,
                agent: "codex".into(),
                session_id: "session".into(),
                event: "SessionEnd".into(),
                timestamp: 42,
                title: None,
                tool_name: None,
                message: None,
                turn_id: Some("turn-1".into()),
                session_source: None,
                compact_trigger: None,
                is_subagent: None,
                has_active_background_tasks: None,
            },
            transcript_path: Some("/private/transcript.jsonl".into()),
        };
        let decoded = decode_wire_payload(&serde_json::to_vec(&payload).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(decoded.event.event, "SessionEnd");
        assert_eq!(
            decoded.transcript_path.as_deref(),
            Some(std::path::Path::new("/private/transcript.jsonl"))
        );
    }

    #[test]
    fn claude_code_failure_events_use_the_shared_envelope() {
        let input: HookInput = serde_json::from_value(serde_json::json!({
            "session_id": "claude-session",
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash"
        }))
        .unwrap();
        let event = build_event(hook_installer::CLAUDE_CODE, input, false, 42).unwrap();
        assert_eq!(event.agent, hook_installer::CLAUDE_CODE);
        assert_eq!(event.event, "PostToolUseFailure");
        assert_eq!(event.tool_name.as_deref(), Some("Bash"));
        assert_eq!(
            incoming_agent_hint(&serde_json::to_vec(&event).unwrap()).as_deref(),
            Some("claude-code")
        );
    }

    #[test]
    fn codex_interrupt_is_installed_and_normalized_to_turn_interrupted() {
        assert!(hook_installer::supports_hook_event(
            hook_installer::CODEX,
            "Interrupt"
        ));
        assert!(hook_installer::supports_event(
            hook_installer::CODEX,
            "TurnInterrupted"
        ));
        // Claude Code 2.1.265 has no Interrupt hook event; a raw payload for it
        // must still be rejected at ingestion.
        assert!(!hook_installer::supports_hook_event(
            hook_installer::CLAUDE_CODE,
            "Interrupt"
        ));

        let input: HookInput = serde_json::from_value(serde_json::json!({
            "session_id": "codex-session",
            "hook_event_name": "Interrupt",
            "turn_id": "turn-9",
            "transcript_path": "/tmp/codex.jsonl"
        }))
        .unwrap();
        let event = build_event(hook_installer::CODEX, input, false, 42).unwrap();
        assert_eq!(event.agent, hook_installer::CODEX);
        assert_eq!(event.event, "TurnInterrupted");
        assert_eq!(event.turn_id.as_deref(), Some("turn-9"));

        // The wire payload built by the hook process already carries the
        // canonical name; validation must keep accepting it and not double-map.
        let decoded = decode_wire_payload(
            &serde_json::to_vec(&HookWirePayload {
                wire_version: 2,
                event: event.clone(),
                transcript_path: None,
            })
            .unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(decoded.event.event, "TurnInterrupted");

        // The canonical name and the raw hook name are both accepted from a
        // payload, and both end up canonical.
        let canonical = validate_incoming_event(event.clone()).unwrap();
        assert_eq!(canonical.event, "TurnInterrupted");
        let raw = AgentEvent {
            event: "Interrupt".into(),
            ..event
        };
        assert_eq!(
            validate_incoming_event(raw).unwrap().event,
            "TurnInterrupted"
        );
    }

    #[test]
    fn claude_code_hook_keeps_only_subagent_and_background_activity_flags() {
        let input: HookInput = serde_json::from_value(serde_json::json!({
            "session_id": "claude-session",
            "hook_event_name": "Stop",
            "agent_id": "a243f905527191087",
            "agent_type": "Explore",
            "background_tasks": [{
                "id": "task-1",
                "status": "running",
                "description": "private task description",
                "command": "private command"
            }]
        }))
        .unwrap();
        let event = build_event(hook_installer::CLAUDE_CODE, input, false, 42).unwrap();
        assert_eq!(event.is_subagent, Some(true));
        assert_eq!(event.has_active_background_tasks, Some(true));

        let serialized = serde_json::to_string(&event).unwrap();
        assert!(!serialized.contains("a243f905527191087"));
        assert!(!serialized.contains("private task description"));
        assert!(!serialized.contains("private command"));
    }

    #[test]
    fn claude_interrupt_is_normalized_to_turn_interrupted() {
        assert!(hook_installer::supports_hook_event(
            hook_installer::CLAUDE_CODE,
            "Interrupt"
        ));
        let input: HookInput = serde_json::from_value(serde_json::json!({
            "session_id": "claude-session",
            "hook_event_name": "Interrupt",
            "turn_id": "turn-7",
            "transcript_path": "/tmp/claude.jsonl"
        }))
        .unwrap();
        let event = build_event(hook_installer::CLAUDE_CODE, input, false, 42).unwrap();
        assert_eq!(event.agent, hook_installer::CLAUDE_CODE);
        assert_eq!(event.event, "TurnInterrupted");
        assert_eq!(event.turn_id.as_deref(), Some("turn-7"));

        // The hook process sends the canonical name over the wire; validation
        // accepts it without remapping and also normalizes a raw payload.
        let decoded = decode_wire_payload(
            &serde_json::to_vec(&HookWirePayload {
                wire_version: 2,
                event: event.clone(),
                transcript_path: None,
            })
            .unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(decoded.event.event, "TurnInterrupted");
        let raw = AgentEvent {
            event: "Interrupt".into(),
            ..event
        };
        assert_eq!(
            validate_incoming_event(raw).unwrap().event,
            "TurnInterrupted"
        );
    }

    #[test]
    fn claude_notification_keeps_only_sanitized_message_text() {
        assert!(hook_installer::supports_event(
            hook_installer::CLAUDE_CODE,
            "Notification"
        ));
        let input: HookInput = serde_json::from_value(serde_json::json!({
            "session_id": "claude-session",
            "hook_event_name": "Notification",
            "message": "  Claude needs your permission\nto use Bash  ",
            "title": "Claude Code",
            "notification_type": "permission_request",
            "transcript_path": "/tmp/claude.jsonl"
        }))
        .unwrap();
        let event = build_event(hook_installer::CLAUDE_CODE, input, false, 42).unwrap();
        assert_eq!(event.event, "Notification");
        assert_eq!(
            event.message.as_deref(),
            Some("Claude needs your permission to use Bash")
        );
        assert_eq!(event.title, None);

        // Sanitized again on the wire path, like every other free-text field.
        let mut raw = event.clone();
        raw.message = Some(format!("  hi\u{0007}there {}  ", "x".repeat(200)));
        let sanitized = validate_incoming_event(raw).unwrap();
        let message = sanitized.message.expect("message survives validation");
        assert!(message.starts_with("hi there "), "{message}");
        assert!(message.ends_with('…'));
        assert_eq!(message.chars().count(), 80);
    }
}
