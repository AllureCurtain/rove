"use client";

import {
  ArchiveIcon,
  Cross2Icon,
  MagnifyingGlassIcon,
  RotateCounterClockwiseIcon,
  TrashIcon,
} from "@radix-ui/react-icons";
import {
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import { useCopy } from "../copy/CopyProvider";
import type { SessionRecord, WorkspaceRecord } from "../state/product-types";
import {
  bulkAddTagSets,
  collectSessionTags,
  manageSessionsFilter,
} from "./session-tags";
import { sessionStatusLabel } from "./session-labels";

/**
 * U13 manage-sessions overlay: every session in the catalog in one table with
 * a title search, a tag filter strip, row checkboxes and bulk actions
 * (archive / restore / delete / add-tag). Rows live-update with the catalog —
 * a tag write or an archive that lands while the overlay is open re-renders
 * the row rather than waiting for the next open.
 *
 * Bulk writes are sequential awaits, not `Promise.all`: the hook's per-session
 * generation guard tolerates concurrency, but a 50-session delete burst would
 * serialize on the server anyway, and one-at-a-time keeps the first failure's
 * session id meaningful for the error summary.
 */
export function ManageSessionsOverlay({
  open,
  sessions,
  workspaces,
  busy,
  onClose,
  onSelectSession,
  onArchive,
  onDelete,
  onSetTags,
}: {
  open: boolean;
  sessions: SessionRecord[];
  workspaces: WorkspaceRecord[];
  busy: boolean;
  onClose: () => void;
  /** Row activation navigates and closes — same gesture as the rail. */
  onSelectSession: (workspaceId: string, sessionId: string) => void;
  onArchive: (sessionId: string, archived: boolean) => Promise<void>;
  onDelete: (sessionId: string) => Promise<void>;
  onSetTags: (sessionId: string, tags: string[]) => Promise<boolean>;
}) {
  const { t } = useCopy();
  const [query, setQuery] = useState("");
  const [tagFilter, setTagFilter] = useState<string | null>(null);
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  const [actionBusy, setActionBusy] = useState(false);
  const [deleteArmed, setDeleteArmed] = useState(false);
  const [tagDraft, setTagDraft] = useState("");
  const [actionError, setActionError] = useState<string | null>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  const restoreFocusRef = useRef<HTMLElement | null>(null);

  // Focus-on-open / focus-restore-on-close, same contract as the other
  // overlays (ShortcutHelpOverlay). State resets each time it opens.
  useEffect(() => {
    if (!open) {
      return;
    }
    restoreFocusRef.current =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    setQuery("");
    setTagFilter(null);
    setSelected(new Set());
    setDeleteArmed(false);
    setTagDraft("");
    setActionError(null);
    const frame = window.requestAnimationFrame(() =>
      closeRef.current?.focus(),
    );
    return () => window.cancelAnimationFrame(frame);
  }, [open]);

  useEffect(() => {
    if (open) {
      return;
    }
    restoreFocusRef.current?.focus();
    restoreFocusRef.current = null;
  }, [open]);

  const workspaceNames = useMemo(
    () => new Map(workspaces.map((item) => [item.id, item.displayName])),
    [workspaces],
  );
  const availableTags = useMemo(() => collectSessionTags(sessions), [sessions]);
  const activeTagFilter =
    tagFilter !== null && availableTags.includes(tagFilter) ? tagFilter : null;

  const visible = useMemo(
    () =>
      sessions.filter((session) =>
        manageSessionsFilter(session, query, activeTagFilter),
      ),
    [sessions, query, activeTagFilter],
  );

  // A selection must not outlive the sessions it names.
  useEffect(() => {
    if (!open) {
      return;
    }
    const live = new Set(sessions.map((session) => session.id));
    setSelected((current) => {
      const next = new Set([...current].filter((id) => live.has(id)));
      return next.size === current.size ? current : next;
    });
  }, [open, sessions]);

  const selectedSessions = useMemo(
    () => sessions.filter((session) => selected.has(session.id)),
    [sessions, selected],
  );
  const allVisibleSelected =
    visible.length > 0 && visible.every((session) => selected.has(session.id));
  const selectionAllArchived =
    selectedSessions.length > 0 &&
    selectedSessions.every((session) => session.archived);

  function toggleAll() {
    setSelected((current) => {
      const next = new Set(current);
      if (allVisibleSelected) {
        for (const session of visible) {
          next.delete(session.id);
        }
      } else {
        for (const session of visible) {
          next.add(session.id);
        }
      }
      return next;
    });
  }

  function toggleOne(sessionId: string) {
    setSelected((current) => {
      const next = new Set(current);
      if (next.has(sessionId)) {
        next.delete(sessionId);
      } else {
        next.add(sessionId);
      }
      return next;
    });
  }

  async function runBulk(
    action: (sessionId: string) => Promise<unknown>,
  ): Promise<number> {
    const ids = [...selected];
    let failed = 0;
    setActionBusy(true);
    setActionError(null);
    try {
      for (const id of ids) {
        try {
          await action(id);
        } catch {
          failed += 1;
        }
      }
    } finally {
      setActionBusy(false);
    }
    if (failed > 0) {
      setActionError(
        t("workspace.manageSessionsFailedCount", { count: failed }),
      );
    }
    return failed;
  }

  async function bulkArchive(archived: boolean) {
    const failed = await runBulk((id) => onArchive(id, archived));
    if (failed === 0) {
      setSelected(new Set());
    }
  }

  async function bulkDelete() {
    const failed = await runBulk((id) => onDelete(id));
    setDeleteArmed(false);
    if (failed === 0) {
      setSelected(new Set());
    }
  }

  async function bulkAddTag() {
    const writes = bulkAddTagSets(sessions, selected, tagDraft);
    if (writes.length === 0) {
      return;
    }
    setTagDraft("");
    const failed = await runBulk(async (id) => {
      const write = writes.find((item) => item.sessionId === id);
      if (write === undefined) {
        return;
      }
      const persisted = await onSetTags(id, write.tags);
      if (!persisted) {
        throw new Error("tag write refused");
      }
    });
    void failed;
  }

  if (!open) {
    return null;
  }

  const actionsDisabled = busy || actionBusy || selected.size === 0;

  return (
    <div
      className="modal-backdrop manage-sessions-backdrop"
      role="presentation"
      onClick={(event) => {
        if (event.target === event.currentTarget) {
          onClose();
        }
      }}
    >
      <div
        className="modal-card manage-sessions"
        role="dialog"
        aria-modal="true"
        aria-labelledby="manage-sessions-title"
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            onClose();
          }
        }}
      >
        <div className="inspector-section__heading">
          <h2 id="manage-sessions-title">
            {t("workspace.manageSessionsTitle")}
          </h2>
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

        <div className="manage-sessions__controls">
          <label className="workspace-search manage-sessions__search">
            <MagnifyingGlassIcon aria-hidden="true" />
            <input
              type="search"
              value={query}
              aria-label={t("workspace.manageSessionsSearchPlaceholder")}
              placeholder={t("workspace.manageSessionsSearchPlaceholder")}
              onChange={(event) => setQuery(event.target.value)}
            />
          </label>
          {availableTags.length > 0 ? (
            <div
              className="rail-tag-filter manage-sessions__tags"
              role="group"
              aria-label={t("workspace.manageSessionsFilterTags")}
            >
              <button
                type="button"
                className="session-tag session-tag--filter"
                data-active={activeTagFilter === null || undefined}
                onClick={() => setTagFilter(null)}
              >
                {t("workspace.tagFilterAll")}
              </button>
              {availableTags.map((tag) => (
                <button
                  key={tag}
                  type="button"
                  className="session-tag session-tag--filter"
                  data-active={activeTagFilter === tag || undefined}
                  aria-pressed={activeTagFilter === tag}
                  onClick={() =>
                    setTagFilter((current) => (current === tag ? null : tag))
                  }
                >
                  {tag}
                </button>
              ))}
            </div>
          ) : null}
        </div>

        <div className="manage-sessions__table-wrap">
          <table className="manage-sessions__table">
            <thead>
              <tr>
                <th className="manage-sessions__check">
                  <input
                    type="checkbox"
                    aria-label={t("workspace.manageSessionsSelectedCount", {
                      count: visible.length,
                    })}
                    checked={allVisibleSelected}
                    disabled={visible.length === 0}
                    onChange={toggleAll}
                  />
                </th>
                <th>{t("workspace.manageSessionsColumnSession")}</th>
                <th>{t("workspace.manageSessionsColumnProject")}</th>
                <th>{t("workspace.manageSessionsTags")}</th>
                <th>{t("workspace.manageSessionsColumnStatus")}</th>
                <th>{t("workspace.manageSessionsColumnUpdated")}</th>
              </tr>
            </thead>
            <tbody>
              {visible.map((session) => (
                <tr
                  key={session.id}
                  data-selected={selected.has(session.id) || undefined}
                  data-archived={session.archived || undefined}
                >
                  <td className="manage-sessions__check">
                    <input
                      type="checkbox"
                      aria-label={session.title}
                      checked={selected.has(session.id)}
                      onChange={() => toggleOne(session.id)}
                    />
                  </td>
                  <td>
                    <button
                      type="button"
                      className="ghost manage-sessions__open"
                      onClick={() => {
                        onSelectSession(session.workspaceId, session.id);
                        onClose();
                      }}
                    >
                      {session.title}
                    </button>
                  </td>
                  <td className="manage-sessions__muted">
                    {workspaceNames.get(session.workspaceId) ?? ""}
                  </td>
                  <td>
                    {session.tags.length > 0 ? (
                      <span className="manage-sessions__tag-list">
                        {session.tags.map((tag) => (
                          <span key={tag} className="session-tag">
                            {tag}
                          </span>
                        ))}
                      </span>
                    ) : null}
                  </td>
                  <td className="manage-sessions__muted">
                    {session.archived
                      ? t("workspace.group.archived")
                      : sessionStatusLabel(session.status, t)}
                  </td>
                  <td className="manage-sessions__muted">
                    {session.updatedAt.slice(0, 10)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {visible.length === 0 ? (
            <p className="sidebar-empty" role="status">
              {t("workspace.manageSessionsEmpty")}
            </p>
          ) : null}
        </div>

        <div className="manage-sessions__actions">
          <span className="manage-sessions__muted" role="status">
            {selected.size > 0
              ? t("workspace.manageSessionsSelectedCount", {
                  count: selected.size,
                })
              : null}
          </span>
          <button
            type="button"
            className="secondary"
            disabled={actionsDisabled}
            onClick={() => void bulkArchive(!selectionAllArchived)}
          >
            {selectionAllArchived ? (
              <>
                <RotateCounterClockwiseIcon aria-hidden="true" />{" "}
                {t("workspace.manageSessionsRestore")}
              </>
            ) : (
              <>
                <ArchiveIcon aria-hidden="true" />{" "}
                {t("workspace.manageSessionsArchive")}
              </>
            )}
          </button>
          <button
            type="button"
            className="secondary"
            data-destructive={deleteArmed ? "true" : undefined}
            disabled={actionsDisabled}
            onClick={() => {
              if (!deleteArmed) {
                setDeleteArmed(true);
                return;
              }
              void bulkDelete();
            }}
          >
            <TrashIcon aria-hidden="true" />{" "}
            {deleteArmed
              ? t("workspace.manageSessionsDeleteArmed", {
                  count: selected.size,
                })
              : t("workspace.manageSessionsDelete")}
          </button>
          <span className="manage-sessions__add-tag">
            <input
              type="text"
              value={tagDraft}
              disabled={actionsDisabled}
              aria-label={t("workspace.manageSessionsAddTag")}
              placeholder={t("workspace.manageSessionsAddTagPlaceholder")}
              onChange={(event) => setTagDraft(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  void bulkAddTag();
                }
              }}
            />
            <button
              type="button"
              className="secondary"
              disabled={actionsDisabled || tagDraft.trim() === ""}
              onClick={() => void bulkAddTag()}
            >
              {t("workspace.manageSessionsAddTag")}
            </button>
          </span>
          {actionError ? (
            <p className="session-item__error" role="alert">
              {actionError}
            </p>
          ) : null}
        </div>
      </div>
    </div>
  );
}
