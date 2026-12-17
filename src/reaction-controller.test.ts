import { describe, expect, it, vi } from "vitest";
import type { AnimationName } from "./animation-table";
import type { PetRenderer } from "./pet-renderer";
import { ReactionController } from "./reaction-controller";

function harness() {
  const calls: string[] = [];
  let complete: (() => void) | undefined;
  const renderer = {
    play(name: AnimationName, options?: { onComplete?: () => void }) { calls.push(name); complete = options?.onComplete; },
    look(direction: number) { calls.push(`look:${direction}`); },
  } as unknown as PetRenderer;
  return { calls, controller: new ReactionController(renderer), complete: () => complete?.() };
}

describe("ReactionController", () => {
  it("keeps waiting above click reactions and restores it after dragging", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PermissionRequest", timestamp: 1 });
    controller.interact("waving");
    controller.setDragging("right");
    controller.setDragging(null);
    expect(calls).toEqual(["waiting", "runningRight", "waiting"]);
    vi.advanceTimersByTime(120_000);
    expect(calls.at(-1)).toBe("waiting");
    vi.useRealTimers();
  });

  it("plays the completion sequence then returns to idle", () => {
    vi.useFakeTimers();
    const { calls, controller, complete } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "Stop", timestamp: 1 });
    complete();
    complete();
    complete();
    complete();
    expect(calls).toEqual(["review", "review", "jumping", "jumping", "idle"]);
    vi.useRealTimers();
  });

  it("shows a failure reaction when a Claude Code turn fails", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "PreToolUse", timestamp: 1 });
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "StopFailure", timestamp: 2 });
    expect(calls.at(-1)).toBe("failed");
    vi.useRealTimers();
  });

  it("keeps working until Claude background subagents return to the parent", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "UserPromptSubmit", timestamp: 1 });
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "SubagentStart", timestamp: 2 });
    controller.setAgentEvent({
      version: 1,
      agent: "claude-code",
      sessionId: "s",
      event: "Stop",
      timestamp: 3,
      hasActiveBackgroundTasks: true,
    });
    controller.setAgentEvent({
      version: 1,
      agent: "claude-code",
      sessionId: "s",
      event: "PreToolUse",
      timestamp: 4,
      toolName: "Read",
      isSubagent: true,
    });
    controller.setAgentEvent({
      version: 1,
      agent: "claude-code",
      sessionId: "s",
      event: "Stop",
      timestamp: 5,
      isSubagent: true,
    });

    expect(calls.at(-1)).toBe("running");
    expect(calls).not.toContain("review");

    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "Stop", timestamp: 6 });
    expect(calls.at(-1)).toBe("review");
    controller.dispose();
    vi.useRealTimers();
  });

  it("ignores duplicate and late events after completion", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    const stop = { version: 1, agent: "codex", sessionId: "s", event: "Stop", timestamp: 20 } as const;
    controller.setAgentEvent(stop);
    controller.setAgentEvent(stop);
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PreToolUse", timestamp: 10 });
    expect(calls).toEqual(["review"]);
    controller.dispose();
    vi.useRealTimers();
  });

  it("keeps showing failed after inactivity until another event arrives", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PreToolUse", timestamp: 1 });
    vi.advanceTimersByTime(120_000);
    expect(calls).toEqual(["running", "failed"]);
    controller.setDragging("right");
    controller.setDragging(null);
    expect(calls.slice(-2)).toEqual(["runningRight", "failed"]);
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PostToolUse", timestamp: 2 });
    expect(calls.at(-1)).toBe("running");
    controller.dispose();
    vi.useRealTimers();
  });

  it("keeps working while another session completes", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s1", event: "PreToolUse", timestamp: 1 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s2", event: "PreToolUse", timestamp: 2 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s1", event: "Stop", timestamp: 3 });
    expect(calls.at(-1)).toBe("running");
    expect(calls).not.toContain("review");
    controller.dispose();
    vi.useRealTimers();
  });

  it("returns only the interrupted session to idle", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s1", turnId: "t1", event: "PreToolUse", timestamp: 1 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s2", turnId: "t2", event: "PreToolUse", timestamp: 2 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s1", turnId: "t1", event: "TurnInterrupted", timestamp: 3 });
    expect(calls.at(-1)).toBe("running");
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s2", turnId: "t2", event: "TurnInterrupted", timestamp: 4 });
    expect(calls.at(-1)).toBe("idle");
    controller.dispose();
    vi.useRealTimers();
  });

  it("returns a Claude Code session without a turn id to idle after interruption", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "UserPromptSubmit", timestamp: 1 });
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "TurnInterrupted", timestamp: 2 });
    expect(calls.at(-1)).toBe("idle");
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "PostToolUse", timestamp: 3 });
    expect(calls.at(-1)).toBe("idle");
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "UserPromptSubmit", timestamp: 4 });
    expect(calls.at(-1)).toBe("running");
    controller.dispose();
    vi.useRealTimers();
  });

  it("does not reactivate an interrupted turn but accepts a different turn", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", turnId: "t1", event: "PreToolUse", timestamp: 1 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", turnId: "t1", event: "TurnInterrupted", timestamp: 2 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", turnId: "t1", event: "PostToolUse", timestamp: 3 });
    expect(calls.at(-1)).toBe("idle");
    expect((controller as unknown as { sessions: Map<string, unknown> }).sessions.size).toBe(0);
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", turnId: "t2", event: "UserPromptSubmit", timestamp: 4 });
    expect(calls.at(-1)).toBe("running");
    controller.dispose();
    vi.useRealTimers();
  });

  it("ignores an old interruption after a new turn starts", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", turnId: "t1", event: "PreToolUse", timestamp: 1 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", turnId: "t2", event: "UserPromptSubmit", timestamp: 2 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", turnId: "t1", event: "TurnInterrupted", timestamp: 3 });
    expect(calls.at(-1)).toBe("running");
    controller.dispose();
    vi.useRealTimers();
  });

  it("reset accepts resumed session activity after integration is re-enabled", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", turnId: "t1", event: "SessionEnd", timestamp: 1 });
    controller.reset();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", turnId: "t2", event: "PreToolUse", timestamp: 2 });
    expect(calls.at(-1)).toBe("running");
    controller.dispose();
    vi.useRealTimers();
  });

  it("keeps identical session ids isolated across agents", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "shared", event: "PreToolUse", timestamp: 1 });
    controller.setAgentEvent({ version: 1, agent: "second-agent", sessionId: "shared", event: "PreToolUse", timestamp: 2 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "shared", event: "Stop", timestamp: 3 });
    expect(calls.at(-1)).toBe("running");
    expect(calls).not.toContain("review");
    controller.dispose();
    vi.useRealTimers();
  });

  it("reset clears a stuck dragging animation", () => {
    const { calls, controller } = harness();
    controller.setDragging("right");
    controller.reset();
    expect(calls).toEqual(["runningRight", "idle"]);
  });

  it("does not restart a dragging animation when its direction is unchanged", () => {
    const { calls, controller } = harness();
    controller.setDragging("right");
    controller.setDragging("right");
    controller.setDragging("right");
    expect(calls).toEqual(["runningRight"]);
  });

  it("does not let agent updates restart the active drag animation", () => {
    let playbackKey = "";
    let restarts = 0;
    const renderer = {
      play(name: AnimationName, options?: { force?: boolean }) {
        if (options?.force || playbackKey !== name) {
          playbackKey = name;
          restarts += 1;
        }
      },
      look() {},
    } as unknown as PetRenderer;
    const controller = new ReactionController(renderer);
    controller.setDragging("right");
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "UserPromptSubmit", timestamp: 1 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PreToolUse", timestamp: 2 });
    expect(restarts).toBe(1);
    controller.setDragging(null);
    expect(restarts).toBe(2);
    controller.dispose();
  });

  it("keeps inactive sessions so later activity can recover them", () => {
    vi.useFakeTimers();
    const { controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PreToolUse", timestamp: 1 });
    vi.advanceTimersByTime(120_000);
    expect((controller as unknown as { sessions: Map<string, unknown> }).sessions.size).toBe(1);
    controller.dispose();
    vi.useRealTimers();
  });

  it("removes a stalled session after the warning retention period", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PreToolUse", timestamp: 1 });
    vi.advanceTimersByTime(120_000 + 10 * 60_000 - 1);
    expect((controller as unknown as { sessions: Map<string, unknown> }).sessions.size).toBe(1);
    vi.advanceTimersByTime(1);
    expect((controller as unknown as { sessions: Map<string, unknown> }).sessions.size).toBe(0);
    expect(calls.at(-1)).toBe("idle");
    controller.dispose();
    vi.useRealTimers();
  });

  it("cancels stalled cleanup when a later event changes the session state", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PreToolUse", timestamp: 1 });
    vi.advanceTimersByTime(120_000 + 5 * 60_000);
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PermissionRequest", timestamp: 2 });
    vi.advanceTimersByTime(5 * 60_000);
    expect((controller as unknown as { sessions: Map<string, unknown> }).sessions.size).toBe(1);
    expect(calls.at(-1)).toBe("waiting");
    controller.dispose();
    vi.useRealTimers();
  });

  it("returns manual compaction to idle", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PreCompact", timestamp: 1, compactTrigger: "manual" });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PostCompact", timestamp: 2, compactTrigger: "manual" });
    expect(calls.at(-1)).toBe("idle");
    controller.dispose();
    vi.useRealTimers();
  });

  it("recovers a stalled session when compaction starts", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PreToolUse", timestamp: 1 });
    vi.advanceTimersByTime(120_000);
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PreCompact", timestamp: 2 });
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "s", event: "PostCompact", timestamp: 3, compactTrigger: "auto" });
    expect(calls.at(-1)).toBe("running");
    controller.dispose();
    vi.useRealTimers();
  });

  it("lets another session completion interrupt the stalled animation", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "stalled", event: "PreToolUse", timestamp: 1 });
    vi.advanceTimersByTime(120_000);
    controller.setAgentEvent({ version: 1, agent: "codex", sessionId: "done", event: "Stop", timestamp: 2 });
    expect(calls.at(-1)).toBe("review");
    controller.dispose();
    vi.useRealTimers();
  });

  it("shows a Claude Code notification as a temporary waiting animation", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "PreToolUse", timestamp: 1 });
    expect(calls.at(-1)).toBe("running");
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "Notification", timestamp: 2, message: "Claude is waiting for your input" });
    expect(calls.at(-1)).toBe("waiting");
    vi.advanceTimersByTime(29_999);
    expect(calls.at(-1)).toBe("waiting");
    vi.advanceTimersByTime(1);
    // The session is still working underneath: notification expires back to it.
    expect(calls.at(-1)).toBe("running");
    controller.dispose();
    vi.useRealTimers();
  });

  it("returns to idle after a notification when nothing else is running", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "Notification", timestamp: 1, message: "Needs your attention" });
    expect(calls.at(-1)).toBe("waiting");
    vi.advanceTimersByTime(30_000);
    expect(calls.at(-1)).toBe("idle");
    // The session is not pinned in waiting: interactions work again.
    controller.interact("waving");
    expect(calls.at(-1)).toBe("waving");
    controller.dispose();
    vi.useRealTimers();
  });

  it("lets notifications after Stop display and then expire", () => {
    vi.useFakeTimers();
    const { calls, controller, complete } = harness();
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "PreToolUse", timestamp: 1 });
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "Stop", timestamp: 2 });
    complete();
    complete();
    complete();
    complete();
    expect(calls.at(-1)).toBe("idle");
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "Notification", timestamp: 3, message: "Claude is waiting for your input" });
    expect(calls.at(-1)).toBe("waiting");
    vi.advanceTimersByTime(30_000);
    expect(calls.at(-1)).toBe("idle");
    controller.dispose();
    vi.useRealTimers();
  });

  it("plays a click interaction immediately during a notification waiting overlay", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "Notification", timestamp: 1, message: "Needs your attention" });
    expect(calls.at(-1)).toBe("waiting");
    controller.interact("waving");
    expect(calls.at(-1)).toBe("waving");
    // The notification timer was cleared, so expiry cannot redraw over the click.
    vi.advanceTimersByTime(30_000);
    expect(calls.at(-1)).toBe("waving");
    controller.dispose();
    vi.useRealTimers();
  });

  it("still refuses click interactions during a persistent PermissionRequest waiting state", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "PermissionRequest", timestamp: 1 });
    expect(calls.at(-1)).toBe("waiting");
    const before = calls.length;
    controller.interact("waving");
    expect(calls).toHaveLength(before);
    controller.dispose();
    vi.useRealTimers();
  });

  it("cancels the notification waiting state on the next real event", () => {
    vi.useFakeTimers();
    const { calls, controller } = harness();
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "Notification", timestamp: 1, message: "Needs your attention" });
    expect(calls.at(-1)).toBe("waiting");
    controller.setAgentEvent({ version: 1, agent: "claude-code", sessionId: "s", event: "UserPromptSubmit", timestamp: 2 });
    expect(calls.at(-1)).toBe("running");
    vi.advanceTimersByTime(30_000);
    // The old notification timer must not flip the session back after expiry.
    expect(calls.at(-1)).toBe("running");
    controller.dispose();
    vi.useRealTimers();
  });
});
