"use client";

import { useCallback, useLayoutEffect, useRef, useState, type RefObject } from "react";

/**
 * Sliding active-row accent marker (the open-vetta detail).
 *
 * A keyboard-driven option list (the composer trigger menu, the command
 * palette) marks its active row with `data-active`/`data-selected`, and the
 * stylesheet tints that row statically. The accent bar cannot be static: there
 * is exactly one bar per list instance — a single absolutely-positioned
 * element in the scroll container — and when the active row changes the bar
 * travels to the new row instead of appearing in place. The travel is manual
 * FLIP (no animation library): the marker's `transform: translateY()` and
 * `height` are measured from the active child's `offsetTop`/`offsetHeight`
 * against the container, and the stylesheet owns a transform+height transition
 * so two consecutive measurements interpolate.
 *
 * Measuring through `offsetTop` (rather than `getBoundingClientRect`) makes
 * the position scroll-stable: an offsetParent chain stops at the positioned
 * container itself, so scrolling the list moves rows and marker together and
 * no re-measure is needed. Re-measure happens only when geometry can change:
 * a different active row, content added or removed (MutationObserver), the
 * container resizing (ResizeObserver), or an explicit `remeasure()` for layout
 * shifts the observers cannot see.
 *
 * Reduced motion needs no branch here: the global `prefers-reduced-motion`
 * wildcard already collapses every transition duration, so the same write
 * lands as a jump instead of a slide.
 */

/** Vertical whitespace above and below the bar inside its row. */
export const ACTIVE_MARKER_INSET_PX = 4;

/**
 * Height of the marker for a row of `rowHeight`, honoring the inset. Rows
 * shorter than twice the inset keep at least a sliver of bar rather than
 * collapsing to nothing — a zero-height marker reads as "no selection", which
 * is the hidden state, not a small row.
 */
export function activeMarkerHeight(rowHeight: number): number {
  return Math.max(rowHeight - ACTIVE_MARKER_INSET_PX * 2, 2);
}

export interface ActiveMarkerGeometry {
  /** Vertical offset of the bar's top edge from the container's padding edge. */
  top: number;
  /** Bar height in pixels. */
  height: number;
}

/**
 * Pure geometry: where the bar sits for a row at `rowOffsetTop` of
 * `rowOffsetHeight`. The caller passes measured values, so tests can drive it
 * without layout.
 */
export function activeMarkerGeometry(
  rowOffsetTop: number,
  rowOffsetHeight: number,
): ActiveMarkerGeometry {
  return {
    top: rowOffsetTop + ACTIVE_MARKER_INSET_PX,
    height: activeMarkerHeight(rowOffsetHeight),
  };
}

export interface UseActiveMarkerOptions {
  /**
   * Selector matching the active row inside the container
   * (e.g. `'[data-active="true"]'` or `'[data-selected="true"]'`).
   */
  activeSelector: string;
  /**
   * Set false to park the marker entirely: the hook hides it and stops
   * measuring (a list rendered but inert, e.g. behind a disabled flag).
   */
  enabled?: boolean;
}

export interface UseActiveMarkerResult<T extends HTMLElement> {
  /**
   * Ref to attach to the list's scroll container. The container must be
   * positioned (the stylesheet owns `position: relative`) so the absolutely
   * positioned marker measures against it. The element type is the caller's —
   * the composer menu is a `<ul>`, the palette a `<div>` — and the hook is
   * generic over it so JSX ref assignment stays strict.
   */
  containerRef: RefObject<T | null>;
  /**
   * Ref to attach to the single marker element rendered inside the container.
   * A callback ref rather than an object ref: a callback accepting
   * `HTMLElement` is valid on every host element (`<li>` in the composer menu,
   * `<div>` in the palette), where invariant object refs would need one type
   * parameter per call site.
   */
  markerRef: (element: HTMLElement | null) => void;
  /**
   * Whether the marker element renders at all. `false` with no active row or
   * while disabled, so the bar never sits stranded at the top of the list.
   */
  visible: boolean;
  /** Force a re-measure, for geometry shifts no observer can see. */
  remeasure: () => void;
}

/**
 * Position one accent-bar element against the active row of a list.
 *
 * The geometry lives entirely on the element (writes to `style.transform` and
 * `style.height`), never in React state, so a fast key repeat sliding down ten
 * rows costs ten compositor-light style writes and zero re-renders. `visible`
 * is the only state: mounting and unmounting the marker element is the one
 * thing only React can do.
 */
export function useActiveMarker<T extends HTMLElement = HTMLElement>({
  activeSelector,
  enabled = true,
}: UseActiveMarkerOptions): UseActiveMarkerResult<T> {
  const containerRef = useRef<T | null>(null);
  const markerElementRef = useRef<HTMLElement | null>(null);
  // The element instance the bar's position was first written to. A fresh
  // marker (mount, or remount after the list closed) must adopt its first
  // position without animating: Chromium starts a transition even when the
  // write lands in the same commit as the mount, so the first write goes in
  // with the transition explicitly suppressed and the flag resets with the
  // element.
  const positionedElementRef = useRef<HTMLElement | null>(null);
  const [visible, setVisible] = useState(false);
  // Observer plumbing is keyed to the container element, not the render: a
  // composer re-renders per keystroke, and re-subscribing a MutationObserver
  // per keystroke is churn the measurement itself does not need.
  const observedRef = useRef<{
    container: HTMLElement;
    mutations: MutationObserver;
    resize: ResizeObserver | null;
  } | null>(null);

  const measure = useCallback(() => {
    const container = containerRef.current;
    if (!container) {
      return;
    }
    const active = container.querySelector<HTMLElement>(activeSelector);
    if (!active) {
      // Hiding is a state change: the element must leave the tree, or it
      // would linger wherever the last row put it.
      setVisible((current) => (current ? false : current));
      return;
    }
    setVisible((current) => (current ? current : true));
    const marker = markerElementRef.current;
    if (!marker) {
      // First pass after the active row appears: the marker element mounts
      // with the visible-state commit, and that render's layout effect
      // positions it before paint.
      return;
    }
    const geometry = activeMarkerGeometry(active.offsetTop, active.offsetHeight);
    const firstWrite = positionedElementRef.current !== marker;
    if (firstWrite) {
      // No travel to the first position: the bar simply is where the active
      // row is. The transition is suppressed for exactly this write — the
      // synchronous style flush (the `offsetHeight` read) commits it before
      // the transition is re-armed, so no interpolation can start from the
      // element's unpositioned state.
      marker.style.transition = "none";
    }
    marker.style.transform = `translateY(${geometry.top}px)`;
    marker.style.height = `${geometry.height}px`;
    if (firstWrite) {
      void marker.offsetHeight;
      marker.style.transition = "";
      positionedElementRef.current = marker;
    }
  }, [activeSelector]);

  // Observers are registered once per container element and fire long after
  // the render that attached them, so they call through a ref that always
  // holds the latest measure — never a stale closure over an old selector.
  const latestMeasureRef = useRef(measure);
  useLayoutEffect(() => {
    latestMeasureRef.current = measure;
  });
  const observe = useCallback(() => latestMeasureRef.current(), []);

  useLayoutEffect(() => {
    const container = containerRef.current;
    if (!container || !enabled) {
      observedRef.current?.mutations.disconnect();
      observedRef.current?.resize?.disconnect();
      observedRef.current = null;
      setVisible((current) => (current ? false : current));
      return;
    }

    if (observedRef.current?.container !== container) {
      observedRef.current?.mutations.disconnect();
      observedRef.current?.resize?.disconnect();
      // Content changes shift every row below the edit even when the active
      // row keeps its identity — a filtered query removing rows above the
      // active one moves it closer to the top.
      const mutations = new MutationObserver(observe);
      mutations.observe(container, { childList: true, subtree: true });
      // A resized container (window, panel, palette height clamp) re-wraps rows.
      const resize =
        typeof ResizeObserver !== "undefined" ? new ResizeObserver(observe) : null;
      resize?.observe(container);
      observedRef.current = { container, mutations, resize };
    }

    // Every render re-measures: the active row and the item list are both
    // render outputs, so a render is the exact moment geometry may have moved.
    // The observers cover what renders cannot see.
    measure();
    // Scrolling moves rows and marker together inside the same container, so
    // the bar needs no correction for it. What scroll can change is which rows
    // exist (virtualization); none of these lists window their rows today, so
    // no scroll listener is installed — adding one for a static list would be
    // a per-frame measurement tax.
  });

  // The observers die with the component, not with a render.
  useLayoutEffect(
    () => () => {
      observedRef.current?.mutations.disconnect();
      observedRef.current?.resize?.disconnect();
      observedRef.current = null;
    },
    [],
  );

  // A stable callback ref: a fresh closure per render would make React detach
  // and re-attach the ref on every commit.
  const markerRef = useCallback((element: HTMLElement | null) => {
    markerElementRef.current = element;
  }, []);

  return {
    containerRef,
    markerRef,
    visible,
    remeasure: measure,
  };
}
