"use client";
import type { ApprovalRuleChoice } from "../lib/rove-types";

import {
  CheckIcon,
  ArrowDownIcon,
  ChevronDownIcon,
  CodeIcon,
  CopyIcon,
  Cross2Icon,
  FileIcon,
  FilePlusIcon,
  LockClosedIcon,
  Pencil1Icon,
  RotateCounterClockwiseIcon,
} from "@radix-ui/react-icons";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";

import type {
  ChatMessage,
  SubagentView,
  ToolCallView,
  TranscriptInputView,
  TranscriptRunGroup,
} from "../lib/rove-state";
import { useCopy } from "../copy/CopyProvider";
import { SubagentTopology } from "./subagent-topology";
import { ThinkingRegion } from "./thinking-region";
import { TokenDetailPopover } from "./TokenDetailPopover";
import { RuntimeResult } from "./RuntimeResult";
import { ToolCard, formatValue } from "./tool-card";
import { RichText } from "../product-v2/RichText";
import type {
  ProductMessage,
  ProductMessageAttachmentRef,
} from "../product/product-api-types";
import {
  attachmentsByRunId,
  availabilityCopyKey,
  formatAttachmentBytes,
  isRasterContentType,
} from "./composer-files";
import { ConversationMinimap } from "./ConversationMinimap";
import { TurnChangeCard } from "./TurnChangeCard";
import {
  AnnotationMarker,
  AnnotationNoteForm,
  SelectionAnnotateButton,
} from "./AnnotationLayer";
import {
  annotationsByEntryId,
  selectionForAnnotation,
  type QuoteAnnotation,
  type QuoteSelection,
} from "./annotations";
import { ReadingWidthHandles } from "./ReadingWidthHandles";
import { buildConversationMinimapMarkers } from "./conversation-minimap";
import type { FileReference } from "./file-ref";
import { buildToolPresentation } from "./tool-presentation";
import {
  formatReceiptDuration,
  formatReceiptTokens,
  runGroupOutcome,
} from "./turn-outcome";
import {
  activityWantsOpen,
  buildTranscriptEntries,
  type TranscriptEntry,
} from "./transcript-entries";
import {
  initialDisclosure,
  reduceDisclosure,
  type DisclosureState,
} from "./disclosure";
import {
  INITIAL_MOUNTED,
  MOUNT_STEP,
  NO_OLDER_HISTORY,
  hiddenMountedCount,
  initialTranscriptWindow,
  mountedRunRange,
  mountsRun,
  olderHistoryControl,
  reduceTranscriptWindow,
  type OlderHistoryState,
} from "./transcript-window";
import { anchoredScrollDelta } from "./transcript-scroll";
import { useFollowScroll } from "./use-follow-scroll";
import {
  activityTiming,
  elapsedSeconds,
  inputArrivalKey,
  toolArrivalKey,
  toolArrivals,
} from "./tool-timing";
import {
  captureActiveSessionView,
  registerSessionViewCapture,
  restoreSessionView,
  sessionViewSnapshots,
  transcriptFingerprint,
} from "./session-view-snapshot";
import {
  describeTranscriptPartialReason,
  type TranscriptRestoreState,
} from "../state/transcript-projection";

/** Sub-pixel slack before the transcript counts as scrolling. */
const TRANSCRIPT_OVERFLOW_SLACK_PX = 4;

/**
 * Restoring a viewport waits for the content it was measured against to be laid
 * out — select, then paint — and keeps re-writing until the position sticks:
 * a write into a still-collapsing scroller is silently clamped, which would
 * leave the reader at the top of the transcript.
 */
const SESSION_VIEW_RESTORE_TIMEOUT_MS = 400;

/**
 * Longest window in which a settled-anchor correction may keep converging:
 * rows just outside the viewport render at real height over the next frames,
 * and each of those renders is a residual the anchor has to absorb.
 */
const ANCHOR_SETTLE_MS = 300;

export function Transcript({
  timeline,
  messages = [],
  sessionId = null,
  busy = false,
  restoreState,
  olderHistory = NO_OLDER_HISTORY,
  subagents = [],
  onLoadOlderHistory,
  onRetryRestore,
  onStartNewSession,
  onRetryMessage,
  onEditMessage,
  onForkSession,
  forkAvailable = false,
  locateRequest = null,
  loadAttachment,
  onOpenFile,
  onStopSubagent,
  onRevertMutation,
  annotations = [],
  annotationBusy = false,
  onCreateAnnotation,
  onSendAnnotationAsQuestion,
  onDeleteAnnotation,
}: {
  timeline: TranscriptRunGroup[];
  messages?: ProductMessage[];
  /**
   * §5.1: the session this pane belongs to. The pane keeps its own identity so
   * its view snapshot lands under its own key even when it is not the pane the
   * data layer is currently restoring.
   */
  sessionId?: string | null;
  /** The current session's run controls the per-turn receipt. */
  busy?: boolean;
  restoreState: TranscriptRestoreState;
  /** Server cursor pages that have not been fetched yet. */
  olderHistory?: OlderHistoryState;
  /**
   * Delegated child runs of the visible session (issue #31): a `task` tool
   * card draws its fan-out topology from these. Absent, `task` rows render as
   * ordinary tool cards.
   */
  subagents?: SubagentView[];
  onLoadOlderHistory?: () => void | Promise<void>;
  onRetryRestore: () => void;
  onStartNewSession: () => void;
  /** Resend the prompt of the last turn as a new message (no truncation). */
  onRetryMessage?: (content: string) => void;
  /** Load the last user message into the composer (edit-resend, degraded). */
  onEditMessage?: (content: string) => void;
  /** Session-level fork surfaced from message actions. */
  onForkSession?: () => void;
  forkAvailable?: boolean;
  /**
   * R7: reveal one message on request — the transcript half of a search hit.
   * `requestId` makes a repeated reveal of the same message a new request instead
   * of a no-op.
   */
  locateRequest?: { messageId: string; requestId: number } | null;
  /**
   * R8: loads one attachment's bytes through the authenticated transport,
   * already bound to the session by the shell. Absent hides every attachment
   * row, which is what a shell without attachment support wants.
   */
  loadAttachment?: (attachmentId: string) => Promise<Blob>;
  /**
   * A workspace file reference in a tool card opens in the work panel's file
   * viewer (issue #27). Absent, the same text renders as plain code — a shell
   * without a panel loses the affordance, never the text.
   */
  onOpenFile?: (reference: FileReference) => void;
  /**
   * Stop one delegated child under a parent `task` call id (issue #31). The
   * topology card surfaces it on each running row; absent, the rows stay
   * read-only.
   */
  onStopSubagent?: (parentCallId: string) => void | Promise<unknown>;
  /**
   * Revert a file mutation shown on a change card (issue #29). When present the
   * card offers the action; absent, it shows rollback as unavailable.
   */
  onRevertMutation?: (path: string) => Promise<unknown>;
  /**
   * U10: the session's quote annotations, anchored by `entry_id`. Absent keeps
   * the transcript exactly as it was — no markers, no selection affordance.
   */
  annotations?: readonly QuoteAnnotation[];
  annotationBusy?: boolean;
  /** Persist a note on the captured selection. Absent hides the affordance. */
  onCreateAnnotation?: (selection: QuoteSelection, note: string) => Promise<unknown>;
  /** Fill the composer draft with `> ` quote lines + the note. Never sends. */
  onSendAnnotationAsQuestion?: (annotation: QuoteAnnotation) => void;
  onDeleteAnnotation?: (annotation: QuoteAnnotation) => void;
}) {
  const { t } = useCopy();
  /**
   * R8: attachment references live on the durable message, not on the run, so
   * the ledger page the transcript already holds is the source. Keying by run
   * id is what lets a run group's user turn show what that turn carried; no
   * second event was added for it (the API deliberately added none).
   */
  const attachmentsByRun = useMemo(() => attachmentsByRunId(messages), [messages]);
  // Two layers stay apart: how many runs the projection holds versus how many
  // the reader has revealed. Growing mounts in-memory runs first; only a drained
  // reveal budget proposes a server page, and only while the server publishes a
  // cursor. The DOM itself holds at most one window of the revealed runs.
  const [transcriptWindow, setTranscriptWindow] = useState(() =>
    initialTranscriptWindow(timeline.length),
  );
  useEffect(() => {
    setTranscriptWindow((current) => {
      if (timeline.length < current.loaded) {
        // A session switch replaced the timeline: start the window fresh.
        return initialTranscriptWindow(timeline.length);
      }
      if (timeline.length === current.loaded) {
        return current;
      }
      const grown = reduceTranscriptWindow(current, {
        type: "loaded",
        count: timeline.length - current.loaded,
      });
      // Content arriving on a fresh or restored transcript opens at least the
      // initial slice, and a live tail run is inside the window whenever follow
      // holds the reveal budget at or below the cap (see the `tail` effect
      // below). Growing beyond the initial slice stays a user action.
      return {
        ...grown,
        mounted: Math.max(grown.mounted, Math.min(INITIAL_MOUNTED, timeline.length)),
      };
    });
  }, [timeline.length]);
  const visibleTimeline = useMemo(() => {
    const range = mountedRunRange(transcriptWindow, timeline.length);
    return timeline.slice(range.start, range.end);
  }, [timeline, transcriptWindow.mounted]);
  // Disclosure state lives here rather than inside the cards: windowing or a
  // session switch can unmount a group, and the reader's takeover must survive
  // that until the entry's identity is gone.
  const [disclosure, setDisclosure] = useState<Map<string, DisclosureState>>(
    () => new Map(),
  );
  const visibleEntries = useMemo(
    () =>
      visibleTimeline.map((group) => ({
        group,
        entries: buildTranscriptEntries(group.items),
      })),
    [visibleTimeline],
  );
  // Runs the DOM is not holding: the loaded runs the reader has not revealed
  // yet, plus whatever the bounded window released from the newest end. The
  // minimap reports it as "there is more above", which is true of both.
  const hiddenRunCount = Math.max(0, timeline.length - visibleTimeline.length);
  // How many runs one growth step reveals, which is not the same number as
  // `hiddenRunCount` once the window is releasing runs from the newest end.
  const unrevealedRunCount = hiddenMountedCount(transcriptWindow);
  const olderControl = olderHistoryControl(transcriptWindow, olderHistory);
  // The loaded run count raised by the last server page. It lets the prepend
  // correction below tell that page's arrival from unrelated growth.
  const olderHistoryRunsRef = useRef<number | null>(null);
  // Which answer gets retry, and which turn gets edit: only the final answer
  // and the final user turn offer the actions (degraded edit-resend).
  const lastActionable = useMemo(() => {
    let answerId: string | null = null;
    let retryContent: string | null = null;
    let turnId: string | null = null;
    let turnContent: string | null = null;
    for (const { entries } of visibleEntries) {
      for (const entry of entries) {
        if (entry.kind === "turn") {
          turnId = entry.id;
          turnContent = entry.message.content;
        } else if (entry.kind === "answer") {
          answerId = entry.id;
          retryContent = turnContent;
        }
      }
    }
    return { answerId, retryContent, turnId };
  }, [visibleEntries]);
  const itemCount = visibleTimeline.reduce((total, group) => total + group.items.length, 0);
  // One marker per rendered turn: jumping is only offered to what is on screen.
  const minimapMarkers = useMemo(
    () =>
      buildConversationMinimapMarkers(
        visibleTimeline.flatMap((group) =>
          group.items.flatMap((item) =>
            item.kind === "message"
              ? [
                  {
                    id: item.message.id,
                    role: item.message.role,
                    content: item.message.content,
                  },
                ]
              : [],
          ),
        ),
      ),
    [visibleTimeline],
  );
  // U10: annotations keyed by the entry they quote. The map is derived rather
  // than stored so a new list from the server re-anchors without a second pass.
  const annotationsByEntry = useMemo(
    () => annotationsByEntryId(annotations),
    [annotations],
  );
  // The selection the floating "Annotate" affordance currently covers. `rect`
  // is the DOM position the button and note form anchor to; it is captured at
  // mouseup time so a re-render while the note form is open never repositions
  // the form mid-edit.
  const [annotationSelection, setAnnotationSelection] = useState<{
    selection: QuoteSelection;
    rect: DOMRect;
  } | null>(null);
  // The note form opens on the same captured rect the affordance used.
  const [noteFormOpen, setNoteFormOpen] = useState(false);
  const {
    scrollRef: transcriptRef,
    showJump,
    handleScroll,
    jumpToLatest,
    pinToLatest,
    followNow,
    recordScrollPosition,
    jumpToMarker,
    readFollowState,
    restoreFollowState,
    settleRestoredFollow,
    lastGestureAt,
  } = useFollowScroll();
  // Follow means the newest run, and the bounded window can be holding older
  // history instead: once the reader engages follow again — the "return to
  // latest" control, or scrolling back down to the bottom of the window — the
  // window has to include the tail again, or there would be nothing to follow
  // and nothing for a new run to arrive into. `showJump` is false exactly while
  // follow is pinned, and `tail` is a no-op whenever the window already ends at
  // the tail, so this costs nothing on a short transcript.
  useEffect(() => {
    if (showJump) {
      return;
    }
    setTranscriptWindow((current) =>
      reduceTranscriptWindow(current, { type: "tail" }),
    );
  }, [showJump]);
  // R7: reveal a message a search hit named. A reveal is only possible for a run
  // that is on the DOM, so a target that is not on screen re-anchors the window
  // first and the jump happens on the run after that; a target outside the
  // projected runs is left alone, and the overlay keeps reporting what the host
  // could resolve.
  const handledLocateRef = useRef<number | null>(null);
  useLayoutEffect(() => {
    if (locateRequest === null) {
      return;
    }
    if (handledLocateRef.current === locateRequest.requestId) {
      return;
    }
    const index = timeline.findIndex((group) =>
      group.items.some(
        (item) =>
          item.kind === "message" && item.message.id === locateRequest.messageId,
      ),
    );
    if (index === -1) {
      return;
    }
    const needed = timeline.length - index;
    // Not "is it revealed": a run the reader has walked past can be inside the
    // revealed range and still released from the newest end of the window.
    if (!mountsRun(transcriptWindow, needed)) {
      setTranscriptWindow((current) =>
        reduceTranscriptWindow(current, { type: "mount", count: needed }),
      );
      return;
    }
    handledLocateRef.current = locateRequest.requestId;
    jumpToMarker(locateRequest.messageId);
  }, [jumpToMarker, locateRequest, timeline, transcriptWindow.mounted]);
  // The session whose data this transcript currently holds. A pane with no
  // restore in flight still knows its own session, so its retained view is
  // captured and reinstated under the right key.
  const viewSessionId =
    restoreState.status === "idle" ? sessionId : restoreState.sessionId;
  // U10: a text selection inside the transcript can become an annotation. The
  // affordance is only meaningful while a create path exists, and it must track
  // the *selection ending inside one entry* — the selection API reports the
  // live range, so the capture happens on mouseup inside the scroller and on
  // the selection settling, never eagerly mid-drag.
  useEffect(() => {
    if (!onCreateAnnotation) {
      return;
    }
    const transcript = transcriptRef.current;
    if (!transcript) {
      return;
    }
    let cancelled = false;
    const capture = () => {
      if (cancelled) {
        return;
      }
      const selection = selectionForAnnotation(window.getSelection());
      if (!selection) {
        setAnnotationSelection(null);
        return;
      }
      const range = window.getSelection()!.getRangeAt(0);
      setAnnotationSelection({ selection, rect: range.getBoundingClientRect() });
      setNoteFormOpen(false);
    };
    // `selectionchange` on document fires through the whole drag, so the
    // capture is deferred to pointer-up; keyboard selection settles without a
    // pointer event, which `keyup` covers for the common Shift+arrows path.
    const onPointerUp = () => {
      // The selection object is already final at pointerup inside the
      // transcript; deferring one task lets a click-outside collapse it first.
      window.setTimeout(capture, 0);
    };
    const onKeyUp = (event: KeyboardEvent) => {
      if (event.key === "Shift" || event.key.startsWith("Arrow")) {
        capture();
      }
    };
    transcript.addEventListener("pointerup", onPointerUp);
    transcript.addEventListener("keyup", onKeyUp);
    return () => {
      cancelled = true;
      transcript.removeEventListener("pointerup", onPointerUp);
      transcript.removeEventListener("keyup", onKeyUp);
    };
  }, [onCreateAnnotation, transcriptRef]);
  const currentViewSessionRef = useRef(viewSessionId);
  currentViewSessionRef.current = viewSessionId;
  const timelineFingerprint = useMemo(() => transcriptFingerprint(timeline), [timeline]);
  const fingerprintRef = useRef(timelineFingerprint);
  fingerprintRef.current = timelineFingerprint;
  // The data layer captures right before it resets the transcript, because only
  // it knows a session is about to be replaced. The reader's view is read
  // through a ref so the registered callback never closes over a stale render.
  const captureViewRef = useRef<() => void>(() => {});
  captureViewRef.current = () => {
    // Only a session that actually rendered something has a view worth keeping,
    // and a reset timeline is what a capture after the switch would see.
    if (viewSessionId === null || timeline.length === 0) {
      return;
    }
    const follow = readFollowState();
    sessionViewSnapshots.record(
      viewSessionId,
      {
        scrollTop: follow.scrollTop,
        followPinned: follow.pinned,
        window: transcriptWindow,
        disclosure,
      },
      timelineFingerprint,
    );
  };
  useEffect(
    () => registerSessionViewCapture(() => captureViewRef.current()),
    [],
  );
  // The pending older-history correction: an element anchor, not a height
  // baseline, because prepended rows only report their intrinsic estimate
  // while they are off-screen.
  const historyAnchorRef = useRef<{
    element: HTMLElement;
    offset: number;
    armedAt: number;
  } | null>(null);
  const anchorRef = useRef<{
    element: HTMLElement;
    offset: number;
    armedAt: number;
  } | null>(null);
  const holdAnchor = useCallback(
    (element: HTMLElement) => {
      const transcript = transcriptRef.current;
      // While pinned to the latest turn a height change should land at the new
      // bottom; anchoring would fight the follow state machine.
      if (!transcript || !showJump) {
        return;
      }
      anchorRef.current = {
        element,
        offset: element.getBoundingClientRect().top - transcript.getBoundingClientRect().top,
        armedAt: performance.now(),
      };
    },
    [showJump, transcriptRef],
  );
  const toggleActivity = useCallback(
    (activityId: string, head: HTMLElement, open: boolean) => {
      holdAnchor(head);
      setDisclosure((current) => {
        const state = current.get(activityId) ?? initialDisclosure(open);
        const map = new Map(current);
        map.set(activityId, reduceDisclosure(state, { type: "user", open: !open }));
        return map;
      });
    },
    [holdAnchor],
  );
  // Adopt new activity ids from the run state and drop ids that vanished with
  // a replaced run. Automatic updates stop once the reader took over.
  useEffect(() => {
    const liveIds = new Set<string>();
    for (const { entries } of visibleEntries) {
      for (const entry of entries) {
        if (entry.kind === "activity") {
          liveIds.add(entry.id);
        }
      }
    }
    setDisclosure((current) => {
      let next: Map<string, DisclosureState> | null = null;
      for (const id of current.keys()) {
        if (!liveIds.has(id)) {
          next = next ?? new Map(current);
          next.delete(id);
        }
      }
      for (const { entries } of visibleEntries) {
        for (const entry of entries) {
          if (entry.kind !== "activity") {
            continue;
          }
          const wantOpen = activityWantsOpen(entry);
          const state = (next ?? current).get(entry.id);
          if (!state) {
            next = next ?? new Map(current);
            next.set(entry.id, initialDisclosure(wantOpen));
            continue;
          }
          const reduced = reduceDisclosure(state, { type: "auto", wantOpen });
          // reduceDisclosure always allocates a fresh state for auto events;
          // compare by value or the effect feeds itself forever.
          if (
            reduced.open !== state.open ||
            reduced.userControlled !== state.userControlled
          ) {
            next = next ?? new Map(current);
            next.set(entry.id, reduced);
          }
        }
      }
      return next ?? current;
    });
  }, [visibleEntries]);
  const [transcriptOverflows, setTranscriptOverflows] = useState(false);
  // A growth step reveals older runs above the reader and releases the newest
  // ones below, so `scrollHeight` cannot measure it: its delta is what arrived
  // above minus what left below, and only what arrived above moves the reader.
  // The run at the top of the viewport survives the step, and it is measured.
  const mountedAnchorRef = useRef<{
    element: HTMLElement;
    offset: number;
    armedAt: number;
  } | null>(null);
  const settleFrameRef = useRef(0);
  const armSettleAnchor = useCallback(
    (anchor: { element: HTMLElement; offset: number; armedAt: number }) => {
      cancelAnimationFrame(settleFrameRef.current);
      const until = performance.now() + ANCHOR_SETTLE_MS;
      const settle = () => {
        settleFrameRef.current = 0;
        const transcript = transcriptRef.current;
        if (
          !transcript ||
          !anchor.element.isConnected ||
          lastGestureAt() > anchor.armedAt
        ) {
          return;
        }
        // Rows can change above and below the anchor without changing the
        // content box's total height, so ResizeObserver alone misses drift.
        const delta = anchoredScrollDelta({
          anchorTop: anchor.element.getBoundingClientRect().top,
          scrollerTop: transcript.getBoundingClientRect().top,
          anchorOffset: anchor.offset,
        });
        if (Math.abs(delta) > 1) {
          transcript.scrollTo({ top: transcript.scrollTop + delta, behavior: "instant" });
          recordScrollPosition(transcript.scrollTop);
        }
        // A busy frame may arrive after the deadline. Apply its final
        // correction before ending convergence; user gestures still win.
        if (performance.now() < until) {
          settleFrameRef.current = requestAnimationFrame(settle);
        }
      };
      settleFrameRef.current = requestAnimationFrame(settle);
    },
    [lastGestureAt, recordScrollPosition, transcriptRef],
  );
  useEffect(() => () => cancelAnimationFrame(settleFrameRef.current), [viewSessionId]);
  /**
   * An element anchor: the topmost rendered run and its offset from the
   * viewport top. Positions are laid-out values, so the correction stays
   * honest while `content-visibility:auto` lets off-screen rows report their
   * intrinsic estimate — a `scrollHeight` delta would carry that error.
   */
  const captureTopRunAnchor = useCallback(() => {
    const transcript = transcriptRef.current;
    if (!transcript) {
      return null;
    }
    const top = transcript.getBoundingClientRect().top;
    const run = [
      ...transcript.querySelectorAll<HTMLElement>("[data-run-ordinal]"),
    ].find((section) => section.getBoundingClientRect().top >= top);
    return run
      ? {
          element: run,
          offset: run.getBoundingClientRect().top - top,
          // A real scroll gesture after this moment is the reader taking over;
          // a pending correction must not fight it.
          armedAt: performance.now(),
        }
      : null;
  }, [transcriptRef]);
  const anchorTopRenderedRun = useCallback(() => {
    const anchor = captureTopRunAnchor();
    if (anchor) {
      mountedAnchorRef.current = anchor;
    }
  }, [captureTopRunAnchor]);
  // Correcting after the commit rather than from the ResizeObserver: a step that
  // reveals as much as it releases can leave the content height unchanged, and
  // the observer would never fire for it.
  useLayoutEffect(() => {
    const anchor = mountedAnchorRef.current;
    if (anchor === null) {
      return;
    }
    mountedAnchorRef.current = null;
    const transcript = transcriptRef.current;
    if (
      !transcript ||
      !anchor.element.isConnected ||
      lastGestureAt() > anchor.armedAt
    ) {
      return;
    }
    const delta = anchoredScrollDelta({
      anchorTop: anchor.element.getBoundingClientRect().top,
      scrollerTop: transcript.getBoundingClientRect().top,
      anchorOffset: anchor.offset,
    });
    if (delta !== 0) {
      transcript.scrollTo({
        top: transcript.scrollTop + delta,
        behavior: "instant",
      });
      recordScrollPosition(transcript.scrollTop);
    }
    armSettleAnchor(anchor);
  }, [
    armSettleAnchor,
    lastGestureAt,
    recordScrollPosition,
    transcriptRef,
    transcriptWindow.mounted,
  ]);

  useEffect(() => {
    const transcript = transcriptRef.current;
    if (!transcript) {
      return;
    }
    const observer = new ResizeObserver(() => {
      if (anchorRef.current !== null) {
        // A disclosure toggle changed the height: keep the toggled title at
        // the viewport offset it had, so the reader does not drift.
        const anchor = anchorRef.current;
        anchorRef.current = null;
        if (
          anchor.element.isConnected &&
          lastGestureAt() <= anchor.armedAt
        ) {
          const delta =
            anchor.element.getBoundingClientRect().top -
            transcript.getBoundingClientRect().top -
            anchor.offset;
          transcript.scrollTo({
            top: transcript.scrollTop + delta,
            behavior: "instant",
          });
          recordScrollPosition(transcript.scrollTop);
          return;
        }
      }
      // The minimap only earns its lane once the transcript actually scrolls.
      // React bails out when the boolean is unchanged, so repeated observer
      // callbacks at a settled size cost nothing.
      setTranscriptOverflows(
        transcript.scrollHeight - transcript.clientHeight > TRANSCRIPT_OVERFLOW_SLACK_PX,
      );
      // Re-pin from the observer callback itself: a frame scheduled from here
      // paints one unpinned frame before the follow lands.
      followNow();
    });
    const content = transcript.firstElementChild ?? transcript;
    observer.observe(content);
    // Observe the scroller as well as its content. A taller composer (or a new
    // queued-message row) shrinks the viewport by tens of pixels without
    // touching the content box, which leaves the pinned position short of the
    // bottom — measured 22px at 1280x800 — until something else re-pins.
    observer.observe(transcript);
    followNow();
    return () => observer.disconnect();
  }, [followNow, recordScrollPosition, transcriptRef]);

  useEffect(() => {
    // A session switch starts at its newest turn — unless the reader's own view
    // of that session is about to be reinstated by the snapshot effect below.
    if (viewSessionId !== null && sessionViewSnapshots.peek(viewSessionId)) {
      return;
    }
    pinToLatest();
  }, [pinToLatest, viewSessionId]);

  // Reinstating a per-session view happens once the restored data is in place.
  // A snapshot is consumed at most once, and the session is re-checked when the
  // position is finally written, so a capture can never land in the session that
  // replaced it.
  useEffect(() => {
    if (
      restoreState.status === "idle" ||
      restoreState.status === "loading" ||
      restoreState.status === "error"
    ) {
      return;
    }
    const sessionId = restoreState.sessionId;
    const snapshot = sessionViewSnapshots.take(sessionId);
    if (!snapshot) {
      return;
    }
    const restored = restoreSessionView(snapshot, fingerprintRef.current);
    setDisclosure(restored.disclosure);
    if (restored.stale || restored.window === null || restored.scrollTop === null) {
      // The session advanced while it was in the background: its newest turn is
      // the only honest place to land.
      pinToLatest();
      return;
    }
    setTranscriptWindow(restored.window);
    restoreFollowState({
      pinned: restored.followPinned,
      scrollTop: restored.scrollTop,
    });
    const targetTop = restored.scrollTop;
    const startedAt = performance.now();
    let firstFrame = 0;
    let frame = 0;
    const settle = () => {
      const element = transcriptRef.current;
      if (!element || currentViewSessionRef.current !== sessionId) {
        return;
      }
      // `scrollTop =` is animated while the stylesheet asks for smooth scrolling,
      // so the restored position has to be a move rather than a journey.
      element.scrollTo({ top: targetTop, behavior: "instant" });
      // A write that did not land was clamped: the content it was measured
      // against is still arriving. Keep asking until it sticks or the ceiling
      // passes, so the reader's position wins over a late layout.
      const landed = Math.abs(element.scrollTop - targetTop) <= 1;
      if (!landed && performance.now() - startedAt < SESSION_VIEW_RESTORE_TIMEOUT_MS) {
        frame = requestAnimationFrame(settle);
        return;
      }
      settleRestoredFollow();
    };
    // Select-then-paint: the content has to be laid out before a position inside
    // it means anything, and writing into a collapsing scroller is clamped.
    firstFrame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(settle);
    });
    return () => {
      cancelAnimationFrame(firstFrame);
      cancelAnimationFrame(frame);
    };
  }, [
    pinToLatest,
    restoreFollowState,
    restoreState.status,
    settleRestoredFollow,
    transcriptRef,
    viewSessionId,
  ]);

  useLayoutEffect(() => {
    const pendingRuns = olderHistoryRunsRef.current;
    if (pendingRuns === null || timeline.length <= pendingRuns) {
      return;
    }
    // The older page landed. A cursor page never changes the rendered run set —
    // the window is anchored from the tail — but the control row above the
    // reader does change, so correct before paint with the same element anchor
    // the mount-growth path uses, then keep correcting through layout settling.
    olderHistoryRunsRef.current = null;
    const transcript = transcriptRef.current;
    const anchor = historyAnchorRef.current;
    historyAnchorRef.current = null;
    if (
      !transcript ||
      !anchor ||
      !anchor.element.isConnected ||
      lastGestureAt() > anchor.armedAt
    ) {
      return;
    }
    const delta =
      anchor.element.getBoundingClientRect().top -
      transcript.getBoundingClientRect().top -
      anchor.offset;
    if (delta !== 0) {
      transcript.scrollTo({
        top: transcript.scrollTop + delta,
        behavior: "instant",
      });
      recordScrollPosition(transcript.scrollTop);
    }
    armSettleAnchor(anchor);
  }, [armSettleAnchor, lastGestureAt, recordScrollPosition, timeline.length]);

  useEffect(() => {
    if (olderHistory.loading || olderHistoryRunsRef.current === null) {
      return;
    }
    // No prepend followed the request (a failure, or an empty page): drop the
    // anchor so later growth is never misread as this page arriving.
    olderHistoryRunsRef.current = null;
    historyAnchorRef.current = null;
  }, [olderHistory.loading, timeline.length]);

  function loadOlderRuns() {
    // The step both reveals runs above the reader and releases the newest ones,
    // so remember a run that survives it instead of the content height.
    anchorTopRenderedRun();
    setTranscriptWindow((current) => reduceTranscriptWindow(current, { type: "grow" }));
  }

  function loadOlderHistory() {
    // While follow is pinned the tail owns the position; correcting for the
    // prepended page would fight it.
    historyAnchorRef.current = showJump ? captureTopRunAnchor() : null;
    olderHistoryRunsRef.current = timeline.length;
    void onLoadOlderHistory?.();
  }

  return (
    <div className="chat-transcript-frame">
      <div
        ref={transcriptRef}
        className="chat-transcript"
        aria-label={t("chat.transcriptLabel")}
        data-testid="conversation-log"
        role="log"
        aria-live="polite"
        aria-relevant="additions text"
        onScroll={handleScroll}
      >
        <div className="chat-transcript__content">
          <RestoreNotice
            state={restoreState}
            onRetry={onRetryRestore}
            onStartNewSession={onStartNewSession}
          />
          {olderControl === "grow" ? (
            <button type="button" className="load-older-turns" onClick={loadOlderRuns}>
              {t("chat.loadOlder", { n: Math.min(MOUNT_STEP, unrevealedRunCount) })}
            </button>
          ) : null}
          {olderControl === "server" ? (
            <button
              type="button"
              className="load-older-history"
              disabled={olderHistory.loading}
              onClick={loadOlderHistory}
            >
              {olderHistory.loading
                ? t("chat.loadingOlderHistory")
                : t("chat.loadOlderHistory")}
            </button>
          ) : null}
          {olderHistory.error ? (
            <div className="load-older-history__error" role="alert">
              <span>{olderHistory.error}</span>
              <button
                type="button"
                className="secondary"
                disabled={olderHistory.loading}
                onClick={loadOlderHistory}
              >
                {t("chat.retryOlderHistory")}
              </button>
            </div>
          ) : null}
          {itemCount === 0 &&
          (restoreState.status === "complete" || restoreState.status === "idle") ? (
            <p className="transcript-empty">{t("chat.emptyTranscript")}</p>
          ) : null}
          {visibleEntries.map(({ group, entries }, groupIndex) => (
          <section
            key={group.id}
            className="transcript-run"
            data-run-id={group.runId ?? undefined}
            data-run-ordinal={group.runOrdinal ?? undefined}
            data-inherited={group.inherited ? "true" : undefined}
          >
            {/* A run earns no chrome of its own; a forked group is the one
                exception — inherited history must never read as this session's
                own work. */}
            {group.inherited ? (
              <header className="transcript-run__header">
                <span className="transcript-run__label">
                  <small>{t("workspace.forked")}</small>
                </span>
              </header>
            ) : null}
            {entries.map((entry) =>
              entry.kind === "activity" ? (
                <ActivityGroup
                  key={entry.id}
                  entry={entry}
                  open={disclosure.get(entry.id)?.open ?? activityWantsOpen(entry)}
                  onToggle={toggleActivity}
                  onOpenFile={onOpenFile}
                  subagents={subagents}
                  onStopSubagent={onStopSubagent}
                  onRevertMutation={!group.inherited && group.id === timeline.at(-1)?.id
                    ? onRevertMutation : undefined}
                />
              ) : entry.kind === "compaction" ? (
                <CompactionDivider key={entry.id} compaction={entry.compaction} />
              ) : (
                <MessageBubble
                  key={entry.id}
                  entryId={entry.id}
                  message={entry.message}
                  annotations={annotationsByEntry.get(entry.id) ?? []}
                  annotationBusy={annotationBusy}
                  onSendAnnotationAsQuestion={onSendAnnotationAsQuestion}
                  onDeleteAnnotation={onDeleteAnnotation}
                  attachments={
                    entry.message.role === "user" && group.runId
                      ? attachmentsByRun.get(group.runId) ?? []
                      : []
                  }
                  loadAttachment={loadAttachment}
                  retryContent={
                    entry.id === lastActionable.answerId
                      ? lastActionable.retryContent
                      : null
                  }
                  onRetry={onRetryMessage}
                  onEdit={
                    entry.id === lastActionable.turnId ? onEditMessage : undefined
                  }
                  onFork={forkAvailable && entry.message.role === "user" ? onForkSession : undefined}
                />
              ),
            )}
            {/* §5.6: the receipt is the last row of a finished turn — quiet
                facts, never a card for a run still in flight. */}
            {groupIndex === visibleEntries.length - 1 && busy
              ? null
              : (() => {
                  const outcome = runGroupOutcome(group);
                  return outcome ? (
                    <div className="turn-outcome" data-run-id={group.runId ?? undefined}>
                      <p>
                      {[
                        outcome.actions > 0
                          ? outcome.actions === 1
                            ? t("chat.receiptAction")
                            : t("chat.receiptActions", { n: outcome.actions })
                          : null,
                        outcome.durationMs !== null
                          ? formatReceiptDuration(outcome.durationMs)
                          : null,
                        outcome.tokens !== null
                          ? t("chat.receiptTokens", {
                              n: formatReceiptTokens(outcome.tokens),
                            })
                          : null,
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                      </p>
                      <TurnChanges group={group} onOpenFile={onOpenFile} />
                    </div>
                  ) : null;
                })()}
          </section>
          ))}
          {/* §5.3: one lane owns "what is it doing right now" for the whole
              running turn; idle renders nothing at all. */}
        </div>
      </div>
      {showJump && itemCount > 0 ? (
        <button
          type="button"
          className="return-to-latest"
          onClick={jumpToLatest}
          aria-label={t("chat.returnToLatest")}
          title={t("chat.returnToLatest")}
        >
          <ArrowDownIcon />
        </button>
      ) : null}
      <ConversationMinimap
        markers={minimapMarkers}
        overflows={transcriptOverflows}
        hasEarlier={hiddenRunCount > 0}
        onJumpTo={jumpToMarker}
      />
      {/* U10: the floating "Annotate" affordance over an active selection, and
          the note form it opens. Both anchor to the captured selection rect,
          so a re-render mid-edit never drags the form away from the quote. */}
      {annotationSelection && !noteFormOpen && onCreateAnnotation ? (
        <SelectionAnnotateButton
          anchorRect={annotationSelection.rect}
          containerRef={transcriptRef}
          onAnnotate={() => setNoteFormOpen(true)}
        />
      ) : null}
      {annotationSelection && noteFormOpen && onCreateAnnotation ? (
        <AnnotationNoteForm
          anchorRect={annotationSelection.rect}
          containerRef={transcriptRef}
          busy={annotationBusy}
          onSubmit={(note) => {
            const selection = annotationSelection.selection;
            setNoteFormOpen(false);
            setAnnotationSelection(null);
            void onCreateAnnotation(selection, note);
          }}
          onCancel={() => {
            setNoteFormOpen(false);
            setAnnotationSelection(null);
          }}
        />
      ) : null}
      {/* Dual edge handles for the centered reading band. */}
      <ReadingWidthHandles />
    </div>
  );
}

function TurnChanges({ group, onOpenFile }: {
  group: TranscriptRunGroup;
  onOpenFile?: (reference: FileReference) => void;
}) {
  const { t } = useCopy();
  const [open, setOpen] = useState(false);
  const changes = group.items.flatMap((item) =>
    item.kind === "tool" && item.tool.status === "done"
      ? (item.tool.mutations ?? []).map((mutation, index) => ({
          key: `${item.entry.id}:${index}`,
          tool: item.tool,
          mutation,
        }))
      : [],
  );
  if (changes.length === 0) return null;
  return (
    <details open={open} onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary>{t("chat.viewTurnChanges")}</summary>
      {open ? <div>{changes.map(({ key, tool, mutation }) => (
        <TurnChangeCard key={key} tool={tool} mutation={mutation} onOpenFile={onOpenFile} expanded />
      ))}</div> : null}
    </details>
  );
}

/**
 * One message's durable attachment references (R8).
 * Exported for the composer-stack queue rows, which carry the same references.
 *
 * The row renders the server-verified facts and nothing else, and it loads
 * bytes on request through the authenticated transport rather than linking to
 * them: a bare URL cannot carry the Desktop bearer token. An image expands in
 * place; anything else saves through the same fetch. A reference whose bytes
 * the server reports as gone says so instead of offering a dead fetch, and a
 * reference the server marked as degraded says the model never saw it — the
 * transcript must not imply a model saw an image it did not.
 */
export function AttachmentRow({
  attachments,
  loadAttachment,
}: {
  attachments: readonly ProductMessageAttachmentRef[];
  loadAttachment?: (attachmentId: string) => Promise<Blob>;
}) {
  const { t } = useCopy();
  if (attachments.length === 0 || !loadAttachment) {
    return null;
  }
  return (
    <ul className="message-attachments">
      {attachments.map((attachment) => (
        <MessageAttachment
          key={attachment.attachment_id}
          attachment={attachment}
          load={loadAttachment}
          label={t("chat.attachmentLink", {
            name: attachment.name ?? attachment.attachment_id,
            size: formatAttachmentBytes(attachment.size),
          })}
          unavailable={
            availabilityCopyKey(attachment.availability) === null
              ? null
              : t(availabilityCopyKey(attachment.availability) as string)
          }
          degraded={attachment.degradation ? t("chat.attachmentDegraded") : null}
        />
      ))}
    </ul>
  );
}

function MessageAttachment({
  attachment,
  load,
  label,
  unavailable,
  degraded,
}: {
  attachment: ProductMessageAttachmentRef;
  load: (attachmentId: string) => Promise<Blob>;
  label: string;
  unavailable: string | null;
  degraded: string | null;
}) {
  const { t } = useCopy();
  const name = attachment.name ?? attachment.attachment_id;
  const [previewUrl, setPreviewUrl] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const image =
    attachment.availability === "available" &&
    isRasterContentType(attachment.content_type);

  useEffect(
    () => () => {
      if (previewUrl) {
        URL.revokeObjectURL(previewUrl);
      }
    },
    [previewUrl],
  );

  /**
   * The bytes are fetched once, on the reader's request: a transcript page may
   * hold many references, and each one may be as large as the upload cap.
   */
  async function open() {
    if (busy || unavailable) {
      return;
    }
    if (previewUrl) {
      URL.revokeObjectURL(previewUrl);
      setPreviewUrl(null);
      return;
    }
    setBusy(true);
    setFailed(false);
    try {
      const blob = await load(attachment.attachment_id);
      const url = URL.createObjectURL(blob);
      if (image) {
        setPreviewUrl(url);
        return;
      }
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download = name;
      anchor.click();
      // The click only starts the download; revoking on the next turn of the
      // loop keeps the URL alive long enough for it to begin.
      setTimeout(() => URL.revokeObjectURL(url), 0);
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  }

  return (
    <li
      className="message-attachment"
      data-availability={attachment.availability}
      data-degraded={attachment.degradation ? "true" : undefined}
    >
      {previewUrl ? (
        <img className="message-attachment__image" src={previewUrl} alt={name} />
      ) : null}
      {unavailable ? (
        <span className="message-attachment__missing">{unavailable}</span>
      ) : (
        <button
          type="button"
          className="message-attachment__link"
          aria-expanded={image ? previewUrl !== null : undefined}
          aria-label={
            image
              ? previewUrl
                ? t("chat.attachmentHideImage", { name })
                : t("chat.attachmentShowImage", { name })
              : t("chat.attachmentSave", { name })
          }
          disabled={busy}
          onClick={() => void open()}
        >
          <FileIcon aria-hidden="true" />
          {label}
        </button>
      )}
      {degraded ? (
        <span className="message-attachment__degraded">{degraded}</span>
      ) : null}
      {failed ? (
        <span className="message-attachment__error" role="alert">
          {t("chat.attachmentLoadFailed")}
        </span>
      ) : null}
    </li>
  );
}

function MessageBubble({
  entryId,
  message,
  attachments = [],
  loadAttachment,
  retryContent = null,
  onRetry,
  onEdit,
  onFork,
  annotations = [],
  annotationBusy = false,
  onSendAnnotationAsQuestion,
  onDeleteAnnotation,
}: {
  entryId: string;
  message: ChatMessage;
  attachments?: readonly ProductMessageAttachmentRef[];
  loadAttachment?: (attachmentId: string) => Promise<Blob>;
  /** The prompt to resend; only the final answer carries it. */
  retryContent?: string | null;
  onRetry?: (content: string) => void;
  onEdit?: (content: string) => void;
  onFork?: () => void;
  annotations?: readonly QuoteAnnotation[];
  annotationBusy?: boolean;
  onSendAnnotationAsQuestion?: (annotation: QuoteAnnotation) => void;
  onDeleteAnnotation?: (annotation: QuoteAnnotation) => void;
}) {
  const { t } = useCopy();
  return (
    <div className="transcript-item" data-kind="message" data-role={message.role}>
      <div className="transcript-item__col" data-role={message.role}>
      <article
        className="chat-bubble"
        data-role={message.role}
        data-status={message.status}
        // Anchor for the conversation minimap: one marker per turn message.
        data-message-id={message.id}
        // U10: the annotation anchor — the stable entry identity, not the DOM
        // node, because windowing releases rows and a restore rebuilds them.
        data-entry-id={entryId}
      >
          {message.thinking ? (
            <ThinkingRegion
              thinking={message.thinking}
              streaming={message.status === "streaming" && !message.content}
            />
          ) : null}
          {message.runtimeFinalization ? (
            <RuntimeResult record={message.runtimeFinalization} content={message.content} />
          ) : <RichText content={message.content} />}
          <AttachmentRow attachments={attachments} loadAttachment={loadAttachment} />
          {message.aborted === true ? (
            // R2b smart stop: the text above is what the user had already read
            // when they stopped the turn. The compact status tag prefixes the
            // reserved smart-stop copy that says what happened to that text.
            // It stays out of the body, which must remain exactly the model's
            // text for copying, editing, and forking.
            <p className="message-abort-note">
              <strong>{t("chat.aborted")}</strong> {t("chat.smartStopPartialAbort")}
            </p>
          ) : null}
        </article>
        {/* Quiet hover furniture below the message, never inside the bubble —
            the body stays exactly what the model or the sender wrote. */}
        <MessageActions
          message={message}
          retryContent={message.role === "assistant" ? retryContent : null}
          onRetry={onRetry}
          onEdit={message.role === "user" ? onEdit : undefined}
          onFork={message.role === "user" ? onFork : undefined}
        />
        <AnnotationMarker
          annotations={annotations}
          busy={annotationBusy}
          onSendAsQuestion={onSendAnnotationAsQuestion ?? (() => {})}
          onDelete={onDeleteAnnotation ?? (() => {})}
        />
      </div>
    </div>
  );
}

/**
 * One folded run of tool and input work between two messages.
 *
 * Blocking interactions — a pending approval, a waiting input — never live
 * inside the collapsible body: the reader took over the fold, but the run is
 * still parked on that interaction and it has to stay reachable. The waiting
 * input itself renders on the composer plate (the pending-interaction slot
 * above the composer), not inline here — this group only keeps its record
 * once it settles.
 */
function ActivityGroup({
  entry,
  open,
  onToggle,
  onOpenFile,
  subagents,
  onStopSubagent,
  onRevertMutation,
}: {
  entry: Extract<TranscriptEntry, { kind: "activity" }>;
  open: boolean;
  onToggle: (activityId: string, head: HTMLElement, open: boolean) => void;
  onOpenFile?: (reference: FileReference) => void;
  subagents: SubagentView[];
  onStopSubagent?: (parentCallId: string) => void | Promise<unknown>;
  onRevertMutation?: (path: string) => Promise<unknown>;
}) {
  const { t } = useCopy();
  const inFlight = activityWantsOpen(entry);
  const isBlockingTool = (tool: ToolCallView) =>
    tool.status === "waiting" || Boolean(tool.pendingApproval);
  const blockingTools = entry.tools.filter(isBlockingTool);
  const bodyTools = entry.tools.filter((tool) => !isBlockingTool(tool));
  const settledInputs = entry.inputs.filter((input) => input.status !== "waiting");
  const foldable = bodyTools.length + settledInputs.length > 0;
  const bodyId = `activity-body-${entry.id}`.replace(/[^A-Za-z0-9_-]/gu, "-");
  // The head's elapsed value is measured from when this client first saw each
  // item's events, so it is unavailable (and hidden) for anything restored or
  // replayed. It ticks while the activity runs and freezes once it settles.
  const arrivalKeys = [
    ...entry.tools.map((tool) => toolArrivalKey(tool.id)),
    ...entry.inputs.map((input) => inputArrivalKey(input.id)),
  ];
  const [elapsedNow, setElapsedNow] = useState<number | null>(null);
  useEffect(() => {
    if (!inFlight) {
      setElapsedNow(null);
      return;
    }
    setElapsedNow(performance.now());
    const timer = window.setInterval(() => setElapsedNow(performance.now()), 1_000);
    return () => window.clearInterval(timer);
  }, [inFlight]);
  const timing = activityTiming(arrivalKeys, {
    active: inFlight,
    now: elapsedNow ?? 0,
    arrivals: toolArrivals,
  });
  const elapsedLabel =
    timing.liveMs !== null
      ? t("chat.activityElapsed", { n: elapsedSeconds(timing.liveMs) })
      : timing.frozenMs !== null
        ? t("chat.activityElapsedFrozen", { n: elapsedSeconds(timing.frozenMs) })
        : null;

  const renderTool = (tool: ToolCallView) => {
    // Issue #29: a call that mutated files renders one change card per
    // mutation — path + A/M/D + +/− + expandable diff — instead of the generic
    // tool card's diff block. A call that only read keeps the generic card.
    const mutations = tool.mutations ?? [];
    if (mutations.length > 0) {
      return mutations.map((mutation) => (
        <TurnChangeCard
          key={`${tool.timelineId ?? tool.id}-${mutation.path}`}
          tool={tool}
          mutation={mutation}
          onOpenFile={onOpenFile}
          onRevert={onRevertMutation}
        />
      ));
    }
    // Issue #31: a `task` call that fanned out draws its delegation topology
    // attached beneath its own row — the card lives on the tool row, so it is
    // reachable while running and after the fold settles.
    const children = tool.subagentCount
      ? subagents.filter((subagent) => subagent.parentCallId === tool.id)
      : [];
    return (
      <ToolCard
        key={tool.timelineId ?? tool.id}
        tool={tool}
        onOpenFile={onOpenFile}
        footer={
          children.length > 0 ? (
            <SubagentTopology
              tool={tool}
              subagents={children}
              onStopSubagent={onStopSubagent}
            />
          ) : null
        }
      />
    );
  };

  const renderInput = (input: TranscriptInputView) => (
    <article
      className="input-card"
      data-status={input.status}
      role="status"
      key={input.timelineId}
    >
      <div>
        <strong>
          {input.status === "submitted"
            ? t("chat.inputSubmitted")
            : t("chat.inputClosed")}
        </strong>
        <p>{input.prompt}</p>
      </div>
    </article>
  );

  // The header's single-line preview names the newest work inside the fold —
  // only while something is still in flight, because a settled group's header
  // already says everything its receipt needs.
  const previewTool = inFlight ? bodyTools.at(-1) ?? entry.tools.at(-1) : undefined;
  const previewText = previewTool
    ? buildToolPresentation(previewTool, false).title
    : null;

  // A group holding only a waiting input draws nothing: the live card lives on
  // the composer plate, and its transcript record appears once it settles.
  if (blockingTools.length === 0 && !foldable) {
    return null;
  }

  return (
    <div className="transcript-item" data-kind="activity">
      <div
        className="activity-group"
        data-open={open && foldable ? "true" : undefined}
        data-running={inFlight ? "true" : undefined}
      >
        {blockingTools.map((tool) => (
          <p key={tool.id} className="activity-group__hint">{tool.name} · {tool.reason ?? tool.details}</p>
        ))}
        {foldable ? (
          <>
            <button
              type="button"
              className="activity-group__head"
              aria-controls={bodyId}
              aria-expanded={open}
              onClick={(event) => onToggle(entry.id, event.currentTarget, open)}
            >
              <CodeIcon />
              <strong>
                {t("chat.activitySummary", { n: bodyTools.length })}
              </strong>
              {entry.tools.length + entry.inputs.length >
              bodyTools.length + settledInputs.length ? (
                <span className="activity-group__hint">
                  {t("chat.activityBlocking", {
                    n:
                      entry.tools.length +
                      entry.inputs.length -
                      bodyTools.length -
                      settledInputs.length,
                  })}
                </span>
              ) : null}
              {elapsedLabel ? (
                <span className="activity-group__elapsed">{elapsedLabel}</span>
              ) : null}
              {previewText ? (
                <span className="activity-group__preview">{previewText}</span>
              ) : null}
              <ChevronDownIcon data-open={open} />
            </button>
            {open ? (
              <div className="activity-group__body" id={bodyId}>
                {bodyTools.map(renderTool)}
                {settledInputs.map(renderInput)}
              </div>
            ) : null}
          </>
        ) : null}
      </div>
    </div>
  );
}

/** A hairline-flanked divider marking where the prompt was compacted. */
function CompactionDivider({
  compaction,
}: {
  compaction: import("../lib/rove-types").PromptCompactionState;
}) {
  const { t } = useCopy();
  return (
    <div className="transcript-item" data-kind="compaction">
      <div className="transcript-compaction" role="separator">
        <span>
          {compaction.auto_triggered
            ? t("chat.compactionDividerAuto")
            : t("chat.compactionDivider")}
        </span>
      </div>
    </div>
  );
}

function RestoreNotice({
  state,
  onRetry,
  onStartNewSession,
}: {
  state: TranscriptRestoreState;
  onRetry: () => void;
  onStartNewSession: () => void;
}) {
  const { t } = useCopy();
  if (state.status === "idle" || state.status === "complete") {
    return null;
  }
  if (state.status === "loading") {
    return (
      <section className="restore-notice" data-tone="loading" role="status">
        <strong>{t("chat.restoring")}</strong>
      </section>
    );
  }
  if (state.status === "partial") {
    return (
      <section className="restore-notice" data-tone="partial" role="status">
        <strong>{t("chat.restorePartialTitle")}</strong>
        <span>{t("chat.restorePartial")}</span>
        <ul>
          {state.reasons.map((reason, index) => (
            <li key={`${reason.code}-${reason.run_ordinal ?? "session"}-${index}`}>
              {describeTranscriptPartialReason(reason)}
            </li>
          ))}
        </ul>
        <div className="field-actions">
          <button type="button" className="secondary" onClick={onRetry}>
            {t("chat.restoreRetry")}
          </button>
          <button type="button" className="secondary" onClick={onStartNewSession}>
            {t("nav.newSession")}
          </button>
        </div>
      </section>
    );
  }
  return (
    <section className="restore-notice" data-tone="error" role="alert">
      <strong>{t("chat.restoreFailed")}</strong>
      <span>{state.error}</span>
      <span>{t("chat.restoreError")}</span>
      <div className="field-actions">
        <button type="button" onClick={onRetry}>
          {t("chat.restoreRetry")}
        </button>
        <button type="button" className="secondary" onClick={onStartNewSession}>
          {t("nav.newSession")}
        </button>
      </div>
    </section>
  );
}

function MessageActions({
  message,
  retryContent = null,
  onRetry,
  onEdit,
  onFork,
}: {
  message: ChatMessage;
  /** Prompt to resend; present only on the final assistant reply. */
  retryContent?: string | null;
  onRetry?: (content: string) => void;
  onEdit?: (content: string) => void;
  onFork?: () => void;
}) {
  const { t } = useCopy();
  const [copied, setCopied] = useState(false);
  const resetRef = useRef<number | null>(null);
  const content = message.content;

  useEffect(() => () => {
    if (resetRef.current !== null) window.clearTimeout(resetRef.current);
  }, []);

  // A usage-bearing assistant reply still earns its token-detail affordance
  // when it produced no visible text — copy alone would leave the row empty.
  if (!content && !(message.role === "assistant" && message.usage)) return null;

  async function copy() {
    try {
      await navigator.clipboard.writeText(content);
      setCopied(true);
      if (resetRef.current !== null) window.clearTimeout(resetRef.current);
      resetRef.current = window.setTimeout(() => {
        setCopied(false);
        resetRef.current = null;
      }, 1_500);
    } catch {
      setCopied(false);
    }
  }

  return (
    <div className="message-actions">
      {onRetry && retryContent ? (
        <button
          type="button"
          className="ghost icon-button"
          onClick={() => onRetry(retryContent)}
          aria-label={t("chat.retry")}
          title={t("chat.retry")}
        >
          <RotateCounterClockwiseIcon />
        </button>
      ) : null}
      {onEdit ? (
        <button
          type="button"
          className="ghost icon-button"
          onClick={() => onEdit(content)}
          aria-label={t("chat.editMessage")}
          title={t("chat.editMessage")}
        >
          <Pencil1Icon />
        </button>
      ) : null}
      {onFork ? (
        <button
          type="button"
          className="ghost icon-button"
          onClick={onFork}
          aria-label={t("chat.forkSession")}
          title={t("chat.forkSession")}
        >
          <FilePlusIcon />
        </button>
      ) : null}
      {/* U12: the per-message token burn rides beside copy as one more quiet
          affordance — only assistant messages that carried usage render it. */}
      {message.role === "assistant" ? (
        <TokenDetailPopover message={message} />
      ) : null}
      {content ? (
        <button
          type="button"
          className="ghost icon-button"
          onClick={() => void copy()}
          aria-label={copied ? t("chat.messageCopied") : t("chat.messageCopy")}
          title={copied ? t("chat.messageCopied") : t("chat.messageCopy")}
        >
          {copied ? <CheckIcon /> : <CopyIcon />}
        </button>
      ) : null}
    </div>
  );
}

function ToolFacts({ tool }: { tool: ToolCallView }) {
  const metadata = tool.metadata!;
  const affectedPaths = metadata.affected_paths ?? [];
  const diffSummary = metadata.diff_summary ?? [];
  return (
    <section>
      <h4>Execution facts</h4>
      <dl className="tool-facts">
        <div><dt>Call</dt><dd><code>{tool.id}</code></dd></div>
        <div><dt>Status</dt><dd>{metadata.status}</dd></div>
        <div><dt>Risk</dt><dd>{metadata.risk_level}</dd></div>
        <div><dt>Access</dt><dd>{metadata.read_only ? "Read only" : "Mutation capable"}</dd></div>
        <div><dt>Workspace</dt><dd>{metadata.workspace_changed ? "Changed" : "Unchanged"}</dd></div>
        {metadata.error_code ? <div><dt>Error code</dt><dd>{metadata.error_code}</dd></div> : null}
        {metadata.security_event_type ? <div><dt>Security event</dt><dd>{metadata.security_event_type}</dd></div> : null}
        {affectedPaths.length ? (
          <div><dt>Affected paths</dt><dd>{affectedPaths.join(", ")}</dd></div>
        ) : null}
      </dl>
      {diffSummary.length ? (
        <ul className="tool-diff-summary">
          {diffSummary.map((summary, index) => <li key={`${summary}-${index}`}>{summary}</li>)}
        </ul>
      ) : null}
    </section>
  );
}

export function ApprovalCard({
  tool,
  busy,
  onApproval,
  onDetail,
  workspace,
  parentCallId,
}: {
  workspace?: string;
  parentCallId?: string;
  tool: ToolCallView;
  busy: boolean;
  onApproval: (tool: ToolCallView, decision: "approve" | "reject", rule?: ApprovalRuleChoice, feedback?: string) => void;
  onDetail?: (tool: ToolCallView, trigger: HTMLElement) => void;
}) {
  const { t } = useCopy();
  const [scope, setScope] = useState<"once" | "session" | "project">("once");
  const [prefix, setPrefix] = useState("");
  const [feedback, setFeedback] = useState("");
  const [prefixOnly, setPrefixOnly] = useState(false);
  useEffect(() => {
    setScope("once");
    setPrefix("");
    setPrefixOnly(false);
    setFeedback("");
  }, [tool.id, tool.pendingApproval?.supports_rules]);
  const args = tool.pendingApproval?.args ?? tool.args;
  const path = args && typeof args === "object" && "path" in args && typeof args.path === "string"
    ? args.path : null;
  const scoped = tool.pendingApproval?.supports_rules && scope !== "once";
  const limitPrefix = scoped && tool.name === "run_shell" && prefixOnly;
  const rule: ApprovalRuleChoice | undefined = scoped
    ? { scope, ...(limitPrefix ? { command_prefix: prefix } : {}) }
    : undefined;

  return (
    <article
      className="approval-card"
      aria-label={t("inspector.approvalsTitle")}
      role="alert"
      tabIndex={-1}
    >
      <div className="approval-card__head">
        <LockClosedIcon />
        <span>
          <strong>{t("inspector.statusWaitingApproval")}{path ? " · " + path : null}</strong>
          <small>{tool.name}</small>
        </span>
      </div>
      <div className="approval-card__body">
        {workspace ? <strong>{workspace}</strong> : null}
        {parentCallId ? <span>{t("inspector.subagentSource", { id: parentCallId })}</span> : null}
        <p>{tool.reason ?? tool.details}</p>
        {onDetail ? (
          <button type="button" className="secondary" onClick={(event) => onDetail(tool, event.currentTarget)}>
            {t("inspector.approvalDetail")}
          </button>
        ) : null}
        {args !== undefined ? <pre tabIndex={0}>{formatValue(args)}</pre> : null}
      </div>
      <div className="approval-card__permissions">
        <label className="field">
          <span>{t("inspector.rejectFeedback")}</span>
          <input value={feedback} disabled={busy} maxLength={1024} onChange={(event) => setFeedback(event.target.value)} />
        </label>
        {tool.pendingApproval?.supports_rules ? (
          <label className="field">
            <span>{t("inspector.ruleScope")}</span>
            <select disabled={busy} value={scope} onChange={(event) => setScope(event.target.value as typeof scope)}>
              <option value="once">{t("inspector.scopeOnce")}</option>
              <option value="session">{t("inspector.scopeSession")}</option>
              <option value="project">{t("inspector.scopeProject")}</option>
            </select>
          </label>
        ) : null}
        {scoped && tool.name === "run_shell" ? (
          <label className="settings-checkbox">
            <input type="checkbox" checked={prefixOnly} disabled={busy}
              onChange={(event) => setPrefixOnly(event.target.checked)} />
            {t("inspector.scopePrefixOnly")}
          </label>
        ) : null}
        {limitPrefix ? (
          <label className="field">
            <span>{t("inspector.scopePrefix")}</span>
            <input aria-label={t("inspector.scopePrefix")} value={prefix} maxLength={512} disabled={busy}
              onChange={(event) => setPrefix(event.target.value)} placeholder="cargo test" />
          </label>
        ) : null}
        <p className={tool.pendingApproval?.supports_rules && !rule ? "approval-card__once-hint" : undefined}>
          {t(rule ? "inspector.scopeHint" : "inspector.approvalScope")}
        </p>
        {busy ? <p role="status">{t("inspector.approvalSubmitting")}</p> : null}
      </div>
      <div className="field-actions">
        <button
          type="button"
          disabled={busy || !tool.pendingApproval || (limitPrefix && !prefix.trim())}
          onClick={() => onApproval(tool, "approve", rule)}
        >
          <CheckIcon />
          {t("chat.approve")}
        </button>
        <button
          type="button"
          className="danger"
          disabled={busy || !tool.pendingApproval}
          onClick={() => feedback.trim() ? onApproval(tool, "reject", undefined, feedback.trim()) : onApproval(tool, "reject")}
        >
          <Cross2Icon />
          {t("chat.reject")}
        </button>
      </div>
    </article>
  );
}

function formatNumber(value: number): string {
  return new Intl.NumberFormat("en-US").format(value);
}
