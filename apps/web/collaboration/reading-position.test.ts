import { beforeEach, describe, expect, it } from "vitest";

import {
  ReadingPositionRegistry,
  distanceFromBottom,
  isAtBottom,
  nextFollowState,
  readingPositionKey,
  subtaskReadingPositions,
} from "./reading-position";

describe("reading position keys", () => {
  it("includes parent session, task, and attempt", () => {
    const key = readingPositionKey("parent-a", "task-a", 2);
    expect(key).not.toBe(readingPositionKey("parent-b", "task-a", 2));
    expect(key).not.toBe(readingPositionKey("parent-a", "task-b", 2));
    expect(key).not.toBe(readingPositionKey("parent-a", "task-a", 3));
  });
});

describe("follow state", () => {
  it("recognizes the bottom with a small rounding tolerance", () => {
    expect(distanceFromBottom(1_000, 400, 600)).toBe(0);
    expect(isAtBottom(1_000, 400, 580)).toBe(true);
    expect(isAtBottom(1_000, 400, 500)).toBe(false);
  });

  it("releases follow only after an upward reader movement", () => {
    expect(
      nextFollowState({
        previousTop: 500,
        scrollTop: 450,
        scrollHeight: 2_000,
        clientHeight: 400,
        follow: true,
      }),
    ).toBe(false);
  });

  it("does not release follow when content growth leaves the top unchanged", () => {
    expect(
      nextFollowState({
        previousTop: 500,
        scrollTop: 500,
        scrollHeight: 2_500,
        clientHeight: 400,
        follow: true,
      }),
    ).toBe(true);
  });

  it("re-pins when the reader returns to the bottom", () => {
    expect(
      nextFollowState({
        previousTop: 100,
        scrollTop: 1_600,
        scrollHeight: 2_000,
        clientHeight: 400,
        follow: false,
      }),
    ).toBe(true);
  });
});

describe("ReadingPositionRegistry", () => {
  beforeEach(() => subtaskReadingPositions.clear());

  it("round-trips scrollTop and follow across unmount/remount", () => {
    const registry = new ReadingPositionRegistry();
    const key = readingPositionKey("parent", "task", 1);
    registry.save(key, { scrollTop: 321, follow: false });
    expect(registry.load(key)).toEqual({ scrollTop: 321, follow: false });
    registry.delete(key);
    expect(registry.load(key)).toBeNull();
  });

  it("clamps invalid negative positions and bounds retained keys", () => {
    const registry = new ReadingPositionRegistry();
    registry.save("negative", { scrollTop: -20, follow: true });
    expect(registry.load("negative")?.scrollTop).toBe(0);
    for (let index = 0; index < 205; index += 1) {
      registry.save(`key-${index}`, { scrollTop: index, follow: false });
    }
    expect(registry.load("key-0")).toBeNull();
    expect(registry.load("key-204")?.scrollTop).toBe(204);
  });
});
