import { describe, expect, test } from "vitest";

import {
  activateWorkPanelTab,
  closeWorkPanelTab,
  closeOtherWorkPanelTabs,
  closeAllWorkPanelTabs,
  defaultWorkPanelTabs,
  moveWorkPanelTab,
  openWorkPanelCanvasTab,
  openWorkPanelFileTab,
  openWorkPanelKnowledgeSourceTab,
  openWorkPanelSubtaskTab,
  openWorkPanelWikiPageTab,
  openWorkPanelTab,
  parseStoredWorkPanelTabs,
  replaceWorkPanelTab,
  sanitizeWorkPanelTabs,
  serializeWorkPanelTabs,
  workPanelTabStep,
  type WorkPanelTabsState,
} from "./work-panel-tabs";

describe("defaultWorkPanelTabs", () => {
  test("starts on the evidence view, not the status dump (design §2.2)", () => {
    expect(defaultWorkPanelTabs()).toEqual({
      tabs: [{ id: "changes", kind: "changes" }],
      activeId: "changes",
    });
  });
});

describe("openWorkPanelTab", () => {
  test("appends a new tab and activates it", () => {
    const state = openWorkPanelTab(defaultWorkPanelTabs(), "files");
    expect(state.tabs.map((tab) => tab.id)).toEqual(["changes", "files"]);
    expect(state.activeId).toBe("files");
  });

  test("reuses an already open tab instead of duplicating it", () => {
    const once = openWorkPanelTab(defaultWorkPanelTabs(), "files");
    const twice = openWorkPanelTab(once, "files");
    expect(twice.tabs).toHaveLength(2);
    expect(twice.activeId).toBe("files");
  });
});

describe("openWorkPanelFileTab", () => {
  test("every opened file is its own tab (design §8)", () => {
    const state = openWorkPanelFileTab(
      openWorkPanelFileTab(defaultWorkPanelTabs(), "src/a.ts"),
      "src/b.ts",
    );
    expect(state.tabs).toEqual([
      { id: "changes", kind: "changes" },
      { id: "file:src/a.ts", kind: "file", path: "src/a.ts" },
      { id: "file:src/b.ts", kind: "file", path: "src/b.ts" },
    ]);
    expect(state.activeId).toBe("file:src/b.ts");
  });

  test("reopening the same file reuses its tab", () => {
    const state = openWorkPanelFileTab(
      openWorkPanelFileTab(defaultWorkPanelTabs(), "src/a.ts"),
      "src/a.ts",
    );
    expect(state.tabs).toHaveLength(2);
    expect(state.activeId).toBe("file:src/a.ts");
  });
});

describe("openWorkPanelSubtaskTab", () => {
  test("uses taskId as the stable identity and reuses the same tab", () => {
    const once = openWorkPanelSubtaskTab(defaultWorkPanelTabs(), "task-a", "核对员");
    const twice = openWorkPanelSubtaskTab(once, "task-a", "核对员");
    expect(once.tabs).toEqual([
      { id: "changes", kind: "changes" },
      { id: "subtask:task-a", kind: "subtask", taskId: "task-a", taskLabel: "核对员" },
    ]);
    expect(twice).toEqual({ ...once, activeId: "subtask:task-a" });
    expect(twice.tabs).toHaveLength(2);
  });

  test("distinguishes same-named tasks by id, including across groups", () => {
    const state = openWorkPanelSubtaskTab(
      openWorkPanelSubtaskTab(defaultWorkPanelTabs(), "group-a-task", "Researcher"),
      "group-b-task",
    );
    expect(state.tabs.map((tab) => tab.id)).toEqual([
      "changes",
      "subtask:group-a-task",
      "subtask:group-b-task",
    ]);
    expect(state.activeId).toBe("subtask:group-b-task");
  });

  test("round-trips through persistence and drops malformed subtask tabs", () => {
    const state = openWorkPanelSubtaskTab(defaultWorkPanelTabs(), "task/with:symbols", "Evidence");
    expect(parseStoredWorkPanelTabs(serializeWorkPanelTabs(state))).toEqual(state);
    const malformed = JSON.stringify({
      tabs: [{ kind: "subtask" }, { kind: "subtask", taskId: "task-a" }],
      activeId: "subtask:task-a",
    });
    expect(parseStoredWorkPanelTabs(malformed)).toEqual({
      tabs: [{ id: "subtask:task-a", kind: "subtask", taskId: "task-a" }],
      activeId: "subtask:task-a",
    });
  });
});

describe("closeWorkPanelTab", () => {
  test("activates the next tab, else the previous one", () => {
    const state: WorkPanelTabsState = {
      tabs: [
        { id: "pending", kind: "pending" },
        { id: "status", kind: "status" },
        { id: "files", kind: "files" },
      ],
      activeId: "status",
    };
    expect(closeWorkPanelTab(state, "status")).toEqual({
      tabs: [
        { id: "pending", kind: "pending" },
        { id: "files", kind: "files" },
      ],
      activeId: "files",
    });
    expect(closeWorkPanelTab({ ...state, activeId: "files" }, "files")).toEqual({
      tabs: [
        { id: "pending", kind: "pending" },
        { id: "status", kind: "status" },
      ],
      activeId: "status",
    });
  });

  test("closing the last tab leaves an empty strip", () => {
    expect(closeWorkPanelTab(defaultWorkPanelTabs(), "changes")).toEqual({
      tabs: [],
      activeId: null,
    });
  });

  test("closing an inactive tab keeps the active one", () => {
    const state: WorkPanelTabsState = {
      tabs: [
        { id: "pending", kind: "pending" },
        { id: "status", kind: "status" },
      ],
      activeId: "pending",
    };
    expect(closeWorkPanelTab(state, "status")).toEqual({
      tabs: [{ id: "pending", kind: "pending" }],
      activeId: "pending",
    });
  });
});

describe("closeOtherWorkPanelTabs", () => {
  test("keeps only the named tab and activates it", () => {
    const state: WorkPanelTabsState = {
      tabs: [
        { id: "pending", kind: "pending" },
        { id: "status", kind: "status" },
        { id: "files", kind: "files" },
      ],
      activeId: "pending",
    };
    expect(closeOtherWorkPanelTabs(state, "status")).toEqual({
      tabs: [{ id: "status", kind: "status" }],
      activeId: "status",
    });
  });

  test("a right-clicked background tab takes focus rather than the active one", () => {
    // The affordance acts on the tab it was opened on: closing "others" from a
    // non-active tab must not leave the previously-active tab selected.
    const state: WorkPanelTabsState = {
      tabs: [
        { id: "changes", kind: "changes" },
        { id: "files", kind: "files" },
      ],
      activeId: "files",
    };
    expect(closeOtherWorkPanelTabs(state, "changes")).toEqual({
      tabs: [{ id: "changes", kind: "changes" }],
      activeId: "changes",
    });
  });

  test("an unknown id is a no-op", () => {
    const state = defaultWorkPanelTabs();
    expect(closeOtherWorkPanelTabs(state, "bogus")).toBe(state);
  });
});

describe("closeAllWorkPanelTabs", () => {
  test("empties the strip and clears the selection", () => {
    const state: WorkPanelTabsState = {
      tabs: [
        { id: "changes", kind: "changes" },
        { id: "files", kind: "files" },
      ],
      activeId: "files",
    };
    expect(closeAllWorkPanelTabs(state)).toEqual({ tabs: [], activeId: null });
  });

  test("an already-empty strip is a no-op", () => {
    const state: WorkPanelTabsState = { tabs: [], activeId: null };
    expect(closeAllWorkPanelTabs(state)).toBe(state);
  });
});

describe("activateWorkPanelTab", () => {
  test("ignores a tab that is not open", () => {
    const state = defaultWorkPanelTabs();
    expect(activateWorkPanelTab(state, "review")).toBe(state);
  });
});

describe("replaceWorkPanelTab", () => {
  test("turns the launcher tab into the selected kind", () => {
    const withLauncher = openWorkPanelTab(defaultWorkPanelTabs(), "new");
    expect(replaceWorkPanelTab(withLauncher, "new", "review")).toEqual({
      tabs: [
        { id: "changes", kind: "changes" },
        { id: "review", kind: "review" },
      ],
      activeId: "review",
    });
  });

  test("reuses an open destination instead of stacking duplicates", () => {
    const state = openWorkPanelTab(openWorkPanelTab(defaultWorkPanelTabs(), "new"), "files");
    expect(replaceWorkPanelTab(state, "new", "files")).toEqual({
      tabs: [
        { id: "changes", kind: "changes" },
        { id: "files", kind: "files" },
      ],
      activeId: "files",
    });
  });

  test("falls back to opening when the launcher is gone", () => {
    expect(replaceWorkPanelTab(defaultWorkPanelTabs(), "new", "files")).toEqual({
      tabs: [
        { id: "changes", kind: "changes" },
        { id: "files", kind: "files" },
      ],
      activeId: "files",
    });
  });
});

describe("moveWorkPanelTab", () => {
  const state: WorkPanelTabsState = {
    tabs: [
      { id: "changes", kind: "changes" },
      { id: "files", kind: "files" },
      { id: "file:src/a.ts", kind: "file", path: "src/a.ts" },
    ],
    activeId: "files",
  };

  test("reorders to an absolute index and keeps the active tab", () => {
    expect(moveWorkPanelTab(state, "files", 2).tabs.map((tab) => tab.id)).toEqual([
      "changes",
      "file:src/a.ts",
      "files",
    ]);
    expect(moveWorkPanelTab(state, "files", 2).activeId).toBe("files");
    expect(moveWorkPanelTab(state, "file:src/a.ts", 0).tabs[0].id).toBe(
      "file:src/a.ts",
    );
  });

  test("clamps out-of-range indices and no-ops identity moves", () => {
    expect(moveWorkPanelTab(state, "files", -5).tabs[0].id).toBe("files");
    expect(moveWorkPanelTab(state, "files", 99).tabs.at(-1)?.id).toBe("files");
    expect(moveWorkPanelTab(state, "files", 1)).toBe(state);
    expect(moveWorkPanelTab(state, "missing", 0)).toBe(state);
  });
});

describe("sanitizeWorkPanelTabs", () => {
  test("drops unknown kinds, duplicates, and malformed file tabs", () => {
    const dirty = {
      tabs: [
        { id: "status", kind: "status" },
        { id: "status", kind: "status" },
        { id: "bogus", kind: "unknown" },
        { id: "files", kind: "files" },
        { id: "file:", kind: "file" },
      ],
      activeId: "missing",
    } as unknown as WorkPanelTabsState;
    expect(sanitizeWorkPanelTabs(dirty)).toEqual({
      tabs: [
        { id: "status", kind: "status" },
        { id: "files", kind: "files" },
      ],
      activeId: "files",
    });
  });

  test("keeps a valid active id and survives an empty strip", () => {
    expect(
      sanitizeWorkPanelTabs({
        tabs: [{ id: "review", kind: "review" }],
        activeId: "review",
      }),
    ).toEqual({ tabs: [{ id: "review", kind: "review" }], activeId: "review" });
    expect(sanitizeWorkPanelTabs({ tabs: [], activeId: "review" })).toEqual({
      tabs: [],
      activeId: null,
    });
  });
});

describe("serializeWorkPanelTabs / parseStoredWorkPanelTabs", () => {
  test("round-trips order, active tab, and file paths", () => {
    const state = openWorkPanelFileTab(
      openWorkPanelTab(defaultWorkPanelTabs(), "files"),
      "src/deep/file.md",
    );
    expect(parseStoredWorkPanelTabs(serializeWorkPanelTabs(state))).toEqual(state);
  });

  test("rejects malformed payloads and repairs stale ids", () => {
    expect(parseStoredWorkPanelTabs("not json")).toBeNull();
    expect(parseStoredWorkPanelTabs('{"tabs":"nope"}')).toBeNull();
    expect(parseStoredWorkPanelTabs(null)).toBeNull();
    const stale = JSON.stringify({
      tabs: [{ kind: "files" }, { kind: "bogus" }],
      activeId: "bogus",
    });
    expect(parseStoredWorkPanelTabs(stale)).toEqual({
      tabs: [{ id: "files", kind: "files" }],
      activeId: "files",
    });
  });
});

describe("workPanelTabStep", () => {
  test("wraps around and supports Home/End", () => {
    expect(workPanelTabStep({ key: "ArrowLeft" }, 0, 3)).toBe(2);
    expect(workPanelTabStep({ key: "ArrowRight" }, 2, 3)).toBe(0);
    expect(workPanelTabStep({ key: "Home" }, 2, 3)).toBe(0);
    expect(workPanelTabStep({ key: "End" }, 0, 3)).toBe(2);
    expect(workPanelTabStep({ key: "Tab" }, 0, 3)).toBeNull();
    expect(workPanelTabStep({ key: "ArrowLeft" }, 0, 0)).toBeNull();
    expect(workPanelTabStep({ key: "ArrowLeft" }, -1, 3)).toBeNull();
  });
});

describe("Knowledge work-panel resources", () => {
  test("uses stable host-owned IDs and reuses resource tabs", () => {
    let state = openWorkPanelCanvasTab(defaultWorkPanelTabs(), "canvas-a");
    state = openWorkPanelWikiPageTab(state, "page-a");
    state = openWorkPanelKnowledgeSourceTab(state, "source-a");
    expect(state.tabs.map((tab) => tab.id)).toEqual([
      "changes",
      "canvas:canvas-a",
      "wiki:page-a",
      "source:source-a",
    ]);
    const reopened = openWorkPanelCanvasTab(state, "canvas-a");
    expect(reopened.tabs).toHaveLength(state.tabs.length);
    expect(reopened.activeId).toBe("canvas:canvas-a");
  });

  test("round-trips resource identity and drops malformed resource tabs", () => {
    let state = openWorkPanelCanvasTab(defaultWorkPanelTabs(), "canvas-one");
    state = openWorkPanelWikiPageTab(state, "page-one");
    state = openWorkPanelKnowledgeSourceTab(state, "source-one");
    expect(parseStoredWorkPanelTabs(serializeWorkPanelTabs(state))).toEqual(state);
    const malformed = JSON.stringify({
      tabs: [
        { kind: "canvas" },
        { kind: "canvas", resourceId: "canvas-one" },
        { kind: "wiki" },
        { kind: "wiki", resourceId: "page-one" },
        { kind: "knowledge_source" },
        { kind: "knowledge_source", resourceId: "source-one" },
      ],
      activeId: "wiki:page-one",
    });
    expect(parseStoredWorkPanelTabs(malformed)).toEqual({
      tabs: [
        { id: "canvas:canvas-one", kind: "canvas", resourceId: "canvas-one" },
        { id: "wiki:page-one", kind: "wiki", resourceId: "page-one" },
        { id: "source:source-one", kind: "knowledge_source", resourceId: "source-one" },
      ],
      activeId: "wiki:page-one",
    });
  });

  test("close and keyboard reorder preserve resource identity", () => {
    let state = openWorkPanelWikiPageTab(defaultWorkPanelTabs(), "page-a");
    state = openWorkPanelKnowledgeSourceTab(state, "source-a");
    const moved = moveWorkPanelTab(state, "wiki:page-a", 2);
    expect(moved.tabs.map((tab) => tab.id)).toEqual([
      "changes",
      "source:source-a",
      "wiki:page-a",
    ]);
    expect(moved.activeId).toBe("source:source-a");
    const closed = closeWorkPanelTab(moved, "source:source-a");
    expect(closed.activeId).toBe("wiki:page-a");
    expect(closed.tabs.some((tab) => tab.id === "source:source-a")).toBe(false);
  });
});
