# dsh-session-agent-cat

English · [简体中文](README.zh-CN.md)

A DeepSeek Harness plugin that makes the Agent Cat desktop pet react to
DeepSeek Harness activity. It subscribes to the `session/event` firehose (not
the `sessionTelemetry` service, so it coexists with the base telemetry
backend), maps lifecycle events onto Agent Cat's event vocabulary, and forwards
only sanitized metadata over Agent Cat's local socket. Tool arguments, file
contents, and terminal output never leave the harness process.

## Install

The plugin is published on npm as `dsh-session-agent-cat`. Install it into a
profile with DSH's own installer:

```sh
dsh plugin --profile <name> add dsh-session-agent-cat@0.1.5
```

The package declares `dsh.bundle.patch`, so DSH links it into the profile,
appends it to `dsh.profile.bundles`, and applies the bundle patch layer. Agent
Cat's Settings → Agents → DeepSeek Harness → **Connect** runs this command for
you. Patch changes hot-reload, but the plugin package is only loaded at
startup — restart DeepSeek Harness after the first install or an update.

`enabled` defaults to `true`; set it to `false` to stop forwarding. `endpoint`
overrides the default local endpoint (`~/.config/agent-cat/agent-cat.sock` on
macOS, `%APPDATA%\io.github.agent-cat\agent-cat.endpoint` on Windows).

## Compatibility

The package declares an `engines.dsh` range covering DeepSeek Harness 0.1, 0.2,
and every release from `0.3.0-rc.2` up to (but excluding) `1.0.0`. DSH evaluates
that range with prereleases included (`semver.satisfies(runtime, range, {
includePrerelease: true })` in `@deepseek-ai/dsh-app-boot`), so a future
prerelease minor such as `0.4.0-rc.1` is accepted without another metadata change.

The bridge relies on the public `session/event` and `session/disposed` seams. If
a future DSH release stops emitting them, the Agents card keeps the "Connected"
state it verified earlier and only the last-event line goes stale; reconnect the
integration after updating the plugin if you want to re-verify it.

## Event mapping

| DSH `event.type`                    | Agent Cat event        |
| ----------------------------------- | ---------------------- |
| `turn/start`                        | `SessionStart`         |
| `user/message` (human or goal round) | `UserPromptSubmit`    |
| `tool/call`                         | `PreToolUse`           |
| `tool/call` (`ask_user_question`)   | `PermissionRequest`    |
| `tool/result` (ok)                  | `PostToolUse`          |
| `tool/result` (error)               | `PostToolUseFailure`   |
| `approval/asked`                    | `PermissionRequest`    |
| `approval/decided` (`allowed-once`) | `PostToolUse`          |
| `compaction/start`                  | `PreCompact`           |
| `compaction/end`                    | `PostCompact`          |
| `turn/end` (completed)              | `Stop`                 |
| `turn/end` (error/blocked/max-tokens) | `StopFailure`        |
| `turn/end` (aborted/interrupted)    | `TurnInterrupted`      |
| `session/disposed`                  | `SessionEnd`           |

`tool/result` has no tool name of its own; the plugin recovers it from the
paired `tool/call` via `callId`. Non-grant approval outcomes (`rejected`,
`cancelled`, `unavailable`) and all other event types produce no reaction.

## Privacy

Events go only to Agent Cat's loopback socket. The plugin reads only identity
fields, sanitized tool names, and the first non-empty prompt line (up to 80
characters); payload contents are never copied or forwarded.
