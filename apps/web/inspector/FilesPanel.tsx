"use client";

import {
  ArchiveIcon,
  DotsHorizontalIcon,
  DownloadIcon,
  FileIcon,
} from "@radix-ui/react-icons";
import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";

import { useCopy } from "../copy/CopyProvider";
import { createProductApiClient } from "../product/product-client";
import type {
  ProductFileEntry,
  ProductFileOpRequest,
} from "../product/product-api-types";
import {
  desktopRevealInFolderAvailable,
  revealDesktopPath,
} from "../platform/desktop-commands";
import { SESSION_HOVER_CARD_SCOPE_SELECTOR } from "../sidebar/session-hover-card";
import { useArmedDelete } from "../shell/use-armed-delete";
import { InspectorEmpty } from "./InspectorEmpty";
import {
  compileExcludeGlobs,
  filterFileEntries,
} from "./file-filters";

const MENU_MARGIN_PX = 8;

/** A name the inline create/rename editor will accept before the server rules. */
function validateEntryName(name: string): string | null {
  const trimmed = name.trim();
  if (
    trimmed === "" ||
    trimmed.length > 255 ||
    trimmed !== name ||
    /[/\\:\0]/.test(trimmed) ||
    trimmed === "." ||
    trimmed === ".."
  ) {
    return null;
  }
  return trimmed;
}

/** The pending inline editor: a create at `prefix`, or a rename of `path`. */
type NameEditor =
  | { kind: "create_file" | "create_dir"; value: string }
  | { kind: "rename"; path: string; value: string };

type FileMenuTarget = { x: number; y: number; entry: ProductFileEntry };

/**
 * The directory browser tab (design §8): breadcrumb navigation plus a paged
 * entry list. Opening a file delegates to the host, which spawns that file's
 * own viewer tab — every opened file is its own tab, so the browser never
 * loses its place while files are inspected.
 *
 * U11 adds workspace file operations behind a per-row ⋯ menu (or right-click):
 * create/rename/delete go through `POST …/files/ops`, the same authorized
 * write path the runtime's own file tools use — never a bare filesystem
 * bypass. Hidden files and exclude globs are renderer-side visibility only
 * (the listing fetch is unchanged), and delete is an armed two-click item
 * like every other destructive action in the console.
 */
export function FilesPanel({
  workspaceId,
  workspaceRootPath,
  onOpenFile,
}: {
  workspaceId: string;
  workspaceRootPath?: string | null;
  onOpenFile?: (path: string) => void;
}) {
  const { t } = useCopy();
  const client = useMemo(() => createProductApiClient(), []);
  const [prefix, setPrefix] = useState("");
  const [entries, setEntries] = useState<ProductFileEntry[]>([]);
  // Listing and download are independent: starting a download must not discard
  // a page in flight.
  const requestRef = useRef(0);
  const downloadRequestRef = useRef(0);
  useEffect(() => () => {
    requestRef.current += 1;
    downloadRequestRef.current += 1;
  }, [workspaceId]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [scanLimited, setScanLimited] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  // U11: visibility filters and the ops surface.
  const [showHidden, setShowHidden] = useState(false);
  const [excludeRaw, setExcludeRaw] = useState("");
  const [menu, setMenu] = useState<FileMenuTarget | null>(null);
  const [editor, setEditor] = useState<NameEditor | null>(null);
  const [opBusy, setOpBusy] = useState(false);
  const [reloadToken, setReloadToken] = useState(0);

  const excludeGlobs = useMemo(() => compileExcludeGlobs(excludeRaw), [excludeRaw]);
  const visibleEntries = useMemo(
    () => filterFileEntries(entries, { showHidden, excludeGlobs }),
    [entries, showHidden, excludeGlobs],
  );

  useEffect(() => {
    const request = ++requestRef.current;
    const stale = () => requestRef.current !== request;
    async function load() {
      setLoading(true);
      setError(null);
      try {
        const response = await client.listWorkspaceFiles(workspaceId, {
          prefix: prefix || undefined,
          limit: 500,
        });
        if (!stale()) {
          setEntries(response.entries);
          setNextCursor(response.next_cursor ?? null);
          setScanLimited(response.scan_limit_reached ?? false);
        }
      } catch (caught) {
        if (!stale()) {
          setError(caught instanceof Error ? caught.message : "Failed to list files");
        }
      } finally {
        if (!stale()) {
          setLoading(false);
        }
      }
    }
    void load();
    return () => { requestRef.current += 1; };
  }, [client, workspaceId, prefix, reloadToken]);

  async function openFile(entry: ProductFileEntry) {
    if (entry.kind === "directory") {
      setPrefix(entry.path);
      return;
    }
    onOpenFile?.(entry.path);
  }

  async function downloadFile(path: string) {
    const request = ++downloadRequestRef.current;
    const stale = () => downloadRequestRef.current !== request;
    setError(null);
    try {
      await downloadBlob(
        await client.fetchWorkspaceFileDownload(workspaceId, path),
        filenameForPath(path),
      );
    } catch (caught) {
      if (!stale()) {
        setError(caught instanceof Error ? caught.message : "Failed to download file");
      }
    }
  }

  async function revealEntry(entry: ProductFileEntry) {
    setError(null);
    if (!desktopRevealInFolderAvailable() || !workspaceRootPath) {
      setError(t("inspector.filesOps.revealUnavailable"));
      return;
    }
    try {
      await revealDesktopPath(joinWorkspacePath(workspaceRootPath, entry.path));
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : "Failed to reveal file");
    }
  }

  async function applyOp(request: ProductFileOpRequest): Promise<boolean> {
    setOpBusy(true);
    setError(null);
    try {
      await client.applyWorkspaceFileOp(workspaceId, request);
      setReloadToken((token) => token + 1);
      return true;
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : "File operation failed");
      return false;
    } finally {
      setOpBusy(false);
    }
  }

  async function deleteEntry(entry: ProductFileEntry) {
    await applyOp({
      op: "delete",
      path: entry.path,
      ...(entry.kind === "directory" ? { recursive: true } : {}),
    });
  }

  async function copyPath(entry: ProductFileEntry) {
    try {
      await navigator.clipboard?.writeText(entry.path);
    } catch {
      // Clipboard is best-effort; a denied permission is not an error state.
    }
  }

  async function commitEditor() {
    if (!editor) {
      return;
    }
    const name = validateEntryName(editor.value);
    if (name === null) {
      setError(t("inspector.filesOps.invalidName"));
      return;
    }
    const request: ProductFileOpRequest =
      editor.kind === "rename"
        ? {
            op: "rename",
            path: editor.path,
            to_path: `${parentPrefixOf(editor.path)}${name}`,
          }
        : {
            op: editor.kind,
            path: `${prefix ? `${prefix}/` : ""}${name}`,
          };
    if (await applyOp(request)) {
      setEditor(null);
    }
  }

  // Breadcrumb segments: every ancestor prefix is a button back up the tree.
  const breadcrumbs = useMemo(() => {
    const segments = prefix.split("/").filter(Boolean);
    const crumbs: { label: string; path: string }[] = [];
    segments.forEach((segment, index) => {
      crumbs.push({ label: segment, path: segments.slice(0, index + 1).join("/") });
    });
    return crumbs;
  }, [prefix]);

  return (
    <section className="inspector-section" aria-label={t("inspector.files")}>
      <nav
        className="evidence-breadcrumbs"
        aria-label={t("inspector.filesBreadcrumbs")}
      >
        <button
          type="button"
          className="ghost evidence-breadcrumbs__crumb"
          onClick={() => setPrefix("")}
          aria-current={prefix === "" ? "location" : undefined}
        >
          {t("inspector.filesRoot")}
        </button>
        {breadcrumbs.map((crumb, index) => (
          <span key={crumb.path} className="evidence-breadcrumbs__segment">
            <span className="evidence-breadcrumbs__sep" aria-hidden="true">/</span>
            <button
              type="button"
              className="ghost evidence-breadcrumbs__crumb"
              onClick={() => setPrefix(crumb.path)}
              aria-current={index === breadcrumbs.length - 1 ? "location" : undefined}
            >
              {crumb.label}
            </button>
          </span>
        ))}
      </nav>
      <div className="files-panel__toolbar">
        <button
          type="button"
          className="ghost icon-button"
          aria-pressed={showHidden}
          onClick={() => setShowHidden((value) => !value)}
          aria-label={t("inspector.filesOps.showHidden")}
          title={t("inspector.filesOps.showHidden")}
        >
          <FileIcon aria-hidden="true" />
        </button>
        <input
          type="search"
          className="files-panel__exclude"
          value={excludeRaw}
          onChange={(event) => setExcludeRaw(event.target.value)}
          placeholder={t("inspector.filesOps.excludePlaceholder")}
          aria-label={t("inspector.filesOps.exclude")}
        />
        <button
          type="button"
          className="ghost"
          disabled={opBusy}
          onClick={() =>
            setEditor((current) =>
              current?.kind === "create_file"
                ? null
                : { kind: "create_file", value: "" },
            )
          }
        >
          {t("inspector.filesOps.newFile")}
        </button>
        <button
          type="button"
          className="ghost"
          disabled={opBusy}
          onClick={() =>
            setEditor((current) =>
              current?.kind === "create_dir"
                ? null
                : { kind: "create_dir", value: "" },
            )
          }
        >
          {t("inspector.filesOps.newFolder")}
        </button>
      </div>
      {loading && entries.length === 0 ? (
        <p className="inspector-empty-line">{t("inspector.filesLoading")}</p>
      ) : null}
      {error ? (
        <p className="inspector-empty-line" role="alert">
          {error}
        </p>
      ) : null}
      {!loading && !error && visibleEntries.length === 0 ? (
        <InspectorEmpty
          title={t("inspector.filesEmpty")}
          body={
            entries.length > 0
              ? t("inspector.filesOps.allFiltered")
              : t("inspector.filesEmptyBody")
          }
        />
      ) : null}
      <ul className="evidence-file-list">
        {editor && (editor.kind === "create_file" || editor.kind === "create_dir") ? (
          <li className="files-panel__editor">
            <input
              autoFocus
              value={editor.value}
              placeholder={t(
                editor.kind === "create_file"
                  ? "inspector.filesOps.newFileName"
                  : "inspector.filesOps.newFolderName",
              )}
              aria-label={t(
                editor.kind === "create_file"
                  ? "inspector.filesOps.newFileName"
                  : "inspector.filesOps.newFolderName",
              )}
              onChange={(event) =>
                setEditor({ ...editor, value: event.target.value })
              }
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  void commitEditor();
                } else if (event.key === "Escape") {
                  setEditor(null);
                }
              }}
              onBlur={() => {
                // Blur cancels an empty editor; a filled one keeps its text so
                // a stray click does not discard a typed name.
                if (editor.value.trim() === "") {
                  setEditor(null);
                }
              }}
              disabled={opBusy}
            />
          </li>
        ) : null}
        {visibleEntries.map((entry) => (
          <li key={entry.path}>
            {editor?.kind === "rename" && editor.path === entry.path ? (
              <span className="files-panel__editor">
                <input
                  autoFocus
                  value={editor.value}
                  aria-label={t("inspector.filesOps.renameLabel", {
                    name: entry.path,
                  })}
                  onChange={(event) =>
                    setEditor({ ...editor, value: event.target.value })
                  }
                  onKeyDown={(event) => {
                    if (event.key === "Enter") {
                      event.preventDefault();
                      void commitEditor();
                    } else if (event.key === "Escape") {
                      setEditor(null);
                    }
                  }}
                  disabled={opBusy}
                />
              </span>
            ) : (
              <>
                <button
                  type="button"
                  className="ghost evidence-file-list__open"
                  onClick={() => void openFile(entry)}
                  onContextMenu={(event) => {
                    event.preventDefault();
                    setMenu({ x: event.clientX, y: event.clientY, entry });
                  }}
                >
                  {entry.kind === "directory" ? (
                    <ArchiveIcon aria-hidden="true" />
                  ) : (
                    <FileIcon aria-hidden="true" />
                  )}
                  <span>{entry.path.slice(prefix ? prefix.length + 1 : 0) || entry.path}</span>
                  <small>{entry.kind === "directory" ? t("chrome.directory") : formatBytes(entry.size)}</small>
                </button>
                {entry.kind === "file" ? (
                  <button
                    type="button"
                    className="ghost icon-button"
                    onClick={() => void downloadFile(entry.path)}
                    aria-label={t("chrome.download", { name: entry.path })}
                    title={t("chrome.download", { name: entry.path })}
                  >
                    <DownloadIcon />
                  </button>
                ) : null}
                <button
                  type="button"
                  className="ghost icon-button"
                  aria-label={t("inspector.filesOps.menuLabel", { name: entry.path })}
                  aria-haspopup="menu"
                  aria-expanded={menu?.entry.path === entry.path}
                  disabled={opBusy}
                  onClick={(event) => {
                    const rect = event.currentTarget.getBoundingClientRect();
                    setMenu((current) =>
                      current === null
                        ? { x: rect.left, y: rect.bottom + 4, entry }
                        : null,
                    );
                  }}
                >
                  <DotsHorizontalIcon />
                </button>
              </>
            )}
          </li>
        ))}
      </ul>
      {menu !== null ? (
        <FileEntryMenu
          origin={{ x: menu.x, y: menu.y }}
          entry={menu.entry}
          canReveal={desktopRevealInFolderAvailable() && Boolean(workspaceRootPath)}
          onClose={() => setMenu(null)}
          onOpen={() => {
            setMenu(null);
            void openFile(menu.entry);
          }}
          onDownload={() => {
            setMenu(null);
            void downloadFile(menu.entry.path);
          }}
          onRename={() => {
            setEditor({
              kind: "rename",
              path: menu.entry.path,
              value: filenameForPath(menu.entry.path),
            });
            setMenu(null);
          }}
          onCopyPath={() => {
            setMenu(null);
            void copyPath(menu.entry);
          }}
          onReveal={() => {
            setMenu(null);
            void revealEntry(menu.entry);
          }}
          onDelete={() => {
            setMenu(null);
            void deleteEntry(menu.entry);
          }}
        />
      ) : null}
      {nextCursor ? (
        <button type="button" className="ghost" onClick={() => void loadMore()} disabled={loading}>
          {loading ? t("common.loading") : t("chrome.loadMore")}
        </button>
      ) : null}
      {scanLimited ? (
        <p className="inspector-empty-line" role="status">
          {t("chrome.scanLimited")}
        </p>
      ) : null}
    </section>
  );

  async function loadMore() {
    if (!nextCursor || loading) return;
    const request = ++requestRef.current;
    const stale = () => requestRef.current !== request;
    setLoading(true);
    setError(null);
    try {
      const response = await client.listWorkspaceFiles(workspaceId, {
        prefix: prefix || undefined,
        cursor: nextCursor,
        limit: 500,
      });
      if (!stale()) {
        setEntries((current) => [...current, ...response.entries]);
        setNextCursor(response.next_cursor ?? null);
        setScanLimited(response.scan_limit_reached ?? false);
      }
    } catch (caught) {
      if (!stale()) {
        setError(caught instanceof Error ? caught.message : "Failed to load more files");
      }
    } finally {
      if (!stale()) {
        setLoading(false);
      }
    }
  }
}

/**
 * The row's ⋯/context menu, fixed-positioned and portaled into the app frame —
 * the same pattern `SessionRowMenu` uses, so the panel's scroll clipping
 * cannot crop it and a right-click can place it at the pointer. Delete is the
 * armed two-click item every destructive console action uses.
 */
function FileEntryMenu({
  origin,
  entry,
  canReveal,
  onClose,
  onOpen,
  onDownload,
  onRename,
  onCopyPath,
  onReveal,
  onDelete,
}: {
  origin: { x: number; y: number };
  entry: ProductFileEntry;
  canReveal: boolean;
  onClose: () => void;
  onOpen: () => void;
  onDownload: () => void;
  onRename: () => void;
  onCopyPath: () => void;
  onReveal: () => void;
  onDelete: () => void;
}) {
  const { t } = useCopy();
  const { armed, setArmed } = useArmedDelete();
  const menuRef = useRef<HTMLDivElement>(null);
  const [position, setPosition] = useState(origin);

  useLayoutEffect(() => {
    const node = menuRef.current;
    if (!node) {
      return;
    }
    const rect = node.getBoundingClientRect();
    const x = Math.max(
      MENU_MARGIN_PX,
      Math.min(origin.x, window.innerWidth - rect.width - MENU_MARGIN_PX),
    );
    const y = Math.max(
      MENU_MARGIN_PX,
      Math.min(origin.y, window.innerHeight - rect.height - MENU_MARGIN_PX),
    );
    if (x !== origin.x || y !== origin.y) {
      setPosition({ x, y });
    }
  }, [origin]);

  useEffect(() => {
    menuRef.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus();
    function outside(event: PointerEvent) {
      if (
        event.target instanceof Node &&
        !menuRef.current?.contains(event.target)
      ) {
        onClose();
      }
    }
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [onClose]);

  const host =
    typeof document === "undefined"
      ? null
      : (document.querySelector<HTMLElement>(SESSION_HOVER_CARD_SCOPE_SELECTOR) ??
        document.body);
  if (host === null) {
    return null;
  }

  const armKey = `delete:${entry.path}`;
  const name = filenameForPath(entry.path);

  return createPortal(
    <div
      ref={menuRef}
      className="workspace-actions__menu session-row-menu files-panel-menu"
      role="menu"
      aria-label={t("inspector.filesOps.menuLabel", { name: entry.path })}
      style={{ left: position.x, top: position.y }}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node)) {
          setArmed(null);
          onClose();
        }
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          onClose();
          return;
        }
        const items = Array.from(
          event.currentTarget.querySelectorAll<HTMLButtonElement>(
            "button:not(:disabled)",
          ),
        );
        const index = items.indexOf(
          document.activeElement as HTMLButtonElement,
        );
        const next =
          event.key === "Home"
            ? 0
            : event.key === "End"
              ? items.length - 1
              : event.key === "ArrowDown"
                ? (index + 1) % items.length
                : event.key === "ArrowUp"
                  ? (index - 1 + items.length) % items.length
                  : null;
        if (next !== null) {
          event.preventDefault();
          items[next]?.focus();
        }
      }}
    >
      <MenuItem onClick={onOpen}>
        {entry.kind === "directory"
          ? t("inspector.filesOps.openFolder")
          : t("inspector.filesOps.openFile")}
      </MenuItem>
      {entry.kind === "file" ? (
        <MenuItem onClick={onDownload}>
          {t("inspector.filesOps.download")}
        </MenuItem>
      ) : null}
      <MenuItem onClick={onRename}>{t("inspector.filesOps.rename")}</MenuItem>
      <MenuItem onClick={onCopyPath}>{t("inspector.filesOps.copyPath")}</MenuItem>
      {canReveal ? (
        <MenuItem onClick={onReveal}>{t("inspector.filesOps.reveal")}</MenuItem>
      ) : null}
      <div className="session-row-menu__divider" role="separator" />
      <MenuItem
        armed={armed === armKey}
        destructive
        onClick={() => {
          if (armed !== armKey) {
            setArmed(armKey);
            return;
          }
          onDelete();
        }}
      >
        {armed === armKey
          ? t("inspector.filesOps.deleteArmed", { name })
          : t("inspector.filesOps.delete")}
      </MenuItem>
    </div>,
    host,
  );
}

function MenuItem({
  disabled,
  armed,
  destructive,
  title,
  onClick,
  children,
}: {
  disabled?: boolean;
  armed?: boolean;
  destructive?: boolean;
  title?: string;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      role="menuitem"
      className="ghost"
      disabled={disabled}
      data-armed={armed ? "true" : undefined}
      data-destructive={destructive ? "true" : undefined}
      title={title}
      onClick={onClick}
    >
      {children}
    </button>
  );
}

function parentPrefixOf(path: string): string {
  const index = path.lastIndexOf("/");
  return index >= 0 ? path.slice(0, index + 1) : "";
}

function joinWorkspacePath(rootPath: string, path: string): string {
  const root = rootPath.replace(/[\\/]+$/, "");
  // Windows paths accept a forward slash; the desktop host canonicalizes.
  return `${root}/${path}`;
}

async function downloadBlob(blob: Blob, filename: string): Promise<void> {
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  anchor.hidden = true;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 0);
}

function filenameForPath(path: string): string {
  const filename = path.split("/").filter(Boolean).pop();
  return filename || "download";
}

function formatBytes(value: number): string {
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KiB`;
  return `${(value / (1024 * 1024)).toFixed(1)} MiB`;
}
