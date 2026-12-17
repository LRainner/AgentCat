import { describe, expect, it } from "vitest";
import {
  MAX_TERMINAL_SESSIONS,
  MAX_TERMINAL_TURNS,
  endsAgentTurn,
  TerminalEventLedger,
} from "./terminal-event-ledger";
import type { AgentEvent } from "./types";
import type { AgentEventName } from "./agents";

function event(sessionId: string, turnId: string, name: AgentEventName, timestamp: number): AgentEvent {
  return { version: 1, agent: "codex", sessionId, turnId, event: name, timestamp };
}

describe("TerminalEventLedger", () => {
  it("does not end the parent turn for active background or subagent stops", () => {
    const stop = event("session", "turn-1", "Stop", 1);
    expect(endsAgentTurn(stop)).toBe(true);
    expect(endsAgentTurn({ ...stop, hasActiveBackgroundTasks: true })).toBe(false);
    expect(endsAgentTurn({ ...stop, isSubagent: true })).toBe(false);
  });

  it("bounds terminal session and turn tombstones", () => {
    const ledger = new TerminalEventLedger();
    for (let index = 0; index <= Math.max(MAX_TERMINAL_SESSIONS, MAX_TERMINAL_TURNS); index += 1) {
      const terminal = event(`session-${index}`, `turn-${index}`, "TurnInterrupted", index);
      ledger.recordTurn(terminal);
    }

    expect(ledger.shouldIgnore(event("session-0", "turn-0", "PostToolUse", 1_000))).toBe(false);
    const newest = Math.max(MAX_TERMINAL_SESSIONS, MAX_TERMINAL_TURNS);
    expect(ledger.shouldIgnore(event(`session-${newest}`, `turn-${newest}`, "PostToolUse", 1_000))).toBe(true);
  });

  it("keeps an ended session closed until a new session start", () => {
    const ledger = new TerminalEventLedger();
    ledger.recordSessionEnd(event("session", "turn-1", "SessionEnd", 2));
    expect(ledger.shouldIgnore(event("session", "turn-2", "PostToolUse", 3))).toBe(true);
    const resumed = {
      ...event("session", "turn-1", "SessionStart", 4),
      sessionSource: "resume",
    };
    expect(ledger.shouldIgnore(resumed)).toBe(false);
    ledger.recordActivity(resumed);
    expect(ledger.shouldIgnore(event("session", "turn-1", "PostToolUse", 5))).toBe(false);
  });

  it("rejects an old turn interruption after a new turn starts", () => {
    const ledger = new TerminalEventLedger();
    ledger.recordActivity(event("session", "turn-1", "PreToolUse", 1));
    ledger.recordActivity(event("session", "turn-2", "UserPromptSubmit", 2));
    expect(ledger.shouldIgnore(event("session", "turn-1", "TurnInterrupted", 3))).toBe(true);
    expect(ledger.shouldIgnore(event("session", "turn-2", "PostToolUse", 4))).toBe(false);
  });

  it("allows a new prompt to reopen an ended session when session start was missed", () => {
    const ledger = new TerminalEventLedger();
    ledger.recordSessionEnd(event("session", "turn-1", "SessionEnd", 1));
    const prompt = event("session", "turn-2", "UserPromptSubmit", 2);
    expect(ledger.shouldIgnore(prompt)).toBe(false);
    ledger.recordActivity(prompt);
    expect(ledger.shouldIgnore(event("session", "turn-2", "PreToolUse", 3))).toBe(false);
  });

  it("keeps a turn terminal without turn ids until the next prompt", () => {
    const ledger = new TerminalEventLedger();
    const claudeEvent = (name: AgentEventName, timestamp: number): AgentEvent => ({
      version: 1,
      agent: "claude-code",
      sessionId: "session",
      event: name,
      timestamp,
    });
    ledger.recordTurn(claudeEvent("Stop", 2));
    expect(ledger.shouldIgnore(claudeEvent("PostToolUse", 3))).toBe(true);
    const nextPrompt = claudeEvent("UserPromptSubmit", 4);
    expect(ledger.shouldIgnore(nextPrompt)).toBe(false);
    ledger.recordActivity(nextPrompt);
    expect(ledger.shouldIgnore(claudeEvent("PreToolUse", 5))).toBe(false);
  });

  it("rejects a stale prompt after a turn ended without a turn id", () => {
    const ledger = new TerminalEventLedger();
    const claudeEvent = (name: AgentEventName, timestamp: number): AgentEvent => ({
      version: 1,
      agent: "claude-code",
      sessionId: "session",
      event: name,
      timestamp,
    });
    ledger.recordTurn(claudeEvent("Stop", 10));
    // 迟到的旧 UserPromptSubmit：时间戳早于回合结束时间，必须被忽略，
    // 否则 recordActivity 会清掉 turnEnded，放行后续迟到的 PostToolUse。
    expect(ledger.shouldIgnore(claudeEvent("UserPromptSubmit", 1))).toBe(true);
    expect(ledger.shouldIgnore(claudeEvent("PostToolUse", 2))).toBe(true);
  });

  it("lets notifications through after a turn ended without a turn id", () => {
    const ledger = new TerminalEventLedger();
    const claudeEvent = (name: AgentEventName, timestamp: number): AgentEvent => ({
      version: 1,
      agent: "claude-code",
      sessionId: "session",
      event: name,
      timestamp,
    });
    ledger.recordTurn(claudeEvent("Stop", 10));
    // idle_prompt notifications arrive after Stop and carry no turn id; they
    // must reach the status bubble / reaction layer without reopening the turn.
    expect(ledger.shouldIgnore(claudeEvent("Notification", 20))).toBe(false);
    // A stale notification (timestamp before Stop) is still dropped, and the
    // turn stays terminal for ordinary late events.
    expect(ledger.shouldIgnore(claudeEvent("Notification", 5))).toBe(true);
    expect(ledger.shouldIgnore(claudeEvent("PostToolUse", 21))).toBe(true);
  });

  it("lets notifications through when they reference an ended turn", () => {
    const ledger = new TerminalEventLedger();
    const notified = { ...event("session", "turn-1", "Notification", 5), agent: "claude-code" };
    ledger.recordTurn({ ...event("session", "turn-1", "Stop", 2), agent: "claude-code" });
    expect(ledger.shouldIgnore(notified)).toBe(false);
    // Ordinary events referencing the ended turn stay ignored.
    expect(ledger.shouldIgnore({ ...event("session", "turn-1", "PostToolUse", 6), agent: "claude-code" })).toBe(true);
  });

  it("still keeps an ended session closed for notifications", () => {
    const ledger = new TerminalEventLedger();
    ledger.recordSessionEnd({ ...event("session", "turn-1", "SessionEnd", 2), agent: "claude-code" });
    expect(ledger.shouldIgnore({ ...event("session", "", "Notification", 3), agent: "claude-code" })).toBe(true);
  });

  it("rejects a stale session start after a turn ended without a turn id", () => {
    const ledger = new TerminalEventLedger();
    const claudeEvent = (name: AgentEventName, timestamp: number): AgentEvent => ({
      version: 1,
      agent: "claude-code",
      sessionId: "session",
      event: name,
      timestamp,
    });
    ledger.recordTurn(claudeEvent("Stop", 10));
    expect(ledger.shouldIgnore(claudeEvent("SessionStart", 1))).toBe(true);
    expect(ledger.shouldIgnore(claudeEvent("PostToolUse", 2))).toBe(true);
  });
});
