import { describe, expect, it } from "vitest";
import { ANIMATIONS, spriteRows } from "./animation-table";

describe("animation timing", () => {
  it("keeps the ambient idle cycle at Codex's six-times action cadence", () => {
    expect(ANIMATIONS.idle.durations).toEqual([1680, 660, 660, 840, 840, 1920]);
    expect(ANIMATIONS.idle.durations.reduce((total, duration) => total + duration, 0)).toBe(6600);
  });

  it("provides one duration for every animation frame", () => {
    for (const definition of Object.values(ANIMATIONS)) {
      expect(definition.durations).toHaveLength(definition.frames);
      expect(definition.durations.every((duration) => duration > 0)).toBe(true);
    }
  });

  it("reserves the grid rows each spritesheet version actually ships", () => {
    expect([spriteRows(1), spriteRows(2), spriteRows(3)]).toEqual([9, 11, 17]);
    // Unknown versions fall back to the v1 layout instead of clipping the sheet.
    expect(spriteRows(0)).toBe(9);
    expect(spriteRows(9)).toBe(9);
    // Nine animation rows must fit inside every supported sheet.
    for (const version of [1, 2, 3]) {
      expect(spriteRows(version)).toBeGreaterThanOrEqual(9);
    }
  });
});
