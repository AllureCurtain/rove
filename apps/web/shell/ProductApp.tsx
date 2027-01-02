"use client";

import { ApiLogin } from "./ApiLogin";
import {
  Cross2Icon,
  DoubleArrowRightIcon,
  MoonIcon,
  PinRightIcon,
  SunIcon,
} from "@radix-ui/react-icons";
import type { CSSProperties } from "react";

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import { Composer } from "../chat/Composer";
import { PendingInteractionSlot } from "../chat/PendingInteractionSlot";
import { QueuedPromptStack } from "../chat/QueuedPromptStack";
import { SessionSuggestions } from "../chat/SessionSuggestions";
import { TodoDock } from "../chat/TodoDock";
import type {
  ComposerCommand,
  ComposerFileSuggestion,
  ComposerSendOptions,
} from "../chat/Composer";
import {
  contextUsage as computeContextUsage,
  latestUsage,
  type ContextUsage,
} from "../chat/context-usage";
import {
  lastRestorableUserMessage,
  salvagedPartialAfter,
  stopBoundary,
} from "../chat/smart-stop";
import { COMPOSER_FILE_SOURCE_LIMIT } from "../chat/Composer";
import { reorderedQueueIds } from "../chat/queue-order";
import { transcriptLocateTarget } from "../chat/transcript-locate";
import { CopyProvider, useCopy } from "../copy/CopyProvider";
import { Transcript } from "../chat/Transcript";
import { SessionSettleVeil } from "../chat/SessionSettleVeil";
import { interactionPhase, type PendingInteraction } from "../chat/activity-phase";
import { activityPhaseLabel, RuntimeStatusLane } from "../chat/RuntimeStatusLane";
import { ExportPanel } from "../inspector/ExportPanel";
import { RunInspector } from "../inspector/RunInspector";
import { useWorkPanel } from "../inspector/use-work-panel";
import {
  MAIN_PANE_MIN_WIDTH,
  workPanelLayout,
  workPanelWidthForSidebarReopen,
  type WorkPanelLayout,
} from "../inspector/work-panel-layout";
import { useSessionUsage } from "../state/use-session-usage";
import { useAttentionSignal } from "../state/use-attention-signal";
import {
  createComposerDraftStore,
  type ComposerDraftStore,
} from "../state/composer-draft-store";
import {
  selectTranscriptTimeline,
  type TranscriptRunGroup,
} from "../lib/rove-state";
import { installLiveAnimations } from "../lib/live-animations";
import { installScrollbarReveal } from "../lib/scrollbar-reveal";
import { DRAWER_MEDIA_QUERY } from "../lib/viewport-breakpoints";
import {
  SIDEBAR_OVERLAY_CLOSE_DELAY_MS,
  shouldFocusSessionHeadingAfterSelection,
  shouldShowSidebarHoverZone,
} from "./sidebar-overlay";
import { CommandPalette, type CommandPaletteLabels } from "./CommandPalette";
import {
  type CommandPaletteAction,
  type CommandPaletteEntry,
} from "./command-palette";
import { ShortcutHelpOverlay } from "./ShortcutHelpOverlay";
import { buildShortcutHelpGroups } from "./shortcut-help";
import { useSendKeyPreference } from "../state/use-send-key";
import { ProductSearchView } from "../search/ProductSearchView";
import { SessionMessageSearchPanel } from "../search/SessionMessageSearchPanel";
import { routePrefetchTargets } from "./route-prefetch";
import { useIdleRoutePrefetch } from "./use-idle-route-prefetch";
import { useSessionCompaction } from "../chat/CompactionPanel";
import { useMessageAnnotations } from "../state/use-message-annotations";
import {
  annotationDraftText,
  type QuoteAnnotation,
  type QuoteSelection,
} from "../chat/annotations";
import { SettingsShell, selectedProfileIsRemote } from "../settings/SettingsShell";
import { ProviderTrustPrompt } from "../settings/ProviderTrustPrompt";
import {
  parseRoveInternalLink,
  type RoveInternalLink,
} from "../product-v2/RichText";
import { NotificationInbox } from "./toast/NotificationInbox";
import { ToastProvider, useToast } from "./toast/ToastProvider";
import { useBackgroundFailureToasts } from "./toast/use-background-failure-toasts";
import type { ToastTarget } from "./toast/toast-store";
import { matchKeyboardShortcut } from "../settings/keyboard-settings-model";
import { useKeybindingOverrides } from "../settings/use-keybinding-overrides";
import {
  isEditableShortcutTarget,
  KEYBOARD_SHORTCUTS,
  type KeyboardShortcutActionId,
} from "../settings/keyboard-settings-model";
import {
  SETTINGS_SECTION_COPY_KEYS,
  VISIBLE_SETTINGS_SECTIONS,
} from "../settings/sections";
import { createSettingsPlatformClient } from "../settings/settings-platform-client";
import { HomeSurface } from "../sidebar/HomeSurface";
import { sessionSubtitle } from "../sidebar/session-labels";
import { SessionRail } from "../sidebar/SessionRail";
import { ManageSessionsOverlay } from "../sidebar/ManageSessionsOverlay";
import {
  findSession,
  findWorkspace,
  sortedWorkspaces,
} from "../state/product-catalog";
import { useProductRouteSync } from "../state/use-product-route-sync";
import {
  type ProductBootState,
  useServerProductState,
} from "../state/use-server-product-state";
import { useSessionContinuity } from "../state/use-session-continuity";
import { isDemoModel } from "../state/provider-store";
import { providerSelectionProblem } from "../state/turn-request";
import { useProductReviews } from "../state/use-product-reviews";
import type {
  ProductAttachmentUpload,
  ProductMessage,
  ProductMessageAttachmentRequest,
  ProductMessageDelivery,
} from "../product/product-api-types";
import type { WorkspaceKind } from "../state/product-types";
import {
  desktopRevealInFolderAvailable,
  revealDesktopPath,
} from "../platform/desktop-commands";
import { M1MigrationGate } from "./M1MigrationGate";
import { ConversationTopBar } from "./ConversationTopBar";
import { TopBar } from "./TopBar";
import { useNavCollapsed } from "./use-nav-collapsed";
import { UiSkinProvider, useUiSkin, type UiSkin } from "./ui-skin";
import { SidebarResizeHandle } from "./SidebarResizeHandle";
import { useSidebarWidth } from "./use-sidebar-width";
import { useFontScalePreference } from "../settings/use-font-scale";
import { useCompletionNotifications } from "../settings/use-completion-notifications";
import { AgentRolesDialog } from "../collaboration/AgentRolesDialog";
import { TaskGroupsPanel } from "../collaboration/TaskGroupsPanel";
import { IsolatedSessionDialog } from "../delivery/IsolatedSessionDialog";
import { DeliveryStatusBadge, isReadOnlyDelivery } from "../delivery/shared";
import { createDeliveryApiClient } from "../product/product-client";

export type { UiSkin };

/** §5.1: how many visited sessions keep their transcript pane mounted. */
const RETAINED_TRANSCRIPT_PANES = 4;

/**
 * §9.1: an armed home send has this long to land on its new session before it
 * is dropped — a send that never attached must not surprise a later visit.
 */
const HOME_SEND_WINDOW_MS = 15_000;

/** §9.1: the home draft lives under a fixed pseudo-session id per workspace. */
const HOME_COMPOSER_SESSION = "home";

/** §9.1: how many sessions the home surface offers as its recent list. */
const HOME_RECENT_SESSION_LIMIT = 5;

/** §9.1: one shallow root listing is enough for the suggestion heuristics. */
const HOME_SUGGESTION_SCAN_LIMIT = 50;

/** Strip Windows long-path prefixes so roots read as ordinary paths. */
function formatDisplayPath(path: string): string {
  if (path.startsWith("\\\\?\\")) {
    return path.slice(4);
  }
  return path;
}

export function ProductApp() {
  const [draftStore] = useState(createComposerDraftStore);
  return (
    <CopyProvider>
      <UiSkinProvider>
        <ToastProvider>
          <ProductFrame draftStore={draftStore} />
        </ToastProvider>
      </UiSkinProvider>
    </CopyProvider>
  );
}

function ProductFrame({ draftStore }: {
  draftStore: ComposerDraftStore;
}) {
  const { skin } = useUiSkin();
  const { fontScale } = useFontScalePreference();
  return (
    <div
      className="product-app-frame"
      data-ui-version="v2"
      data-skin={skin}
      style={{ "--font-scale": String(fontScale) } as CSSProperties}
    >
      <M1MigrationGate>
        <ServerProductApp draftStore={draftStore} />
      </M1MigrationGate>
    </div>
  );
}

function ServerProductApp({ draftStore }: {
  draftStore: ComposerDraftStore;
}) {
  const { t } = useCopy();
  const toast = useToast();
  const server = useServerProductState();
  /**
   * A turn that reached its terminal state cannot be restored by a later stop,
   * so its send snapshot is dropped here — the same moment the terminal
   * reconciliation refreshes the session (design F6).
   */
  const clearSendSnapshot = useCallback(
    (sessionId: string, workspaceId: string) => {
      draftStore.clearLastSend({ workspaceId, productSessionId: sessionId });
    },
    [draftStore],
  );
  const settingsClient = useMemo(() => createSettingsPlatformClient(), []);
  const deliveryClient = useMemo(() => createDeliveryApiClient(), []);
  const composerRef = useRef<HTMLTextAreaElement>(null);
  const workspaceButtonRef = useRef<HTMLButtonElement>(null);
  const inspectorButtonRef = useRef<HTMLButtonElement>(null);
  const panel = useWorkPanel(
    server.catalog.active.workspaceId,
    server.catalog.active.sessionId,
    inspectorButtonRef,
  );
  // Left navigation width and collapse are UI-only layout state (design §3.1);
  // both persist as local UI preferences.
  const sidebar = useSidebarWidth();
  // Warm the routes the header can reach in one click, off the boot path
  // (see `route-prefetch`).
  const prefetchTargets = useMemo(
    () =>
      routePrefetchTargets({
        activeWorkspaceId: server.catalog.active.workspaceId,
      }),
    [server.catalog.active.workspaceId],
  );
  useIdleRoutePrefetch(prefetchTargets);
  // Persisted (design §3.1): a reload restores the rail as it was left.
  const nav = useNavCollapsed();
  const navCollapsed = nav.collapsed;
  // Focus target for the narrow-screen "select session, close rail" flow.
  const sessionTitleRef = useRef<HTMLHeadingElement>(null);
  const focusSessionTitleAfterCloseRef = useRef(false);
  const panelRef = useRef(panel);
  // Shortcut overrides are a local preference; the listener reads them through
  // a ref so editing a binding never re-installs the global key handler.
  const keybindingOverrides = useKeybindingOverrides();
  const keybindingOverridesRef = useRef(keybindingOverrides);
  keybindingOverridesRef.current = keybindingOverrides;
  const inspectorCollapsed = panel.collapsed;
  const [mobileLayout, setMobileLayout] = useState(false);
  const [workspaceOpen, setWorkspaceOpen] = useState(false);
  useLayoutEffect(() => {
    if (workspaceOpen || !focusSessionTitleAfterCloseRef.current) {
      return;
    }
    focusSessionTitleAfterCloseRef.current = false;
    const heading = sessionTitleRef.current;
    // A scheduled frame can precede React's commit that removes main's inert.
    if (heading?.isConnected && !heading.closest("[inert]")) {
      heading.focus();
    }
  }, [workspaceOpen]);
  // Narrow screen: a pointer at the left edge peeks the rail without turning it
  // into a modal dialog.
  const [workspacePeek, setWorkspacePeek] = useState(false);
  const peekCloseTimerRef = useRef<number | null>(null);
  // The command palette is shell chrome: open state only, the entries are data.
  const [commandOpen, setCommandOpen] = useState(false);
  // The `?` cheat sheet is the same kind of chrome: open state only, rows are
  // derived from the shortcut registry when it renders.
  const [shortcutHelpOpen, setShortcutHelpOpen] = useState(false);
  // U13: the manage-sessions overlay is the same kind of chrome — the rail's
  // toolbar and the palette both just flip this flag.
  const [manageSessionsOpen, setManageSessionsOpen] = useState(false);
  const sendKey = useSendKeyPreference();
  // Evidence export is a per-session action on the rail's session menu
  // (design §8/A11): it opens a modal instead of occupying a work-panel tab.
  const [exportSessionId, setExportSessionId] = useState<string | null>(null);
  const [agentRolesOpen, setAgentRolesOpen] = useState(false);
  const [isolatedWorkspaceId, setIsolatedWorkspaceId] = useState<string | null>(null);
  const [sessionSkillRefs, setSessionSkillRefs] = useState<
    Record<string, readonly string[]>
  >({});
  const [collaborationRefreshToken, setCollaborationRefreshToken] = useState(0);
  const refreshCollaboration = useCallback(() => {
    setCollaborationRefreshToken((value) => value + 1);
  }, []);

  // ── Shared three-column width budget (design §5.0) ──
  const [shellNode, setShellNode] = useState<HTMLDivElement | null>(null);
  const [shellWidth, setShellWidth] = useState(0);
  // The live measurement, for event handlers that must not read a stale render.
  const shellWidthRef = useRef(0);
  // The budget inputs and the layout they produced. The shell is a parent of the
  // whole conversation, so a resize that does not move the budget must not
  // re-render: the visible geometry stays exact anyway because the track is
  // `min(panelWidth, calc(100% - floor))` and CSS evaluates `100%` live.
  const geometryRef = useRef<{
    sidebarWidth: number;
    navCollapsed: boolean;
    requestedPanelWidth: number;
    panelMaximized: boolean;
    layout: WorkPanelLayout | null;
  }>({
    sidebarWidth: sidebar.width,
    navCollapsed: false,
    requestedPanelWidth: panel.width,
    panelMaximized: panel.maximized,
    layout: null,
  });
  // A callback ref rather than a mount-time effect: `.product-body` only exists
  // once the boot state resolves, so an effect with `[]` dependencies could run
  // against a null ref and never observe the shell.
  useEffect(() => {
    if (!shellNode) {
      return;
    }
    const sync = () => {
      const next = shellNode.clientWidth;
      const snapshot = geometryRef.current;
      const layout = workPanelLayout({
        containerWidth: next,
        sidebarWidth: snapshot.sidebarWidth,
        sidebarCollapsed: snapshot.navCollapsed,
        requestedPanelWidth: snapshot.requestedPanelWidth,
        maximized: snapshot.panelMaximized,
      });
      const previous = snapshot.layout;
      shellWidthRef.current = next;
      const unchanged =
        previous !== null &&
        previous.panelWidth === layout.panelWidth &&
        previous.maxPanelWidth === layout.maxPanelWidth &&
        previous.mainWidth === layout.mainWidth &&
        previous.shouldCollapseSidebar === layout.shouldCollapseSidebar;
      if (unchanged) {
        return;
      }
      setShellWidth(next);
    };
    sync();
    if (typeof ResizeObserver === "undefined") {
      window.addEventListener("resize", sync);
      return () => window.removeEventListener("resize", sync);
    }
    const observer = new ResizeObserver(sync);
    observer.observe(shellNode);
    return () => observer.disconnect();
  }, [shellNode]);
  // The first render precedes the observer's first notification, so it uses the
  // same conservative estimate: the request plus the rail plus the conversation
  // floor.
  const measuredShellWidth =
    shellWidth > 0
      ? shellWidth
      : (inspectorCollapsed ? 0 : panel.width) +
        (navCollapsed ? 0 : sidebar.width) +
        MAIN_PANE_MIN_WIDTH;
  // Maximized is a panel mode (design §8): the conversation column yields its
  // width to the panel entirely and the resize handle is disabled. It never
  // applies to the mobile drawer, where the panel is already full-width.
  const panelMaximized =
    panel.maximized && !inspectorCollapsed && !mobileLayout;
  const panelLayout = useMemo(
    () =>
      workPanelLayout({
        containerWidth: measuredShellWidth,
        sidebarWidth: sidebar.width,
        sidebarCollapsed: navCollapsed,
        requestedPanelWidth: panel.width,
        maximized: panelMaximized,
      }),
    [measuredShellWidth, navCollapsed, panel.width, panelMaximized, sidebar.width],
  );
  // The rail yields first: when the panel request cannot coexist with the
  // conversation floor, collapse the rail instead of squeezing the chat. The
  // effect settles in one step because collapsing removes the condition. A
  // closed panel holds no column, so it can never force the rail away.
  useEffect(() => {
    if (
      !mobileLayout &&
      !inspectorCollapsed &&
      shellWidth > 0 &&
      panelLayout.shouldCollapseSidebar
    ) {
      nav.setCollapsed(true);
    }
    // The hook's setter is stable; the effect only needs the flags it reads.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [mobileLayout, inspectorCollapsed, panelLayout.shouldCollapseSidebar, shellWidth]);

  // Keep the observer's snapshot of the budget inputs current. Declared after
  // `panelLayout` so it records the layout this render committed.
  useEffect(() => {
    geometryRef.current = {
      sidebarWidth: sidebar.width,
      navCollapsed,
      requestedPanelWidth: panel.width,
      panelMaximized,
      layout: panelLayout,
    };
  });

  /**
   * Reopening the rail spends the panel's column instead of squeezing the
   * conversation: the panel gives up space first.
   */
  function expandRail() {
    // A closed panel owns no column, so reopening the rail must not spend —
    // or shrink — the stored panel width it will reopen with.
    if (!inspectorCollapsed) {
      panel.setWidth(
        workPanelWidthForSidebarReopen({
          containerWidth: shellWidthRef.current || measuredShellWidth,
          sidebarWidth: sidebar.width,
          currentPanelWidth: panel.width,
        }),
      );
    }
    nav.setCollapsed(false);
  }

  // Keep a stable ref to the panel for the *current* workspace/session. The
  // media-query listener below is registered once, so it must not close over
  // the panel object from the first render (that would drive another
  // session's cached selection instead of the one being viewed).
  useEffect(() => {
    panelRef.current = panel;
  });

  useEffect(() => {
    const narrow = window.matchMedia(DRAWER_MEDIA_QUERY);
    const syncInspector = () => {
      setMobileLayout(narrow.matches);
      if (narrow.matches) {
        // The drawer layout force-closes the panel without writing the stored
        // open preference; widening again restores it instead of re-opening a
        // panel the user had shut.
        panelRef.current.setCollapsed(true);
      } else {
        panelRef.current.restoreOpenPreference();
      }
      if (!narrow.matches) {
        // The peek only exists on a narrow screen.
        cancelPeekClose();
        setWorkspacePeek(false);
        setWorkspaceOpen(false);
      }
    };
    syncInspector();
    narrow.addEventListener("change", syncInspector);
    return () => narrow.removeEventListener("change", syncInspector);
  }, []);
  const activeWorkspace = findWorkspace(
    server.catalog,
    server.catalog.active.workspaceId,
  );
  const activeSession = findSession(
    server.catalog,
    server.catalog.active.sessionId,
  );
  const continuity = useSessionContinuity({
    productClient: server.productClient,
    catalogRef: server.catalogRef,
    activeSession,
    selection: server.selection,
    profiles: server.profiles,
    markSession: server.markSession,
    refreshSessionStatuses: server.refreshSessionStatuses,
    updateSessionTitle: server.updateSessionTitle,
    setConnection: server.setConnection,
    onTurnTerminal: clearSendSnapshot,
  });
  const reviews = useProductReviews({
    productClient: server.productClient,
    sessionId: activeSession?.id ?? null,
    workspaceKind:
      activeWorkspace?.kind === "repo"
        ? "repo"
        : activeWorkspace
          ? "folder"
          : undefined,
  });
  const routing = useProductRouteSync({
    ready: server.bootState.status === "ready",
    catalog: server.catalog,
    preferences: server.preferences,
    selectCatalogRoute: server.selectCatalogRoute,
    persistActiveRoute: server.persistActiveRoute,
    focusSession: continuity.focusSession,
    prepareSession: continuity.prepareSession,
    leaveSession: continuity.leaveSession,
  });
  const workspaces = sortedWorkspaces(server.catalog);
  const isolatedWorkspace = findWorkspace(server.catalog, isolatedWorkspaceId);
  useBackgroundFailureToasts({
    sessions: server.catalog.sessions,
    activeSessionId: activeSession?.id ?? null,
  });
  // U2: a turn finishing while the tab is hidden marks the title; the opt-in
  // below upgrades that to an OS notification that opens the session on click.
  const completionNotifications = useCompletionNotifications();
  useAttentionSignal({
    sessions: server.catalog.sessions,
    notifyEnabled: completionNotifications.enabled,
    onOpenSession: (_workspaceId, sessionId) => {
      // The inbox's session-target path already resolves the workspace through
      // the catalog and moves focus to the session heading — same gesture.
      openInboxTarget({ kind: "session", sessionId });
    },
  });
  // §7.2 queue-count slot: only the open session's queue is in memory, so the
  // rail's slot is real for that row and empty elsewhere until the catalog
  // grows a queue-depth field.
  const railQueueCounts = useMemo(() => {
    const counts = new Map<string, number>();
    if (activeSession?.id) {
      const queued = continuity.messages.filter(
        (message) => message.status === "queued",
      ).length;
      if (queued > 0) {
        counts.set(activeSession.id, queued);
      }
    }
    return counts;
  }, [activeSession?.id, continuity.messages]);

  // §9.1: the home surface's recents are cross-workspace — the past stays one
  // click away regardless of which project the hero is targeting.
  const homeRecentSessions = useMemo(() => {
    const known = new Set(
      server.catalog.workspaces.map((workspace) => workspace.id),
    );
    return server.catalog.sessions
      .filter(
        (session) => known.has(session.workspaceId) && !session.archived,
      )
      .slice()
      .sort((a, b) => b.updatedAt.localeCompare(a.updatedAt))
      .slice(0, HOME_RECENT_SESSION_LIMIT);
  }, [server.catalog]);

  const authenticationRequired = server.bootState.status === "error" && server.bootState.authenticationRequired;
  const connectionLabel = authenticationRequired ? t("apiAuth.required") :
    server.connection === "ok"
      ? t("connection.ok")
      : server.connection === "error"
        ? t("connection.error")
        : t("connection.checking");
  const connectionTone = authenticationRequired ? "idle" :
    server.connection === "ok"
      ? "ok"
      : server.connection === "error"
        ? "error"
        : "idle";
  const busy = continuity.runState.busy;
  const sessionCompaction = useSessionCompaction({
    sessionId: activeSession?.id ?? null,
    sessionStatus: activeSession?.status ?? null,
    busy,
    client: server.productClient,
  });
  const sessionUsage = useSessionUsage(activeSession?.id ?? null, busy);
  // U10: the visible session's quote annotations, loaded with it and refreshed
  // on writes. Anchored by entry_id so a restore re-anchors without the shell
  // tracking the transcript's window.
  const messageAnnotations = useMessageAnnotations(
    server.productClient,
    activeSession?.id ?? null,
  );
  /**
   * The annotation "send as question" armed for the next send. It carries the
   * draft text so a send whose composer contents are still that text — the
   * user may edit before sending, which disarms it — resolves the marker; any
   * other send leaves the annotation unresolved.
   */
  const armedAnnotationRef = useRef<{
    annotationId: string;
    sessionId: string;
    draft: string;
  } | null>(null);
  // Context window for the composer usage ring: the latest run's model view
  // publishes it; an unknown window means the ring degrades to a bare count.
  const [contextWindow, setContextWindow] = useState<number | null>(null);
  const activeSessionId = activeSession?.id ?? null;
  useEffect(() => {
    if (!activeSessionId) {
      setContextWindow(null);
      return;
    }
    let cancelled = false;
    server.productClient
      .listSessionRunModels(activeSessionId)
      .then((response) => {
        if (cancelled) {
          return;
        }
        setContextWindow(response.runs.at(-1)?.context_window ?? null);
      })
      .catch(() => {
        if (!cancelled) {
          setContextWindow(null);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [activeSessionId, server.productClient]);
  const composerContextUsage = useMemo<ContextUsage | null>(() => {
    const source = latestUsage(
      continuity.runState.messages,
      (message) => Boolean(message.usage),
    );
    const usage = source?.usage;
    if (!usage) {
      return null;
    }
    return computeContextUsage({
      promptTokens: usage.prompt_tokens,
      completionTokens: usage.completion_tokens,
      cachedTokens: usage.cached_tokens,
      window: contextWindow,
      // The same message carries the build that produced it (U6): the ring's
      // popover reads its measured byte regions for the composition bar.
      promptBuild: source?.promptBuild ?? null,
    });
  }, [continuity.runState.messages, contextWindow]);
  // W3: a queued message has been loaded into the composer for replacement.
  // The next send revokes the original first; a failed revoke keeps both.
  const [editingQueuedMessageId, setEditingQueuedMessageId] = useState<string | null>(null);
  /**
   * §9.1: a home-surface send arms this before the new session's route lands.
   * The send fires once the catalog points at the session and its transcript
   * read has resolved, so an empty restore can never overwrite the message —
   * and it expires rather than landing on a session the user has since left.
   */
  const [pendingHomeSend, setPendingHomeSend] = useState<{
    workspaceId: string;
    sessionId: string;
    message: string;
    attachments: ProductMessageAttachmentRequest[];
    issuedAt: number;
    intent: number;
    version: number;
  } | null>(null);
  // §9.2: a submit attempted while the home send is blocked escalates the
  // persistent hint into an assertive inline message.
  const [homeOpenFailed, setHomeOpenFailed] = useState(false);
  const [homeSendAlerted, setHomeSendAlerted] = useState(false);
  // W5: the outcome of the last smart stop, shown once above the transcript.
  const [stopNotice, setStopNotice] = useState<string | null>(null);
  const [originalPrompt, setOriginalPrompt] = useState<string | null>(null);
  useEffect(() => {
    setOriginalPrompt(null);
    setStopNotice(null);
    setEditingQueuedMessageId(null);
  }, [activeSession?.id]);
  // R2b: the identity of every message that had already settled in the session
  // when the stop was pressed. The salvage marker is a fact about *this* run, so
  // the composer notice is derived against this boundary instead of against "the
  // session contains an aborted message" — a restored transcript may already
  // hold an older partial from a previous cancelled turn, and that must not pop
  // the notice on a refresh or a session switch.
  const [partialAbortBoundary, setPartialAbortBoundary] = useState<{
    sessionId: string;
    settled: ReadonlySet<string>;
  } | null>(null);
  // R7: which search surface is open. Both are overlays over the shell rather
  // than separate routes, so a hit can be located in the transcript behind them
  // and a refused term keeps the session the user was reading.
  const [searchOverlay, setSearchOverlay] = useState<"none" | "session" | "all">(
    "none",
  );
  // The transcript reveal request. The ledger `seq` a search hit carries is
  // resolved to the message identity the transcript renders before the request
  // is made, so the overlay reports "located" only for a message that exists.
  const [locateRequest, setLocateRequest] = useState<{
    messageId: string;
    requestId: number;
  } | null>(null);
  const locateRequestIdRef = useRef(0);
  const awaitingInitialRestore =
    routing.route.kind === "session" &&
    activeSession?.id === routing.route.sessionId &&
    continuity.restoreState.status === "idle";
  const transcriptRestoreState = awaitingInitialRestore
    ? ({ status: "loading", sessionId: activeSession.id } as const)
    : continuity.restoreState;

  /**
   * §5.1/§5.5: a session route that already resolves in the catalog keeps the
   * chat pane mounted while `catalog.active` catches up. The pane stack, the
   * settle veil and the composer own the switch; swapping the surface for a
   * route loader would throw away exactly the DOM retention exists to keep.
   */
  const routeSession =
    routing.route.kind === "session"
      ? findSession(server.catalog, routing.route.sessionId)
      : undefined;
  const displaySession = routeSession ?? activeSession;
  const displayWorkspace = routeSession
    ? (findWorkspace(server.catalog, routeSession.workspaceId) ?? activeWorkspace)
    : activeWorkspace;
  const readOnlyDelivery = displayWorkspace?.delivery
    ? isReadOnlyDelivery(displayWorkspace.delivery.status)
    : false;
  /** Fork/branch act on the catalog's active session: only while the route's
      session and the active pointer agree are they safe to offer. */
  const paneSettled =
    displaySession != null && displaySession.id === activeSession?.id;

  /**
   * §5.1: the last N visited sessions keep their transcript pane mounted. A
   * retained pane freezes the data it last rendered — the point of retention is
   * the DOM (scroll, disclosure, window state), not a second live feed. The
   * active pane always renders the live stream; a revisited pane goes back to
   * live the moment it is active again.
   */
  const activeTimeline = useMemo(
    () => selectTranscriptTimeline(continuity.runState),
    [continuity.runState],
  );
  const activeMessages = continuity.messages;
  const runKey = JSON.stringify([displayWorkspace?.id, displaySession?.id,
    continuity.runState.activeJobId, continuity.runState.activeRunId]);
  const interactions = paneSettled && transcriptRestoreState.status !== "loading"
    ? continuity.interactions : [];
  const [selection, setSelection] = useState<{ run: string; key: string } | null>(null);
  const selected = interactions.find((item) => selection?.run === runKey && item.key === selection.key)
    ?? interactions[0];
  useEffect(() => {
    if (selected && (selection?.run !== runKey || selection.key !== selected.key)) {
      setSelection({ run: runKey, key: selected.key });
    }
  }, [runKey, selected?.key, selection]);
  const phase = continuity.stopping ? { kind: "stopping" } as const
    : selected ? interactionPhase(selected) : continuity.activityPhase;
  const decisionLabel = (item: PendingInteraction) => activityPhaseLabel(interactionPhase(item), t);
  const dockFocus = useRef<"composer" | "decision" | null>(null);
  function goToDecision(key: string) {
    if ((mobileLayout && !inspectorCollapsed) || panelMaximized) panel.close();
    setSelection({ run: runKey, key });
    requestAnimationFrame(() => {
      composerDockRef.current?.querySelector<HTMLElement>(".decision-current .pending-interaction-slot")?.focus();
    });
  }
  const [paneOrder, setPaneOrder] = useState<string[]>([]);
  const paneDataRef = useRef(
    new Map<
      string,
      { timeline: TranscriptRunGroup[]; messages: ProductMessage[] }
    >(),
  );
  useEffect(() => {
    if (!displaySession || transcriptRestoreState.status === "loading") {
      // A restore in flight would write the emptied pre-load timeline over the
      // pane's retained snapshot, defeating the warm switch below.
      return;
    }
    paneDataRef.current.set(displaySession.id, {
      timeline: activeTimeline,
      messages: activeMessages,
    });
  }, [displaySession, activeTimeline, activeMessages, transcriptRestoreState.status]);
  useEffect(() => {
    if (!displaySession) {
      return;
    }
    setPaneOrder((current) => {
      const next = [
        displaySession.id,
        ...current.filter((id) => id !== displaySession.id),
      ].slice(0, RETAINED_TRANSCRIPT_PANES);
      return next.length === current.length &&
        next.every((id, index) => id === current[index])
        ? current
        : next;
    });
  }, [displaySession]);
  useEffect(() => {
    for (const id of [...paneDataRef.current.keys()]) {
      if (!paneOrder.includes(id)) {
        paneDataRef.current.delete(id);
      }
    }
  }, [paneOrder]);
  // The active session leads the list even before the ordering effect lands,
  // so a fresh switch never renders a frame with no visible pane.
  const paneIds = displaySession
    ? [
        displaySession.id,
        ...paneOrder.filter((id) => id !== displaySession.id),
      ].slice(0, RETAINED_TRANSCRIPT_PANES)
    : paneOrder;

  // §5.5: a cold switch veils the transcript while the restore is in flight;
  // the composer dock is never covered. A retained pane whose frozen content
  // is already on screen keeps showing it — the warm case is the point of
  // retention, and a veil over correct DOM would be noise.
  const restoring = transcriptRestoreState.status === "loading";
  const warmingPane =
    restoring &&
    (paneDataRef.current.get(displaySession?.id ?? "")?.timeline.length ?? 0) > 0;
  const sessionSwitching = restoring && !warmingPane;

  // §6: the composer docks over the transcript's bottom reserve. The
  // transcript reads the dock's measured height so the last row is never
  // parked underneath it.
  const composerDockRef = useRef<HTMLDivElement | null>(null);
  useLayoutEffect(() => {
    const dock = composerDockRef.current;
    if (!dock) return;
    const focused = document.activeElement;
    if (selected && (focused?.closest(".chat-composer, .composer-queue") ||
        (dockFocus.current && focused === document.body))) {
      dock.querySelector<HTMLElement>(".decision-current .pending-interaction-slot")?.focus();
    } else if (!selected && dockFocus.current === "decision") {
      dockFocus.current = null;
      if (focused === document.body || dock.contains(focused)) composerRef.current?.focus();
    }
  }, [runKey, selected?.key]);
  // The dock only mounts once a session route resolves. Re-running on that flag
  // (rather than `[]`) is what lets this effect actually observe the dock —
  // with an empty dep list it fires before the dock exists and never retries,
  // leaving --composer-dock-height unset and the last transcript row parked
  // under the composer.
  const composerDockMounted = Boolean(displaySession && displayWorkspace);
  useEffect(() => {
    if (!composerDockMounted) {
      return;
    }
    const dock = composerDockRef.current;
    const pane = dock?.closest(".chat-pane");
    if (!dock || !(pane instanceof HTMLElement)) {
      return;
    }
    const stack = dock.querySelector<HTMLElement>(".composer-stack");
    const write = () => {
      // Keep popovers free to extend past the dock until its content actually
      // exceeds the pane. At that point the stop control sticks inside it.
      dock.toggleAttribute("data-overflow", !dock.dataset.pending && !!stack && stack.offsetHeight > dock.clientHeight);
      pane.style.setProperty(
        "--composer-dock-height",
        dock.dataset.pending ? "0px" : `${Math.ceil(dock.getBoundingClientRect().height)}px`,
      );
    };
    write();
    const observer = new ResizeObserver(write);
    observer.observe(dock);
    if (stack) observer.observe(stack);
    return () => {
      observer.disconnect();
      pane.style.removeProperty("--composer-dock-height");
    };
  }, [composerDockMounted, Boolean(selected)]);
  const composerPrerequisiteUnavailable =
    awaitingInitialRestore ||
    continuity.restoreState.status === "loading" ||
    continuity.restoreState.status === "error" ||
    server.sessionModelConfigLoading ||
    server.sessionModelConfig === null ||
    routing.routeError !== null;
  /**
   * A re-read of the session already on screen pauses the send, not the composer.
   *
   * The reader keeps typing and attaching while it runs, and a send pressed in
   * that window is deferred by the composer rather than swallowed. Locking the
   * whole surface for a re-read is what made a `Control+Enter` right after a stop
   * do nothing: the disabled textarea never received the keystroke at all. An
   * initial restore, an error, missing session settings, and a route error still
   * lock it, because there is no transcript to bind a send to.
   */
  const composerSendPaused =
    !awaitingInitialRestore && continuity.restoreState.status === "loading";
  const composerDisabled =
    readOnlyDelivery || (composerPrerequisiteUnavailable && !composerSendPaused);
  const controlAvailable =
    !composerPrerequisiteUnavailable &&
    activeSession !== undefined &&
    activeSession !== null &&
    (busy ||
      activeSession.status === "running" ||
      activeSession.status === "needs_attention");
  const forkAvailable =
    !displayWorkspace?.delivery &&
    activeSession?.status === "idle" &&
    Boolean(activeSession.activeRunId) &&
    !server.catalogMutationBusy;
  const composerDisabledReason = readOnlyDelivery
    ? t("delivery.worktree.readOnly")
    : awaitingInitialRestore
    ? t("chat.disabledRestoring")
    : continuity.restoreState.status === "loading"
      ? t("chat.disabledRestoring")
    : continuity.restoreState.status === "error"
      ? t("chat.disabledRestoreError")
      : server.sessionModelConfigLoading || server.sessionModelConfig === null
        ? t("chat.disabledSettings")
      : routing.routeError
              ? t("chat.disabledRoute")
              : undefined;

  // R2b: a stop that salvaged a partial reply says so near the composer once the
  // run is no longer busy. Only an assistant message that arrived *after* the
  // recorded boundary and carries both the runtime's `aborted` marker and text
  // counts, so a stop that kept nothing keeps behaving exactly as before, and a
  // restored history never fires the notice on its own.
  useEffect(() => {
    if (partialAbortBoundary === null) {
      return;
    }
    if (activeSession?.id !== partialAbortBoundary.sessionId) {
      // The stop belonged to another session: drop it instead of judging a
      // transcript it was never taken against.
      setPartialAbortBoundary(null);
      return;
    }
    if (busy) {
      return;
    }
    if (
      salvagedPartialAfter(
        continuity.runState.messages,
        partialAbortBoundary.settled,
      ) !== null
    ) {
      setStopNotice(t("chat.smartStopPartialAbort"));
      setPartialAbortBoundary(null);
    }
  }, [
    activeSession?.id,
    busy,
    continuity.runState.messages,
    partialAbortBoundary,
    t,
  ]);

  function cancelPeekClose() {
    if (peekCloseTimerRef.current !== null) {
      window.clearTimeout(peekCloseTimerRef.current);
      peekCloseTimerRef.current = null;
    }
  }

  /** The pointer reached the edge: show the rail without taking focus. */
  function openWorkspacePeek() {
    cancelPeekClose();
    setWorkspacePeek(true);
  }

  /** The pointer left: hide shortly after, so crossing a gap does not flicker. */
  function schedulePeekClose() {
    cancelPeekClose();
    peekCloseTimerRef.current = window.setTimeout(() => {
      peekCloseTimerRef.current = null;
      setWorkspacePeek(false);
    }, SIDEBAR_OVERLAY_CLOSE_DELAY_MS);
  }

  function closeWorkspaceDrawer() {
    cancelPeekClose();
    setWorkspacePeek(false);
    setWorkspaceOpen(false);
    window.requestAnimationFrame(() => workspaceButtonRef.current?.focus());
  }

  // A pending peek timer must not outlive the shell.
  useEffect(() => cancelPeekClose, []);

  // The zone summons the rail under a stationary pointer, and a pointer that
  // never moved into the rail may never raise pointerenter/pointerleave for it
  // (the browser's recorded hit target is still the zone). While a peek is
  // open, track the pointer position itself: inside the rail cancels the
  // pending hide, anywhere else arms it.
  useEffect(() => {
    if (!workspacePeek) {
      return;
    }
    const onPointerMove = (event: PointerEvent) => {
      const target = event.target as HTMLElement | null;
      if (target?.closest(".product-sidebar")) {
        cancelPeekClose();
      } else {
        schedulePeekClose();
      }
    };
    document.addEventListener("pointermove", onPointerMove);
    return () => document.removeEventListener("pointermove", onPointerMove);
  }, [workspacePeek]);

  // Reveal-while-scrolling for every scroller in the shell (`data-scrolling`):
  // one capture-phase listener at the root, marking whichever element scrolled
  // and clearing the mark once it has been quiet.
  useEffect(() => installScrollbarReveal(document), []);

  // Running indicators (status dots, spinners) tick on one shared compositor
  // beat instead of independent CSS animations; a no-op under reduced motion,
  // where the stylesheet's static rendering is the intended output. The shell
  // is client-only ("use client"), so `document` always exists here.
  useEffect(() => installLiveAnimations(document), []);

  function closeInspector() {
    panel.close();
  }

  function homeIdentity(workspaceId: string) {
    return { workspaceId, productSessionId: HOME_COMPOSER_SESSION };
  }

  function selectHomeWorkspace(workspaceId: string) {
    setHomeOpenFailed(false);
    if (!displayWorkspace) {
      const source = homeIdentity("");
      const draft = draftStore.getSnapshot(source);
      if (draft.text || draft.pastes.length) {
        draftStore.moveDraft(source, homeIdentity(workspaceId), draft.version);
      }
    }
    routing.selectHomeWorkspace(workspaceId);
  }

  async function handleOpenWorkspace(path: string, kind: WorkspaceKind, selectOnly = false) {
    const activeBefore = { ...server.catalogRef.current.active };
    const navigationIntent = routing.captureNavigationIntent();
    setHomeOpenFailed(false);
    const target = await server.openWorkspace(path, kind, selectOnly);
    if (selectOnly && !target && routing.isNavigationIntentCurrent(navigationIntent)) setHomeOpenFailed(true);
    const activeNow = server.catalogRef.current.active;
    if (
      target &&
      routing.isNavigationIntentCurrent(navigationIntent) &&
      activeNow.workspaceId === activeBefore.workspaceId &&
      activeNow.sessionId === activeBefore.sessionId
    ) {
      if (target.sessionId) routing.navigateSession(target.workspaceId, target.sessionId);
      else selectHomeWorkspace(target.workspaceId);
      setWorkspaceOpen(false);
    }
  }

  async function handleOpenDeliverySession(sessionId: string, registeredWorkspaceId?: string) {
    const navigationIntent = routing.captureNavigationIntent();
    try {
      const workspaceId = registeredWorkspaceId ??
        (await deliveryClient.getSessionDeliveryWorktree(sessionId)).worktree.workspace_id;
      if (!routing.isNavigationIntentCurrent(navigationIntent)) return;
      const loaded = await server.loadDeliverySession(workspaceId, sessionId);
      if (!routing.isNavigationIntentCurrent(navigationIntent)) return;
      if (loaded) {
        routing.navigateSession(workspaceId, sessionId);
        setWorkspaceOpen(false);
        return;
      }
    } catch {
      if (!routing.isNavigationIntentCurrent(navigationIntent)) return;
    }
    toast.notify({ kind: "error", message: t("delivery.actionFailed") });
  }

  async function handleNewSession(requestedWorkspaceId: string) {
    const workspace = findWorkspace(server.catalogRef.current, requestedWorkspaceId);
    const workspaceId = workspace?.delivery?.origin_workspace_id ?? requestedWorkspaceId;
    const activeBefore = { ...server.catalogRef.current.active };
    const navigationIntent = routing.captureNavigationIntent();
    const session = await server.createSession(workspaceId);
    const activeNow = server.catalogRef.current.active;
    if (
      session &&
      routing.isNavigationIntentCurrent(navigationIntent) &&
      activeNow.workspaceId === activeBefore.workspaceId &&
      activeNow.sessionId === activeBefore.sessionId
    ) {
      routing.navigateSession(workspaceId, session.id);
      setWorkspaceOpen(false);
    }
  }

  /**
   * §9.1: the home composer's send is a session creation followed by the send
   * itself. The message is armed for the session before navigation begins, so
   * the route change and the send stay one gesture — the pending effect below
   * fires it once the new session is focused and restored.
   */
  async function handleHomeSend(
    message: string,
    attachments: ProductMessageAttachmentRequest[],
  ): Promise<boolean> {
    const workspace = displayWorkspace;
    if (!workspace) {
      setHomeSendAlerted(true);
      return false;
    }
    const activeBefore = { ...server.catalogRef.current.active };
    const navigationIntent = routing.captureNavigationIntent();
    const source = homeIdentity(workspace.id);
    const version = draftStore.getSnapshot(source).version;
    const session = await server.createSession(workspace.id);
    const activeNow = server.catalogRef.current.active;
    if (
      !session ||
      !routing.isNavigationIntentCurrent(navigationIntent) ||
      activeNow.workspaceId !== activeBefore.workspaceId ||
      activeNow.sessionId !== activeBefore.sessionId
    ) {
      return false;
    }
    const destination = { workspaceId: workspace.id, productSessionId: session.id };
    if (!draftStore.moveDraft(source, destination, version)) return false;
    routing.navigateSession(workspace.id, session.id);
    setPendingHomeSend({
      workspaceId: workspace.id,
      sessionId: session.id,
      message,
      attachments,
      issuedAt: Date.now(),
      intent: routing.captureNavigationIntent(),
      version: draftStore.getSnapshot(destination).version,
    });
    // The session now owns the draft. Acceptance is recorded only by its submission.
    return false;
  }

  /**
   * Suggestion chips (design §9.1): one root listing feeds the heuristic; the
   * result goes into the home composer's draft and focuses it — never sends.
   * Fails closed: an unreadable listing reports `null` and no chips render.
   */
  const listHomeRootFiles = useCallback(
    async (workspaceId: string): Promise<readonly string[] | null> => {
      try {
        const response = await server.productClient.listWorkspaceFiles(
          workspaceId,
          { limit: HOME_SUGGESTION_SCAN_LIMIT },
        );
        return response.entries.map((entry) => entry.path);
      } catch {
        return null;
      }
    },
    [server.productClient],
  );

  function handleHomeSuggestion(prompt: string) {
    draftStore.setText(
      {
        workspaceId: displayWorkspace?.id ?? "",
        productSessionId: HOME_COMPOSER_SESSION,
      },
      prompt,
    );
    composerRef.current?.focus();
  }

  /**
   * U15: a predicted follow-up fills the session composer's own draft — the
   * session binding, not the home one — and focuses it. Never sends; sends
   * stay explicit like every other suggestion row.
   */
  function handleSessionSuggestion(prompt: string) {
    draftStore.setText(
      {
        workspaceId: displayWorkspace?.id ?? "",
        productSessionId: displaySession?.id ?? "",
      },
      prompt,
    );
    composerRef.current?.focus();
  }

  // §9.2: the home send is blocked when there is nowhere to land it or no
  // satisfiable provider selection — the surface renders the matching hint
  // and the direct action that resolves it.
  const homeModelBlocked =
    providerSelectionProblem(server.selection, server.profiles) !== null;
  const homeDemoMode = isDemoModel(server.selection, server.profiles);
  const homeSendBlocked = !displayWorkspace || homeModelBlocked;
  const homeSendBlock = !displayWorkspace
    ? {
        reason: t("home.noWorkspaceHint"),
        action: "workspace" as const,
        alerted: homeSendAlerted,
      }
    : homeModelBlocked
      ? {
          reason: t("home.modelRequired"),
          action: "providers" as const,
          alerted: homeSendAlerted,
        }
      : null;
  useEffect(() => {
    if (!homeSendBlocked) {
      setHomeSendAlerted(false);
    }
  }, [homeSendBlocked]);

  useEffect(() => {
    const pending = pendingHomeSend;
    if (!pending) return;
    const identity = { workspaceId: pending.workspaceId, productSessionId: pending.sessionId };
    const draft = draftStore.getSnapshot(identity);
    const remaining = HOME_SEND_WINDOW_MS - (Date.now() - pending.issuedAt);
    if (remaining <= 0 || !routing.isNavigationIntentCurrent(pending.intent) ||
        draft.version !== pending.version || routing.routeError) {
      setPendingHomeSend(null);
      return;
    }
    const restore = continuity.restoreState;
    if (routing.route.kind === "session" && routing.route.sessionId === pending.sessionId &&
        activeSession?.id === pending.sessionId && activeSession.workspaceId === pending.workspaceId &&
        restore.status !== "idle" && restore.sessionId === pending.sessionId && restore.status !== "loading") {
      if (restore.status !== "complete" || readOnlyDelivery || busy) {
        setPendingHomeSend(null);
        return;
      }
      if (server.sessionModelConfig?.sessionId === pending.sessionId && !server.sessionModelConfigLoading) {
        setPendingHomeSend(null);
        void draftStore.submit(identity, () => continuity.send(pending.message, pending.attachments), draft.pastes);
        return;
      }
    }
    const timer = window.setTimeout(() => setPendingHomeSend(null), remaining);
    return () => window.clearTimeout(timer);
  }, [pendingHomeSend, activeSession, continuity.restoreState, continuity.send, routing.route,
    routing.routeError, routing.isNavigationIntentCurrent, draftStore, busy, readOnlyDelivery,
    server.sessionModelConfig, server.sessionModelConfigLoading]);

  async function handleForkSession() {
    if (!activeWorkspace || !activeSession) {
      return;
    }
    const activeBefore = { ...server.catalogRef.current.active };
    const navigationIntent = routing.captureNavigationIntent();
    const child = await server.forkSession(activeSession.id);
    const activeNow = server.catalogRef.current.active;
    if (child === null) {
      // The reason is already on screen as a shell alert; do not say it twice.
      return;
    }
    toast.notify({
      kind: "success",
      message: t("toast.forkCreated", { title: child.title }),
    });
    if (
      routing.isNavigationIntentCurrent(navigationIntent) &&
      activeNow.workspaceId === activeBefore.workspaceId &&
      activeNow.sessionId === activeBefore.sessionId
    ) {
      routing.navigateSession(activeWorkspace.id, child.id);
    }
  }

  async function handleRemoveWorkspace(workspaceId: string) {
    try {
      await removeWorkspaceAndLeaveIfActive(workspaceId);
    } catch {
      // The state hook exposes the failure through catalogError.
    }
  }

  /**
   * §7.3 row menu "Branch": forks any idle session at its latest turn — the
   * same path the transcript fork button takes, generalized to an arbitrary
   * row instead of the active session.
   */
  async function handleBranchSession(sessionId: string) {
    const parent = server.catalogRef.current.sessions.find(
      (session) => session.id === sessionId,
    );
    if (!parent) {
      return;
    }
    const activeBefore = { ...server.catalogRef.current.active };
    const navigationIntent = routing.captureNavigationIntent();
    const child = await server.forkSession(sessionId);
    const activeNow = server.catalogRef.current.active;
    if (child === null) {
      // The reason is already on screen as a shell alert; do not say it twice.
      return;
    }
    toast.notify({
      kind: "success",
      message: t("toast.forkCreated", { title: child.title }),
    });
    if (
      routing.isNavigationIntentCurrent(navigationIntent) &&
      activeNow.workspaceId === activeBefore.workspaceId &&
      activeNow.sessionId === activeBefore.sessionId
    ) {
      routing.navigateSession(parent.workspaceId, child.id);
    }
  }

  /**
   * §7.3 row menu "Delete": the rail arms first; this runs once armed. A
   * removed active session leaves the conversation pointing at nothing, so the
   * route falls back to its workspace — the workspace's next session, or its
   * empty surface.
   */
  async function handleDeleteSession(sessionId: string): Promise<boolean> {
    const session = server.catalogRef.current.sessions.find(
      (item) => item.id === sessionId,
    );
    let wasActive: boolean;
    try {
      wasActive = await server.deleteSession(sessionId);
    } catch {
      // The state hook exposes the failure through catalogError.
      return false;
    }
    if (wasActive && session) {
      routing.navigateWorkspace(session.workspaceId);
    }
    return true;
  }

  /** §7.3 project menu "Open in file manager" — Desktop host only. */
  function handleRevealWorkspace(workspaceId: string) {
    const workspace = server.catalogRef.current.workspaces.find(
      (item) => item.id === workspaceId,
    );
    if (!workspace) {
      return;
    }
    void revealDesktopPath(workspace.rootPath).catch(() => {
      toast.notify({
        kind: "error",
        message: t("toast.revealFailed"),
      });
    });
  }

  function composerDraftIdentity() {
    if (!activeWorkspace || !activeSession) {
      return null;
    }
    return { workspaceId: activeWorkspace.id, productSessionId: activeSession.id };
  }

  function writeComposerDraft(text: string) {
    const identity = composerDraftIdentity();
    if (identity === null) {
      return;
    }
    draftStore.setText(identity, text);
  }

  function handleEditQueuedMessage(messageId: string, content: string) {
    writeComposerDraft(content);
    setEditingQueuedMessageId(messageId);
    composerRef.current?.focus();
  }

  /**
   * U10: persist a note on the captured transcript selection. The selection
   * arrived already scoped to one entry, so this is one create call plus a
   * list refresh inside the hook — no client-side patch that could drift.
   */
  async function handleCreateAnnotation(
    selection: QuoteSelection,
    note: string,
  ) {
    const ok = await messageAnnotations.create(selection, note);
    if (!ok) {
      setStopNotice(t("chat.annotation.failed"));
    }
  }

  async function handleDeleteAnnotation(annotation: QuoteAnnotation) {
    const ok = await messageAnnotations.remove(annotation);
    if (!ok) {
      setStopNotice(t("chat.annotation.deleteFailed"));
    }
  }

  /**
   * "Send as question" fills the composer with the `> ` quote lines + the note
   * and focuses it — never sends. The armed ref records the exact text so the
   * send path can resolve the annotation only when this exact draft is what
   * actually left.
   */
  function handleSendAnnotationAsQuestion(annotation: QuoteAnnotation) {
    const draft = annotationDraftText(annotation);
    writeComposerDraft(draft);
    armedAnnotationRef.current = activeSession
      ? { annotationId: annotation.id, sessionId: activeSession.id, draft }
      : null;
    composerRef.current?.focus();
  }

  /**
   * R4: one atomic reorder per adjacent move.
   *
   * The endpoint takes the session's *whole* successor queue and refuses a stale
   * or partial list instead of merging it, so the client sends the queue it can
   * see with the two neighbours exchanged. Nothing is revoked or recreated, so a
   * refusal loses no message; it only means the server's order — which the
   * client then shows — differs from the one that was assumed.
   */
  async function handleMoveQueuedMessage(messageId: string, direction: "up" | "down") {
    const ordered = reorderedQueueIds(continuity.messages, messageId, direction);
    if (ordered === null) {
      setStopNotice(t("chat.queueReorderUnavailable"));
      return;
    }
    const result = await continuity.reorderMessages(ordered);
    if (!result.ok) {
      setStopNotice(t("chat.queueMoveRejected"));
    }
  }

  /**
   * R4: one queued message, two explicit delivery intents. Neither is a default
   * the other can be mistaken for, and the interrupt says it interrupts.
   */
  async function handlePromoteQueuedMessage(
    messageId: string,
    delivery: ProductMessageDelivery,
  ) {
    const result = await continuity.promoteMessage(messageId, delivery);
    if (!result.ok && delivery !== "current_run") setStopNotice(t("chat.promoteFailed"));
  }

  async function handleSendWithQueueEdit(
    message: string,
    attachments: ProductMessageAttachmentRequest[],
    delivery?: ProductMessageDelivery,
    options?: ComposerSendOptions,
  ): Promise<boolean> {
    if (editingQueuedMessageId) {
      const revoked = await continuity.revokeMessage(editingQueuedMessageId);
      if (!revoked) return false;
      setEditingQueuedMessageId(null);
    }
    const accepted = await continuity.send(message, attachments, delivery, options);
    if (server.catalogRef.current.active.sessionId !== activeSession?.id) return accepted;
    if (editingQueuedMessageId && !accepted) setStopNotice(t("chat.queueReplaceFailed"));
    // U10: a send whose text is still the armed annotation draft marks that
    // annotation resolved with the durable message the send produced. The
    // marker is display metadata — a lookup or PATCH failure is swallowed so a
    // send is never reported lost over annotation bookkeeping.
    if (accepted && armedAnnotationRef.current !== null) {
      const armed = armedAnnotationRef.current;
      armedAnnotationRef.current = null;
      if (message.trim() === armed.draft.trim()) {
        void server.productClient
          .listMessages(armed.sessionId, { limit: 1 })
          .then((page) => {
            const messageId = page.messages.at(-1)?.id;
            if (!messageId) {
              return;
            }
            return server.productClient.updateMessageAnnotation(
              armed.sessionId,
              armed.annotationId,
              { resolved_message_id: messageId },
            );
          })
          .then(() => messageAnnotations.refresh())
          .catch(() => undefined);
      }
    } else if (accepted) {
      armedAnnotationRef.current = null;
    }
    return accepted;
  }

  /**
   * R8/F13: an attachment is uploaded before the message exists, because the
   * message carries a reference to bytes the server has already verified. The
   * upload is session-scoped, so a session switch during the upload makes the
   * response irrelevant — the composer that owned the row is gone.
   */
  function handleUploadAttachment(
    file: File,
    name: string,
  ): Promise<ProductAttachmentUpload> {
    const sessionId = server.catalogRef.current.active.sessionId;
    if (!sessionId) {
      return Promise.reject(new Error("Open a workspace and session first."));
    }
    return server.productClient.uploadAttachment(sessionId, file, { name });
  }

  /** Re-validates one reference a draft restore brought back. */
  async function handleProbeAttachment(attachmentId: string): Promise<void> {
    const sessionId = server.catalogRef.current.active.sessionId;
    if (!sessionId) {
      return;
    }
    await server.productClient.probeAttachment(sessionId, attachmentId);
  }

  /**
   * Transcript attachment bytes, fetched through the client so the Desktop
   * bearer token is applied. The identity is stable per session, because a
   * transcript row fetches once and must not re-fetch on every shell render.
   */
  const handleLoadAttachment = useCallback(
    (attachmentId: string): Promise<Blob> =>
      server.productClient.fetchAttachment(activeSessionId ?? "", attachmentId),
    [activeSessionId, server.productClient],
  );

  async function handleCancelRun(
    hasDraftExtras: () => boolean,
    submission: Promise<boolean> | null,
  ) {
    const identity = composerDraftIdentity();
    if (!identity || continuity.stopping) return;
    setStopNotice(null);
    setOriginalPrompt(null);
    const before = draftStore.getSnapshot(identity);
    const group = activeTimeline.find((item) => item.runId === continuity.runState.activeRunId);
    const restorable = lastRestorableUserMessage(group?.items ?? []);
    setPartialAbortBoundary(restorable ? null : {
      sessionId: identity.productSessionId,
      settled: stopBoundary(continuity.runState.messages),
    });
    const cancelled = await continuity.cancel();
    if (!cancelled || !restorable) return;
    const accepted = submission ? await submission : false;
    if (server.catalogRef.current.active.sessionId !== identity.productSessionId) return;
    const current = draftStore.getSnapshot(identity);
    // A send can expose its running job before the composer has cleared the
    // submitted draft. Only that clear is permitted to advance the version.
    const expectedVersion = accepted && before.submitting ? before.version + 1 : before.version;
    if (current.text || current.pastes.length || current.submitting || hasDraftExtras() || current.version !== expectedVersion) {
      setOriginalPrompt(restorable.message.content);
      setStopNotice(t("chat.draftKept"));
      return;
    }
    const sentSnapshot = current.lastSend ?? before.lastSend;
    if (sentSnapshot) {
      draftStore.restoreLastSend(identity, sentSnapshot);
      setStopNotice(t("chat.smartStopRestoredSnapshot"));
    } else {
      draftStore.restore(identity, restorable.message.content);
      setStopNotice(t("chat.smartStopRestored"));
    }
  }

  function handleEditTranscriptMessage(content: string) {
    writeComposerDraft(content);
    composerRef.current?.focus();
  }


  function handleRetryMessage(content: string) {
    void continuity.send(content);
  }

  // useCallback: the composer runs its file-menu effect off this reference —
  // an unstable one would re-fire the effect on every stream-driven render.
  const findComposerFiles = useCallback(
    async (query: string): Promise<ComposerFileSuggestion[]> => {
      if (!activeWorkspace) {
        return [];
      }
      const response = await server.productClient.listWorkspaceFiles(
        activeWorkspace.id,
        { prefix: query, limit: COMPOSER_FILE_SOURCE_LIMIT },
      );
      return response.entries
        .slice(0, COMPOSER_FILE_SOURCE_LIMIT)
        .map((entry) => ({
          path: entry.path,
          directory: entry.kind === "directory",
        }));
    },
    [activeWorkspace, server.productClient],
  );

  /**
   * The composer's slash menu shares the command palette's actions instead of
   * growing a second registry: shortcuts that make sense while typing, the
   * settings sections, and the theme toggle.
   */
  const composerCommands = useMemo<ComposerCommand[]>(() => {
    const commands: ComposerCommand[] = [];
    if (activeWorkspace && activeSession) {
      commands.push({
        id: "plan",
        label: t("chat.planSlashCommand"),
        insertText: "/plan ",
        run: () => composerRef.current?.focus(),
      });
    }
    if (activeWorkspace && !server.catalogMutationBusy) {
      commands.push({
        id: "new-session",
        label: t("commandPalette.actionNewSession"),
        run: () => void handleNewSession(activeWorkspace.id),
      });
    }
    if (activeWorkspace && activeSession) {
      commands.push({
        id: "toggle-inspector",
        label: t("commandPalette.actionToggleInspector"),
        run: () => panel.toggle(),
      });
    }
    commands.push({
      id: "open-settings",
      label: t("commandPalette.actionOpenSettings"),
      run: () => routing.openSettings("general"),
    });
    for (const section of VISIBLE_SETTINGS_SECTIONS) {
      commands.push({
        id: `settings:${section.id}`,
        label: t(SETTINGS_SECTION_COPY_KEYS[section.id]),
        run: () => routing.openSettings(section.id),
      });
    }
    commands.push({
      id: "toggle-theme",
      label: t("commandPalette.actionToggleTheme"),
      run: () => server.changeTheme(server.theme === "dark" ? "light" : "dark"),
    });
    return commands;
    // The handler closures read live state; the label list is what is memoized.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeWorkspace?.id, activeSession?.id, server.catalogMutationBusy, server.theme, t]);

  async function removeWorkspaceAndLeaveIfActive(workspaceId: string) {
    const navigationIntent = routing.captureNavigationIntent();
    if (
      (await server.removeWorkspace(workspaceId)) &&
      routing.isNavigationIntentCurrent(navigationIntent)
    ) {
      continuity.leaveSession();
      routing.returnHome();
    }
  }

  /**
   * One implementation of "what a shortcut does", shared by the global key
   * listener and the command palette so the two can never drift.
   */
  function runShortcut(action: KeyboardShortcutActionId): boolean {
    switch (action) {
      case "focus-composer":
        if (selected && !routing.viewSettings) {
          goToDecision(selected.key);
          return true;
        }
        if (routing.viewSettings || composerDisabled || !composerRef.current) {
          return false;
        }
        composerRef.current.focus();
        return true;
      case "new-session":
        if (!activeWorkspace || server.catalogMutationBusy) {
          return false;
        }
        void handleNewSession(activeWorkspace.id);
        return true;
      case "open-settings":
        routing.openSettings("general");
        return true;
      case "toggle-inspector":
        if (routing.viewSettings || !activeWorkspace || !activeSession) {
          return false;
        }
        panel.toggle();
        return true;
      case "open-command-palette":
        setCommandOpen((open) => !open);
        return true;
    }
  }

  useEffect(() => {
    function handleShortcut(event: KeyboardEvent) {
      // The cheat sheet is not a bindable action, so `?` is matched here rather
      // than inside `matchKeyboardShortcut`: Shift+/ on a US layout reports
      // `event.key === "?"` and must not fire while typing in the composer.
      if (
        event.key === "?" &&
        !event.defaultPrevented &&
        !event.repeat &&
        !event.isComposing &&
        !isEditableShortcutTarget(event.target)
      ) {
        event.preventDefault();
        setShortcutHelpOpen((open) => !open);
        return;
      }
      const shortcut = matchKeyboardShortcut(event, keybindingOverridesRef.current);
      if (!shortcut) {
        return;
      }
      if (runShortcut(shortcut.action)) {
        event.preventDefault();
      }
    }

    document.addEventListener("keydown", handleShortcut);
    return () => document.removeEventListener("keydown", handleShortcut);
  }, [
    activeSession,
    activeWorkspace,
    composerDisabled,
    keybindingOverridesRef,
    routing,
    server.catalogMutationBusy,
    panel,
  ]);

  // The cheat sheet's rows re-resolve whenever the stored overrides or the
  // send-key preference change, so a re-bound chord is shown as it actually is.
  const shortcutHelpGroups = useMemo(
    () => buildShortcutHelpGroups(keybindingOverrides, sendKey),
    [keybindingOverrides, sendKey],
  );

  const commandLabels = useMemo<CommandPaletteLabels>(
    () => ({
      title: t("commandPalette.title"),
      placeholder: t("commandPalette.placeholder"),
      empty: t("commandPalette.empty"),
      groups: {
        actions: t("commandPalette.groupActions"),
        workspaces: t("commandPalette.groupWorkspaces"),
        sessions: t("commandPalette.groupSessions"),
        settings: t("commandPalette.groupSettings"),
      },
    }),
    [t],
  );

  // Entries are data, so the palette stays a pure view and this is the only place
  // that knows how to build them from the catalog and the shortcut registry.
  const commandEntries = useMemo<CommandPaletteEntry[]>(() => {
    const actionTitles: Record<KeyboardShortcutActionId, string> = {
      "focus-composer": t("commandPalette.actionFocusComposer"),
      "new-session": t("commandPalette.actionNewSession"),
      "open-settings": t("commandPalette.actionOpenSettings"),
      "toggle-inspector": t("commandPalette.actionToggleInspector"),
      "open-command-palette": t("commandPalette.title"),
    };
    const entries: CommandPaletteEntry[] = [];

    for (const descriptor of KEYBOARD_SHORTCUTS) {
      // The palette is not an entry inside itself.
      if (descriptor.action === "open-command-palette") {
        continue;
      }
      const unavailable =
        descriptor.action === "new-session" && !activeWorkspace
          ? t("commandPalette.unavailableNoWorkspace")
          : descriptor.action === "toggle-inspector" &&
              (!activeWorkspace || !activeSession)
            ? t("commandPalette.unavailableNoSession")
            : descriptor.action === "focus-composer" &&
                (routing.viewSettings || composerDisabled)
              ? t("commandPalette.unavailableComposer")
              : undefined;
      entries.push({
        id: `action:${descriptor.action}`,
        groupKey: "actions",
        title: actionTitles[descriptor.action],
        subtitle: descriptor.display,
        // A command that cannot run right now is shown and disabled rather than
        // dropped: "it is not here" is a worse answer than "not yet".
        disabled: unavailable !== undefined,
        disabledReason: unavailable,
        order: entries.length,
        action: { kind: "shortcut", action: descriptor.action },
      });
    }
    entries.push({
      id: "action:toggle-theme",
      groupKey: "actions",
      title: t("commandPalette.actionToggleTheme"),
      order: entries.length,
      action: { kind: "toggle-theme" },
    });
    entries.push({
      id: "action:keyboard-shortcuts",
      groupKey: "actions",
      title: t("commandPalette.actionKeyboardShortcuts"),
      subtitle: "?",
      order: entries.length,
      action: { kind: "keyboard-shortcuts" },
    });
    entries.push({
      id: "action:manage-sessions",
      groupKey: "actions",
      title: t("commandPalette.actionManageSessions"),
      order: entries.length,
      action: { kind: "manage-sessions" },
    });
    // R7: the search surfaces are commands, not a result list inside the
    // palette. A bounded page, a refused term and a missing session each need a
    // state of their own, so the palette only opens the surface that can show
    // them honestly.
    entries.push({
      id: "action:search-session-messages",
      groupKey: "actions",
      title: t("commandPalette.actionSearchSessionMessages"),
      disabled: activeSession === undefined,
      disabledReason:
        activeSession === undefined
          ? t("commandPalette.unavailableNoSession")
          : undefined,
      order: entries.length,
      action: { kind: "search-session-messages" },
    });
    entries.push({
      id: "action:search-all",
      groupKey: "actions",
      title: t("commandPalette.actionSearchAll"),
      // The unified search can still run a workspace-scoped term with no session
      // open; only a shell with no workspace at all has nothing to search.
      disabled: activeWorkspace === undefined && activeSession === undefined,
      disabledReason:
        activeWorkspace === undefined && activeSession === undefined
          ? t("commandPalette.unavailableNoWorkspace")
          : undefined,
      order: entries.length,
      action: { kind: "search-all" },
    });

    workspaces.forEach((workspace, index) => {
      entries.push({
        id: `workspace:${workspace.id}`,
        groupKey: "workspaces",
        title: workspace.displayName,
        subtitle: formatDisplayPath(workspace.rootPath),
        order: index,
        action: { kind: "open-workspace", workspaceId: workspace.id },
      });
    });

    const workspaceNames = new Map(
      server.catalog.workspaces.map((workspace) => [
        workspace.id,
        workspace.displayName,
      ]),
    );
    server.catalog.sessions.forEach((session, index) => {
      entries.push({
        id: `session:${session.id}`,
        groupKey: "sessions",
        title: session.title,
        subtitle: sessionSubtitle(
          session,
          workspaceNames.get(session.workspaceId) ?? "",
          t,
        ),
        order: index,
        action: {
          kind: "open-session",
          workspaceId: session.workspaceId,
          sessionId: session.id,
        },
      });
    });

    VISIBLE_SETTINGS_SECTIONS.forEach((section, index) => {
      entries.push({
        id: `settings:${section.id}`,
        groupKey: "settings",
        title: t(SETTINGS_SECTION_COPY_KEYS[section.id]),
        order: index,
        action: { kind: "open-settings-section", section: section.id },
      });
    });

    return entries;
  }, [
    activeSession,
    activeWorkspace,
    composerDisabled,
    routing.viewSettings,
    server.catalog,
    t,
    workspaces,
  ]);

  /** The single place that turns a palette action into navigation or a command. */
  function handleCommandAction(action: CommandPaletteAction) {
    switch (action.kind) {
      case "shortcut":
        runShortcut(action.action);
        return;
      case "toggle-theme":
        server.changeTheme(server.theme === "dark" ? "light" : "dark");
        return;
      case "open-settings-section":
        routing.openSettings(action.section);
        return;
      case "open-workspace":
        routing.navigateWorkspace(action.workspaceId);
        return;
      case "open-session":
        routing.navigateSession(action.workspaceId, action.sessionId);
        return;
      case "search-session-messages":
        setSearchOverlay("session");
        return;
      case "search-all":
        setSearchOverlay("all");
        return;
      case "keyboard-shortcuts":
        setShortcutHelpOpen(true);
        return;
      case "manage-sessions":
        setManageSessionsOpen(true);
        return;
    }
  }

  /**
   * R7: reveal a search hit's message in the open transcript.
   *
   * A hit's ledger sequence is not a transcript identity, so it is resolved
   * through the run the message was delivered to before anything is claimed: a
   * sequence the ledger does not hold, a message still queued without a run, or a
   * run the loaded projection does not hold are all reported as `not_loaded`
   * instead of a jump that never happened. The transcript then does the reveal
   * itself, because only it knows how many runs are mounted.
   */
  function locateSearchHit(messageSeq: number): "located" | "not_loaded" {
    const message = continuity.messages.find(
      (candidate) => candidate.seq === messageSeq,
    );
    if (message === undefined) {
      return "not_loaded";
    }
    const target = transcriptLocateTarget({
      timeline: selectTranscriptTimeline(continuity.runState),
      message,
    });
    if (target === null) {
      return "not_loaded";
    }
    locateRequestIdRef.current += 1;
    setLocateRequest({ messageId: target, requestId: locateRequestIdRef.current });
    return "located";
  }

  /** R7: a hit in another session opens it; its workspace comes from the catalog. */
  function openSearchSession(sessionId: string) {
    const session = server.catalog.sessions.find(
      (candidate) => candidate.id === sessionId,
    );
    if (session === undefined) {
      // A hit can outlive the catalog entry it named. Saying so is the honest
      // answer; navigating to a session this shell cannot resolve is not.
      setStopNotice(t("search.sessionUnknown", { id: sessionId }));
      return;
    }
    setSearchOverlay("none");
    routing.navigateSession(session.workspaceId, sessionId);
  }

  /**
   * F5: an inbox row points at what failed. A session is resolved through the
   * catalog for the same reason the search overlay does it — the row holds a
   * session id, and the route needs its workspace. False means the destination
   * is gone; the inbox is reachable from Settings too, where the composer's
   * notice is not rendered, so the list itself reports that case.
   */
  function openInboxTarget(target: ToastTarget): boolean {
    if (target.kind === "settings") {
      routing.openSettings(target.section);
      return true;
    }
    const session = server.catalog.sessions.find(
      (candidate) => candidate.id === target.sessionId,
    );
    if (session === undefined) {
      return false;
    }
    routing.navigateSession(session.workspaceId, target.sessionId);
    // A chosen session puts focus on its heading, exactly like the rail's
    // deliberate selection; this is the same deliberate act from another surface.
    window.requestAnimationFrame(() => sessionTitleRef.current?.focus());
    return true;
  }

  function openInternalCitation(link: RoveInternalLink): void {
    // Prepare the real resource tab without covering the response by opening a
    // previously closed panel.
    if (link.kind === "canvas") panel.openCanvas(link.id, null, false);
    else if (link.kind === "wiki") panel.openWikiPage(link.id, null, false);
    else if (link.kind === "source") panel.openKnowledgeSource(link.id, null, false);
  }

  if (server.bootState.status !== "ready") {
    return (
      <div className="product-root">
        <TopBar
          connectionLabel={connectionLabel}
          connectionTone={connectionTone}
          theme={server.theme}
          onToggleTheme={() =>
            server.changeTheme(server.theme === "dark" ? "light" : "dark")
          }
          onOpenSettings={() => routing.openSettings("general")}
          showSettingsBack={false}
          onBackToChat={routing.returnHome}
          notifications={<NotificationInbox onOpenTarget={openInboxTarget} />}
        />
        <BootStateView
          state={server.bootState}
          onRetry={() => void server.reload()}
        />
      </div>
    );
  }

  return (
    <div
      className="product-root"
      onClickCapture={(event) => {
        const target = event.target;
        const anchor = target instanceof Element
          ? target.closest<HTMLAnchorElement>("a[href]")
          : null;
        const citation = parseRoveInternalLink(anchor?.getAttribute("href") ?? "");
        if (!citation) return;
        event.preventDefault();
        openInternalCitation(citation);
      }}
    >
      {/* The page-level bar only exists outside the console: the boot and
          settings surfaces keep it, while the console itself is three columns
          whose chrome lives in the column headers (design §3.2). */}
      {routing.viewSettings ? (
        <TopBar
          connectionLabel={connectionLabel}
          connectionTone={
            busy ? "working" : continuity.runState.error ? "error" : connectionTone
          }
          theme={server.theme}
          onToggleTheme={() =>
            server.changeTheme(server.theme === "dark" ? "light" : "dark")
          }
          onOpenSettings={() => routing.openSettings("providers")}
          showSettingsBack
          onBackToChat={routing.backToChat}
          notifications={<NotificationInbox onOpenTarget={openInboxTarget} />}
        />
      ) : null}

      {routing.viewSettings ? (
        <div className="product-body" data-settings="true">
          <SettingsShell
            section={routing.settingsSection}
            onSectionChange={routing.openSettings}
            settingsClient={settingsClient}
            profiles={server.profiles}
            selection={server.selection}
            defaultApprovalPolicy={
              server.preferences?.default_approval_policy ??
              server.selection.approval
            }
            onCreateProfile={server.createProviderProfile}
            onUpdateProfile={server.updateProviderProfile}
            onDeleteProfile={server.deleteProviderProfile}
            onRefreshProviderProfiles={server.refreshProviderProfiles}
            onSelectionChange={server.changeSelection}
            onDefaultApprovalPolicyChange={
              server.changeDefaultApprovalPolicy
            }
            workspaces={server.catalog.workspaces}
            sessions={server.catalog.sessions}
            activeWorkspaceId={server.catalog.active.workspaceId}
            activeSessionId={server.catalog.active.sessionId}
            onSelectWorkspace={routing.navigateWorkspace}
            onSelectSession={routing.navigateSession}
            onOpenDeliverySession={handleOpenDeliverySession}
            onTogglePin={server.togglePin}
            onRemoveWorkspace={removeWorkspaceAndLeaveIfActive}
            onRenameSession={server.updateSessionTitle}
            onDeleteSession={server.deleteSession}
            connectionLabel={connectionLabel}
            theme={server.theme}
            onThemeChange={server.changeTheme}
            error={server.catalogError}
          />
        </div>
      ) : (
        <div
          className="product-body"
          ref={setShellNode}
          data-workspace-open={workspaceOpen}
          data-inspector-open={mobileLayout && !inspectorCollapsed}
          data-nav-collapsed={navCollapsed}
          data-panel-maximized={panelMaximized || undefined}
          style={
            {
              "--sidebar-nav-width": `${sidebar.width}px`,
              // Design §5.0 shared width budget: `workPanelLayout` owns the
              // answer (it knows the rail's actual state), and the CSS resolves
              // `min(request, container − floor − rail)` as a safety net
              // against a stale measurement. A drag writes `--work-panel-preview`
              // on the root element, so it wins over the committed width here.
              "--work-panel-request": `var(--work-panel-preview, ${panelLayout.panelWidth}px)`,
            } as CSSProperties
          }
        >
          <SessionRail
            workspaces={workspaces}
            sessions={server.catalog.sessions}
            activeWorkspaceId={server.catalog.active.workspaceId}
            activeSessionId={server.catalog.active.sessionId}
            mutationBusy={server.catalogMutationBusy}
            onOpenWorkspace={(path, kind) => void handleOpenWorkspace(path, kind)}
            onSelectWorkspace={routing.navigateWorkspace}
            onSelectSession={(workspaceId, sessionId) => {
              focusSessionTitleAfterCloseRef.current =
                shouldFocusSessionHeadingAfterSelection({
                  deliberate: workspaceOpen,
                });
              routing.navigateSession(workspaceId, sessionId);
              // Narrow screen: the rail closes on selection. Only a deliberate
              // open moves focus to the session title in the conversation header
              // (design §3.1); a pointer-driven peek must not pull focus.
              cancelPeekClose();
              setWorkspacePeek(false);
              setWorkspaceOpen(false);
            }}
            onNewSession={(workspaceId) => void handleNewSession(workspaceId)}
            onNewIsolatedSession={setIsolatedWorkspaceId}
            onTogglePin={(workspaceId) =>
              void server.togglePin(workspaceId).catch(() => undefined)
            }
            onRenameWorkspace={async (workspaceId, displayName) => {
              try {
                await server.renameWorkspace(workspaceId, displayName);
                return true;
              } catch {
                return false;
              }
            }}
            onRemoveWorkspace={(workspaceId) =>
              void handleRemoveWorkspace(workspaceId)
            }
            onRenameSession={async (sessionId, title) => {
              try {
                await server.updateSessionTitle(sessionId, title);
                return true;
              } catch {
                // The row restores its previous title and shows the error.
                return false;
              }
            }}
            onArchiveSession={(sessionId, archived) =>
              void server
                .setSessionArchived(sessionId, archived)
                .catch(() => undefined)
            }
            onSetSessionTags={async (sessionId, tags) => {
              try {
                await server.setSessionTags(sessionId, tags);
                return true;
              } catch {
                // The hook surfaces the failure through catalogError; the
                // popover keeps the stored chips.
                return false;
              }
            }}
            onManageSessions={() => setManageSessionsOpen(true)}
            onDeleteSession={handleDeleteSession}
            onBranchSession={(sessionId) => void handleBranchSession(sessionId)}
            onExportSession={(session) => setExportSessionId(session.id)}
            onRevealWorkspace={
              desktopRevealInFolderAvailable() ? handleRevealWorkspace : undefined
            }
            queueCounts={railQueueCounts}
            version={server.apiVersion}
            mobileOpen={mobileLayout && workspaceOpen}
            peekOpen={mobileLayout && workspacePeek}
            onOverlayPointerEnter={mobileLayout ? cancelPeekClose : undefined}
            onOverlayPointerLeave={mobileLayout ? schedulePeekClose : undefined}
            onCloseMobile={closeWorkspaceDrawer}
            onOpenSettings={() => {
              setWorkspaceOpen(false);
              routing.openSettings("providers");
            }}
            // Footer icon row (design §3.1): the chrome that used to live in the
            // page-level top bar — inbox and theme — beside the rail's own
            // settings entry.
            footerActions={
              <>
                <NotificationInbox onOpenTarget={openInboxTarget} />
                <button
                  type="button"
                  className="ghost icon-button"
                  onClick={() =>
                    server.changeTheme(server.theme === "dark" ? "light" : "dark")
                  }
                  aria-label={
                    server.theme === "dark"
                      ? t("theme.toLight")
                      : t("theme.toDark")
                  }
                  title={
                    server.theme === "dark"
                      ? t("theme.toLight")
                      : t("theme.toDark")
                  }
                >
                  {server.theme === "dark" ? <SunIcon /> : <MoonIcon />}
                </button>
              </>
            }
            railCollapsed={navCollapsed}
            onToggleCollapsed={() =>
              navCollapsed ? expandRail() : nav.setCollapsed(true)
            }
            searchSessions={server.searchSessions}
          />
          {/* Hidden on narrow layouts by CSS; the drawer has no width to drag. */}
          {!mobileLayout && !navCollapsed ? (
            <SidebarResizeHandle
              width={sidebar.width}
              previewWidth={sidebar.previewWidth}
              commitWidth={sidebar.commitWidth}
              cancelPreview={sidebar.cancelPreview}
              onHandleKeyDown={sidebar.onHandleKeyDown}
            />
          ) : null}
          {mobileLayout &&
          shouldShowSidebarHoverZone({
            narrow: mobileLayout,
            open: workspaceOpen || workspacePeek,
          }) ? (
            /* A fine-pointer affordance (see `sidebar-overlay`): decorative, so
               it stays out of the accessibility tree, and the header button
               remains the deliberate, keyboard-reachable way in. */
            <div
              className="sidebar-hover-zone"
              aria-hidden="true"
              data-testid="sidebar-hover-zone"
              onPointerEnter={openWorkspacePeek}
            />
          ) : null}

          <main
            className="product-main"
            inert={mobileLayout && (workspaceOpen || !inspectorCollapsed) ? true : undefined}
          >
            {/* The floating work-panel toggle (design §5.0/§8): the panel is
                closed by default, so this control is the only way in, and it
                stays mounted — pressed state swaps the icon — so closing the
                panel has a focus target to return to. It lives inside <main>
                so it tracks the conversation's right edge rather than the
                panel's own header. */}
            {activeWorkspace && !routing.routeError ? (
              <button
                ref={inspectorButtonRef}
                type="button"
                className="ghost icon-button work-panel-toggle"
                onClick={panel.toggle}
                // Design §8: the toggle stays mounted but is disabled until a
                // session exists, so it never opens a sessionless panel.
                disabled={!activeSession}
                aria-pressed={!inspectorCollapsed}
                aria-label={
                  inspectorCollapsed
                    ? t("nav.expandInspector")
                    : t("nav.collapseInspector")
                }
                title={
                  inspectorCollapsed
                    ? t("nav.expandInspector")
                    : t("nav.collapseInspector")
                }
              >
                {inspectorCollapsed ? <PinRightIcon /> : <DoubleArrowRightIcon />}
              </button>
            ) : null}
            {/* The conversation top bar (design §3.2): the middle column's own
                46px header. It carries the session title, the rail-expand lead
                while the rail is collapsed, and the compact action tile; the
                connection state only appears while it is abnormal. */}
            <ConversationTopBar
              title={
                displaySession?.title ??
                displayWorkspace?.displayName ??
                t("nav.workspace")
              }
              subtitle={
                displayWorkspace
                  ? `${displayWorkspace.displayName} / ${formatDisplayPath(displayWorkspace.rootPath)}`
                  : undefined
              }
              titleRef={sessionTitleRef}
              railLeadVisible={navCollapsed && !mobileLayout}
              onExpandRail={mobileLayout ? undefined : expandRail}
              onToggleWorkspace={
                mobileLayout
                  ? () => {
                      // A deliberate open is the modal one: it may trap focus,
                      // and it hands focus back to this button when it closes.
                      cancelPeekClose();
                      setWorkspacePeek(false);
                      setWorkspaceOpen((value) => !value);
                    }
                  : undefined
              }
              workspaceButtonRef={workspaceButtonRef}
              connectionLabel={connectionLabel}
              connectionAbnormal={server.connection !== "ok"}
              onNewTask={() => {
                if (server.catalog.active.workspaceId) {
                  void handleNewSession(server.catalog.active.workspaceId);
                } else {
                  expandRail();
                }
              }}
              newTaskDisabled={server.catalogMutationBusy}
              onSearch={() => setSearchOverlay("all")}
              searchDisabled={!activeWorkspace && !activeSession}
              onOpenRoles={() => setAgentRolesOpen(true)}
            />
            {server.catalogError ? (
              <div className="shell-alert" role="alert">
                {t(homeOpenFailed && !displaySession ? "home.openFailed" : "chrome.settingsError")}
              </div>
            ) : null}
            {server.failedPlanPolicy ? (
              <div className="shell-alert field-actions" role="alert">
                <span>{t("chat.planSaveFailed")} ({server.failedPlanPolicy})</span>
                <button type="button" className="secondary" disabled={server.preferencesMutationBusy}
                  onClick={() => {
                    if (server.failedPlanPolicy) void server.changeDefaultApprovalPolicy(server.failedPlanPolicy, "plan");
                  }}>
                  {t("common.retry")}
                </button>
                <button type="button" className="secondary" onClick={server.dismissPlanPolicyError}>
                  {t("common.dismiss")}
                </button>
              </div>
            ) : null}
            {routing.routeError ? (
              <RouteErrorView
                error={routing.routeError}
                onReturn={routing.returnHome}
              />
            ) : displaySession && displayWorkspace ? (
              /* A session route that resolves keeps the chat pane mounted
                 through the pending window — the pane stack and the settle
                 veil own the transition, not a full-screen loader. */
              <div className="chat-pane">
                {stopNotice ? <p className="shell-alert" role="status">{stopNotice}</p> : null}
                {originalPrompt ? (
                  <details className="original-prompt">
                    <summary>{t("chat.originalPrompt")}</summary>
                    <pre>{originalPrompt}</pre>
                    <button type="button" className="secondary" onClick={() => {
                      const identity = composerDraftIdentity();
                      if (!identity) return;
                      const text = draftStore.getSnapshot(identity).text;
                      writeComposerDraft([originalPrompt, text].filter(Boolean).join("\n\n"));
                      setOriginalPrompt(null);
                      setStopNotice(null);
                      composerRef.current?.focus();
                    }}>{t("chat.restoreOriginal")}</button>
                  </details>
                ) : null}
                {/* The missing provider-credentials grant blocks turns with a
                    bare `project_trust_required` queue failure. Settings is the
                    only other surface that names it, so the chat pane offers
                    the same one-click grant where the failure actually
                    lands. */}
                {displayWorkspace.delivery ? (
                  <div className="delivery-session-bar">
                    <DeliveryStatusBadge kind="worktree" status={displayWorkspace.delivery.status} />
                    <button type="button" className="ghost" disabled={!paneSettled} onClick={() => panel.open("changes")}>
                      {t("delivery.worktree.openReview")}
                    </button>
                  </div>
                ) : null}
                {!readOnlyDelivery ? (
                  <ProviderTrustPrompt
                    client={settingsClient}
                    workspaceId={displayWorkspace.id}
                    providerIsRemote={server.sessionModelConfig?.sessionId === displaySession.id && selectedProfileIsRemote(server.profiles, server.sessionModelConfig)}
                    workspaceName={displayWorkspace.displayName}
                  />
                ) : null}
                {server.sessionModelConfig?.sessionId === displaySession.id && isDemoModel(server.sessionModelConfig, server.profiles) ? (
                  <p className="session-demo-notice" role="note">{t("home.demoNotice")}</p>
                ) : null}
                <TaskGroupsPanel
                  sessionId={displaySession.id}
                  refreshToken={collaborationRefreshToken}
                  onMutated={refreshCollaboration}
                  onOpenTask={(taskId, taskLabel, trigger) => panel.openSubtask(taskId, taskLabel, trigger)}
                  onOpenFile={(path) => {
                    if (/\.(html|htm)$/iu.test(path)) panel.openPreview(path);
                    else panel.openFile(path, null);
                  }}
                />
                {/* §5.1: one mounted transcript pane per retained session. A
                    hidden pane keeps its DOM and viewport under
                    `visibility:hidden` — never `display:none` — and is inert so
                    neither focus nor assistive tech can reach it. */}
                <div className="chat-transcript-stack">
                  {paneIds.map((paneId) => {
                    const visible = paneId === displaySession.id;
                    const frozen = paneDataRef.current.get(paneId);
                    // A warm switch renders the retained snapshot until the
                    // restore lands — the veil above is only for cold opens.
                    const data =
                      visible && !warmingPane
                        ? { timeline: activeTimeline, messages: activeMessages }
                        : frozen;
                    if (!data) {
                      return null;
                    }
                    return (
                      <div
                        key={paneId}
                        className="session-pane"
                        data-visible={visible}
                        inert={!visible}
                        aria-hidden={!visible || undefined}
                      >
                        <Transcript
                          sessionId={paneId}
                          timeline={data.timeline}
                          messages={data.messages}
                          subagents={
                            visible ? continuity.runState.subagents : []
                          }
                          busy={visible && busy}
                          restoreState={
                            visible && !warmingPane
                              ? transcriptRestoreState
                              : { status: "idle" }
                          }
                          olderHistory={
                            visible
                              ? {
                                  hasMore: continuity.hasOlderHistory,
                                  cursor: continuity.olderCursor,
                                  loading: continuity.olderHistoryLoading,
                                  error: continuity.olderHistoryError,
                                }
                              : undefined
                          }
                          onLoadOlderHistory={
                            visible ? continuity.loadOlderHistory : undefined
                          }
                          onRetryRestore={() =>
                            continuity.retryRestore(displayWorkspace.id, displaySession.id)
                          }
                          onStartNewSession={() =>
                            void handleNewSession(displayWorkspace.id)
                          }
                          onStopSubagent={continuity.stopSubagent}
                          onRevertMutation={continuity.revertMutation}
                          onRetryMessage={handleRetryMessage}
                          onEditMessage={handleEditTranscriptMessage}
                          onForkSession={() => void handleForkSession()}
                          forkAvailable={visible && paneSettled && forkAvailable}
                          locateRequest={visible ? locateRequest : null}
                          annotations={
                            visible ? messageAnnotations.annotations : []
                          }
                          annotationBusy={visible && messageAnnotations.busy}
                          onCreateAnnotation={
                            visible ? handleCreateAnnotation : undefined
                          }
                          onSendAnnotationAsQuestion={
                            visible ? handleSendAnnotationAsQuestion : undefined
                          }
                          onDeleteAnnotation={
                            visible ? handleDeleteAnnotation : undefined
                          }
                          loadAttachment={handleLoadAttachment}
                          onOpenFile={(reference) => {
                            // §8 + #27/#28: a tool-card path opens its own tab —
                            // a bare .html file goes to the isolated preview
                            // tab, while a path:line reference keeps the file
                            // viewer (a line anchor only means something in
                            // source).
                            if (
                              /\.(html|htm)$/i.test(reference.path) &&
                              reference.line == null
                            ) {
                              panel.openPreview(reference.path);
                            } else {
                              panel.openFile(reference.path, reference.line ?? null);
                            }
                          }}
                        />
                      </div>
                    );
                  })}
                  {restoring ? (
                    <div className="session-switch-progress" role="presentation" />
                  ) : null}
                  <SessionSettleVeil settling={sessionSwitching} />
                </div>
                {/* §6: the dock is transparent; the transcript's bottom fade is
                    the reserve under it, measured as --composer-dock-height. */}
                <div
                  className="chat-composer-dock"
                  ref={composerDockRef}
                  data-pending={selected ? "true" : undefined}
                  onFocusCapture={(event) => {
                    if (event.target.closest(".decision-current")) dockFocus.current = "decision";
                    else if (event.target.closest(".chat-composer, .composer-queue")) dockFocus.current = "composer";
                    else dockFocus.current = null;
                  }}
                  onBlurCapture={(event) => {
                    if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) {
                      dockFocus.current = null;
                    }
                  }}
                >
                  <div className="composer-stack" data-pending={selected ? "true" : undefined}>
                    <Composer
                      key={displaySession.id}
                      draftBinding={{
                        store: draftStore,
                        workspaceId: displayWorkspace.id,
                        productSessionId: displaySession.id,
                      }}
                      disabled={composerDisabled || pendingHomeSend?.sessionId === displaySession.id}
                      sendPaused={composerSendPaused}
                      busy={paneSettled && busy}
                      stopping={continuity.stopping}
                      runtimeStatus={<RuntimeStatusLane busy={busy} phase={phase} />}
                      disabledReason={composerDisabledReason}
                      error={continuity.runState.error}
                      profiles={server.profiles}
                      modelConfig={server.sessionModelConfig}
                      modelConfigSaving={server.sessionModelConfigMutationBusy}
                      textareaRef={composerRef}
                      onSend={handleSendWithQueueEdit}
                      onUploadAttachment={handleUploadAttachment}
                      onProbeAttachment={handleProbeAttachment}
                      onCancel={handleCancelRun}
                      onLoadProviderModels={server.productClient.listProviderModels}
                      onModelConfigChange={server.changeSessionModelConfig}
                      controlError={continuity.controlError}
                      contextUsage={composerContextUsage}
                      onOpenContextTools={() => panel.open("status")}
                      commands={composerCommands}
                      findFiles={findComposerFiles}
                      queuedEditNotice={editingQueuedMessageId ? t("chat.queuedEditing") : null}
                      interactionSuppressed={Boolean(selected)}
                      workspaceId={displayWorkspace.id}
                      skillRefs={sessionSkillRefs[displaySession.id] ?? []}
                      onSkillRefsChange={(refs) => {
                        const sessionId = displaySession.id;
                        setSessionSkillRefs((current) => ({
                          ...current,
                          [sessionId]: refs,
                        }));
                      }}
                      onDistillSession={
                        activeSession?.lastOutcome === "success" && !busy
                          ? continuity.distillSession
                          : undefined
                      }
                    >
                      {continuity.checkingSend && !selected ? <p role="status">{t("chat.checkingSend")}</p> : null}
                      {!selected && <TodoDock plan={continuity.runState.plan} />}
                      {interactions.length > 1 && selected ? (
                        <label className="decision-picker">
                          {t("chat.pendingCount", { count: interactions.length })}
                          <select value={selected.key} onChange={(event) => goToDecision(event.target.value)}>
                            {interactions.map((item, index) => (
                              <option key={item.key} value={item.key}>{index + 1}. {decisionLabel(item)}</option>
                            ))}
                          </select>
                        </label>
                      ) : null}
                      {continuity.approvalError || (selected && continuity.runState.error) ? (
                        <p className="chat-error" role="alert">{continuity.approvalError ?? continuity.runState.error}</p>
                      ) : null}
                      {interactions.map((item) => (
                        <div key={runKey + item.key} hidden={item !== selected}
                          className={item === selected ? "decision-current" : undefined}>
                          <PendingInteractionSlot
                            gate={item.kind === "plan" ? item.gate : null}
                            gateBusy={continuity.planApprovalBusy || continuity.stopping}
                            onGateDecision={async (approvalId, mode, review, persist, action) => {
                              const confirmed = await continuity.approvePlan(
                                approvalId,
                                mode,
                                review,
                                action,
                              );
                              if (
                                persist &&
                                confirmed &&
                                (action ?? "approve") === "approve" &&
                                (mode === "ask" || mode === "auto" || mode === "never")
                              ) {
                                await server.changeDefaultApprovalPolicy(mode, "plan");
                              }
                            }}
                            toolCard={item.kind === "tool" ? {
                              tool: item.tool,
                              parentCallId: item.parentCallId,
                              workspace: displayWorkspace.displayName + " · " + displayWorkspace.rootPath,
                              busy: continuity.approvalBusy === item.tool.id || continuity.stopping,
                              onApproval: continuity.approve,
                              onDetail: (tool, trigger) => {
                                const { activeJobId, activeRunId } = continuity.runState;
                                if (activeJobId && activeRunId) panel.open("pending", {
                                  kind: "approval", jobId: activeJobId, runId: activeRunId, callId: tool.id,
                                }, trigger);
                              },
                            } : undefined}
                            input={item.kind === "input" ? item.input : null}
                            inputBusy={continuity.stopping || continuity.inputBusy !== null}
                            onInputSubmit={continuity.answer}
                          />
                        </div>
                      ))}
                      <QueuedPromptStack
                        messages={activeMessages}
                        busy={continuity.controlBusy}
                        canPromote={controlAvailable}
                        editingMessageId={editingQueuedMessageId}
                        onPromote={(messageId, delivery) =>
                          void handlePromoteQueuedMessage(messageId, delivery)
                        }
                        onRevoke={(messageId) => void continuity.revokeMessage(messageId)}
                        onConfirmStranded={continuity.confirmFollowup}
                        onRecoverAllStranded={continuity.recoverStrandedFollowups}
                        onEdit={handleEditQueuedMessage}
                        onMove={(messageId, direction) =>
                          void handleMoveQueuedMessage(messageId, direction)
                        }
                        loadAttachment={handleLoadAttachment}
                      />
                      <SessionSuggestions
                        sessionId={displaySession.id}
                        busy={busy}
                        draftBinding={{
                          store: draftStore,
                          workspaceId: displayWorkspace.id,
                          productSessionId: displaySession.id,
                        }}
                        fetchSuggestions={server.productClient.suggestFollowups}
                        onPick={handleSessionSuggestion}
                      />
                    </Composer>
                  </div>
                </div>
              </div>
            ) : routing.routePending ? (
              <RouteLoadingView />
            ) : (
              /* §9.1: both empty cases share one home surface — no workspace at
                 all and a workspace with no session yet differ only in what
                 the hero's switcher selects and whether the send can fire. */
              <HomeSurface
                workspace={displayWorkspace ?? null}
                workspaces={workspaces}
                recentSessions={homeRecentSessions}
                workspaceName={(workspaceId) =>
                  findWorkspace(server.catalog, workspaceId)?.displayName
                }
                composer={
                  <Composer
                    variant="home"
                    draftBinding={{
                      store: draftStore,
                      workspaceId: displayWorkspace?.id ?? "",
                      productSessionId: HOME_COMPOSER_SESSION,
                    }}
                    placeholder={t("home.composerPlaceholder")}
                    disabled={false}
                    sendDisabled={homeSendBlocked || server.catalogMutationBusy}
                    onSendBlocked={() => setHomeSendAlerted(true)}
                    busy={false}
                    error={null}
                    profiles={server.profiles}
                    modelConfig={null}
                    modelConfigSaving={false}
                    textareaRef={composerRef}
                    onSend={handleHomeSend}
                    onCancel={() => undefined}
                    onLoadProviderModels={
                      server.productClient.listProviderModels
                    }
                    onModelConfigChange={async () => false}
                    controlError={null}
                    findFiles={displayWorkspace ? findComposerFiles : undefined}
                  />
                }
                sendBlocked={homeSendBlock}
                listRootFiles={listHomeRootFiles}
                onSuggestion={handleHomeSuggestion}
                onboarding={{
                  hasProvider: !homeModelBlocked && !homeDemoMode,
                  demoMode: homeDemoMode,
                  hasWorkspace: displayWorkspace != null,
                  hasSession: homeRecentSessions.some((session) => session.hasDurableTurn),
                }}
                onSelectWorkspace={selectHomeWorkspace}
                onSelectSession={routing.navigateSession}
                onOpenWorkspace={(path, kind) =>
                  void handleOpenWorkspace(path, kind, true)
                }
                onOpenProviders={() => routing.openSettings("providers")}
              />
            )}
          </main>

          {activeWorkspace &&
          activeSession &&
          !routing.routeError &&
          !routing.routePending ? (
            <>
            <RunInspector
              key={`${activeWorkspace.id}:${activeSession.id}`}
              panel={panel}
              panelLayout={panelLayout}
              interactions={interactions}
              phase={phase}
              onGoToDecision={goToDecision}
              onStopSubagent={continuity.stopSubagent}
              collaborationRefreshToken={collaborationRefreshToken}
              onCollaborationMutated={refreshCollaboration}
              deliveryStatus={activeWorkspace.delivery?.status}
              onDeliveryStatus={server.updateDeliveryStatus}
              productSessionId={activeSession.id}
              workspaceId={activeWorkspace.id}
              workspaceRootPath={activeWorkspace.rootPath}
              collapsed={inspectorCollapsed}
              onToggle={panel.toggle}
              runState={continuity.runState}
              restoreState={transcriptRestoreState}
              sessionUsage={sessionUsage}
              compaction={sessionCompaction}
              dialogOpen={mobileLayout && !inspectorCollapsed}
              reviews={reviews.reviews}
              selectedReviewId={reviews.selectedReviewId}
              selectedReview={reviews.selectedReview}
              reviewFindings={reviews.findings}
              reviewFindingsCursor={reviews.findingsCursor}
              reviewFindingsLoading={reviews.findingsLoading}
              reviewsLoading={reviews.loading}
              reviewError={reviews.error}
              onSelectReview={reviews.select}
              onRefreshReviews={() => void reviews.refresh()}
              onCancelReview={(reviewId) => void reviews.cancel(reviewId)}
              onLoadReviewFindings={(reviewId, cursor) => {
                void reviews.loadFindings(reviewId, cursor);
              }}
              onOpenReviewFinding={(path, line) => {
                // A finding opens its file as that file's own tab (design §8).
                panel.openFile(path, line);
              }}
            />
            </>
          ) : null}
          {mobileLayout && (workspaceOpen || !inspectorCollapsed) ? (
            <button
              type="button"
              className="product-mobile-scrim"
              aria-label={t("common.close")}
              tabIndex={-1}
              onClick={workspaceOpen ? closeWorkspaceDrawer : closeInspector}
            />
          ) : null}
          {exportSessionId ? (
            <SessionExportDialog
              sessionId={exportSessionId}
              onClose={() => setExportSessionId(null)}
            />
          ) : null}
          {isolatedWorkspace ? (
            <IsolatedSessionDialog
              workspace={isolatedWorkspace}
              client={deliveryClient}
              onClose={() => setIsolatedWorkspaceId(null)}
              onCreated={(worktree) => {
                setIsolatedWorkspaceId(null);
                void handleOpenDeliverySession(worktree.product_session_id, worktree.workspace_id);
              }}
            />
          ) : null}
          {agentRolesOpen ? (
            <AgentRolesDialog
              workspaceId={activeWorkspace?.id ?? null}
              onClose={() => setAgentRolesOpen(false)}
            />
          ) : null}
        </div>
      )}
      <SessionMessageSearchPanel
        open={searchOverlay === "session"}
        sessionId={activeSession?.id ?? null}
        client={server.productClient}
        onLocateMessage={locateSearchHit}
        onClose={() => setSearchOverlay("none")}
      />
      <ProductSearchView
        open={searchOverlay === "all"}
        sessionId={activeSession?.id ?? null}
        workspaceId={activeWorkspace?.id ?? null}
        sessions={server.catalog.sessions.map((session) => ({
          id: session.id,
          title: session.title,
        }))}
        client={server.productClient}
        onOpenSession={openSearchSession}
        onLocateMessage={locateSearchHit}
        onClose={() => setSearchOverlay("none")}
      />
      <CommandPalette
        open={commandOpen}
        entries={commandEntries}
        labels={commandLabels}
        onAction={handleCommandAction}
        onClose={() => setCommandOpen(false)}
      />
      <ShortcutHelpOverlay
        open={shortcutHelpOpen}
        groups={shortcutHelpGroups}
        onClose={() => setShortcutHelpOpen(false)}
      />
      <ManageSessionsOverlay
        open={manageSessionsOpen}
        sessions={server.catalog.sessions}
        workspaces={server.catalog.workspaces}
        busy={server.catalogMutationBusy}
        onClose={() => setManageSessionsOpen(false)}
        onSelectSession={(workspaceId, sessionId) =>
          routing.navigateSession(workspaceId, sessionId)
        }
        onArchive={(sessionId, archived) =>
          server.setSessionArchived(sessionId, archived)
        }
        onDelete={async (sessionId) => {
          await handleDeleteSession(sessionId);
        }}
        onSetTags={(sessionId, tags) =>
          server
            .setSessionTags(sessionId, tags)
            .then(() => true)
            .catch(() => false)
        }
      />
    </div>
  );
}

function BootStateView({
  state,
  onRetry,
}: {
  state: Exclude<ProductBootState, { status: "ready" }>;
  onRetry: () => void;
}) {
  const { t } = useCopy();
  if (state.status === "error" && state.authenticationRequired) {
    return <ApiLogin onAuthenticated={onRetry} />;
  }
  return (
    <main className="boot-state" role={state.status === "error" ? "alert" : "status"}>
      <h1>
        {state.status === "loading"
          ? t("boot.loading")
          : t("errors.bootTitle")}
      </h1>
      <p>
        {state.status === "loading"
          ? t("boot.checking")
          : state.error}
      </p>
      {state.status === "error" ? (
        <button type="button" onClick={onRetry}>
          {t("common.retry")}
        </button>
      ) : null}
    </main>
  );
}

function RouteLoadingView() {
  const { t } = useCopy();
  return (
    <section className="route-state" role="status">
      <h1>{t("boot.loading")}</h1>
      <p>{t("boot.checking")}</p>
    </section>
  );
}

/** Modal host for evidence export (design §8): close button, backdrop, Escape. */
function SessionExportDialog({
  sessionId,
  onClose,
}: {
  sessionId: string;
  onClose: () => void;
}) {
  const { t } = useCopy();
  const closeRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    closeRef.current?.focus();
  }, []);
  return (
    <div
      className="modal-backdrop"
      role="presentation"
      onClick={(event) => {
        if (event.target === event.currentTarget) {
          onClose();
        }
      }}
    >
      <div
        className="modal-card export-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="export-dialog-title"
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            onClose();
          }
        }}
      >
        <div className="inspector-section__heading">
          <h2 id="export-dialog-title">{t("settings.export.title")}</h2>
          <button
            type="button"
            className="ghost icon-button"
            onClick={onClose}
            ref={closeRef}
            aria-label={t("common.close")}
          >
            <Cross2Icon />
          </button>
        </div>
        <ExportPanel sessionId={sessionId} />
      </div>
    </div>
  );
}

function RouteErrorView({
  error,
  onReturn,
}: {
  error: string;
  onReturn: () => void;
}) {
  const { t } = useCopy();
  return (
    <section className="route-state" role="alert">
      <h1>{t("errors.routeTitle")}</h1>
      <p>{error}</p>
      <p className="error-code">{t("errors.code", { code: "route-unavailable" })}</p>
      <button type="button" onClick={onReturn}>
        {t("nav.backToChat")}
      </button>
    </section>
  );
}


