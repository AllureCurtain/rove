// @vitest-environment jsdom
/**
 * The marker geometry is exercised against real DOM elements, but jsdom never
 * lays out, so `offsetTop`/`offsetHeight` read as 0. The tests stub them per
 * row, which is exactly the geometry contract the hook consumes — a browser
 * would supply the same numbers through layout.
 */
import { act, useEffect, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import {
  ACTIVE_MARKER_INSET_PX,
  activeMarkerGeometry,
  activeMarkerHeight,
  useActiveMarker,
} from "./active-marker";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

function stubGeometry(element: HTMLElement, top: number, height: number) {
  Object.defineProperty(element, "offsetTop", { configurable: true, value: top });
  Object.defineProperty(element, "offsetHeight", { configurable: true, value: height });
}

/** A list whose rows re-stub their geometry whenever the active key moves. */
function TestList({
  rows,
  activeKey,
  enabled = true,
  onReady,
}: {
  rows: readonly { key: string; top: number; height: number }[];
  activeKey: string | null;
  enabled?: boolean;
  onReady?: (api: { remeasure: () => void }) => void;
}) {
  const marker = useActiveMarker<HTMLDivElement>({ activeSelector: '[data-active="true"]', enabled });
  useEffect(() => {
    onReady?.({ remeasure: marker.remeasure });
  });
  return (
    <div ref={marker.containerRef} className="test-list">
      {rows.map((row) => (
        <div
          key={row.key}
          role="option"
          aria-selected={row.key === activeKey}
          data-active={row.key === activeKey ? "true" : undefined}
          ref={(element) => {
            if (element) {
              stubGeometry(element, row.top, row.height);
            }
          }}
        >
          {row.key}
        </div>
      ))}
      {marker.visible ? <div ref={marker.markerRef} className="active-marker" /> : null}
    </div>
  );
}

function markerElement(): HTMLElement | null {
  return container.querySelector(".active-marker");
}

describe("activeMarkerGeometry", () => {
  it("insets the bar inside the row's own span", () => {
    expect(activeMarkerGeometry(40, 28)).toEqual({
      top: 40 + ACTIVE_MARKER_INSET_PX,
      height: 28 - ACTIVE_MARKER_INSET_PX * 2,
    });
  });

  it("never collapses a short row to a zero-height bar", () => {
    expect(activeMarkerHeight(4)).toBe(2);
    expect(activeMarkerHeight(0)).toBe(2);
  });
});

describe("useActiveMarker", () => {
  const rows = [
    { key: "a", top: 4, height: 28 },
    { key: "b", top: 32, height: 28 },
    { key: "c", top: 60, height: 36 },
  ];

  it("positions the marker from the active row's offset geometry", async () => {
    await act(async () => {
      root.render(<TestList rows={rows} activeKey="b" />);
    });
    const marker = markerElement();
    expect(marker).not.toBeNull();
    expect(marker!.style.transform).toBe("translateY(36px)");
    expect(marker!.style.height).toBe("20px");
  });

  it("slides to the newly active row when the selection changes", async () => {
    function Harness() {
      const [active, setActive] = useState("a");
      useEffect(() => {
        const frame = requestAnimationFrame(() => setActive("c"));
        return () => cancelAnimationFrame(frame);
      }, []);
      return <TestList rows={rows} activeKey={active} />;
    }
    await act(async () => {
      root.render(<Harness />);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    const marker = markerElement();
    expect(marker!.style.transform).toBe("translateY(64px)");
    expect(marker!.style.height).toBe("28px");
  });

  it("renders no marker without an active row", async () => {
    await act(async () => {
      root.render(<TestList rows={rows} activeKey={null} />);
    });
    expect(markerElement()).toBeNull();
  });

  it("hides the marker when the active row leaves the list", async () => {
    function Harness() {
      const [active, setActive] = useState<string | null>("a");
      useEffect(() => {
        const frame = requestAnimationFrame(() => setActive(null));
        return () => cancelAnimationFrame(frame);
      }, []);
      return <TestList rows={rows} activeKey={active} />;
    }
    await act(async () => {
      root.render(<Harness />);
    });
    expect(markerElement()).not.toBeNull();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    expect(markerElement()).toBeNull();
  });

  it("re-measures when row content changes without an active-row change", async () => {
    function Harness() {
      const [shifted, setShifted] = useState(false);
      useEffect(() => {
        const frame = requestAnimationFrame(() => setShifted(true));
        return () => cancelAnimationFrame(frame);
      }, []);
      // An inserted row above the active one pushes it down; geometry follows.
      const current = shifted
        ? [{ key: "z", top: 4, height: 28 }, { key: "a", top: 32, height: 28 }, { key: "b", top: 60, height: 28 }]
        : [{ key: "a", top: 4, height: 28 }, { key: "b", top: 32, height: 28 }];
      return <TestList rows={current} activeKey="b" />;
    }
    await act(async () => {
      root.render(<Harness />);
    });
    expect(markerElement()!.style.transform).toBe("translateY(36px)");
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    expect(markerElement()!.style.transform).toBe("translateY(64px)");
  });

  it("stays hidden while disabled even with an active row", async () => {
    await act(async () => {
      root.render(<TestList rows={rows} activeKey="a" enabled={false} />);
    });
    expect(markerElement()).toBeNull();
  });

  it("remeasures on demand", async () => {
    let api: { remeasure: () => void } | null = null;
    await act(async () => {
      root.render(
        <TestList
          rows={rows}
          activeKey="a"
          onReady={(ready) => {
            api = ready;
          }}
        />,
      );
    });
    expect(markerElement()!.style.transform).toBe("translateY(8px)");
    // Geometry moved without React knowing (an external restyle); the explicit
    // re-measure catches up.
    const activeRow = container.querySelector<HTMLElement>('[data-active="true"]')!;
    stubGeometry(activeRow, 100, 40);
    await act(async () => {
      api!.remeasure();
    });
    expect(markerElement()!.style.transform).toBe("translateY(104px)");
    expect(markerElement()!.style.height).toBe("32px");
  });

  it("keeps one marker per container when two lists mount together", async () => {
    function TwoLists() {
      return (
        <>
          <TestList rows={rows} activeKey="a" />
          <TestList rows={rows} activeKey="c" />
        </>
      );
    }
    await act(async () => {
      root.render(<TwoLists />);
    });
    const markers = container.querySelectorAll(".active-marker");
    expect(markers).toHaveLength(2);
    expect((markers[0] as HTMLElement).style.transform).toBe("translateY(8px)");
    expect((markers[1] as HTMLElement).style.transform).toBe("translateY(64px)");
  });
});
