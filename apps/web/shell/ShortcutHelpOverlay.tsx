"use client";

import { Cross2Icon } from "@radix-ui/react-icons";
import { useEffect, useRef } from "react";

import { useCopy } from "../copy/CopyProvider";
import type { ShortcutHelpGroup } from "./shortcut-help";

/**
 * The `?` cheat sheet: a modal list of every chord the shell answers to.
 *
 * Rows arrive pre-built from `buildShortcutHelpGroups`; the component only
 * renders them and owns the modal chrome — focus on open, focus restore on
 * close, Escape and backdrop dismissal — the same contract `CommandPalette`
 * and the export dialog already follow.
 */
export function ShortcutHelpOverlay({
  open,
  groups,
  onClose,
}: {
  open: boolean;
  groups: readonly ShortcutHelpGroup[];
  onClose: () => void;
}) {
  const { t } = useCopy();
  const closeRef = useRef<HTMLButtonElement>(null);
  const restoreFocusRef = useRef<HTMLElement | null>(null);

  // Opening hands focus to the close button so the dialog is keyboard-held
  // immediately; closing gives the focus back to whatever summoned it.
  useEffect(() => {
    if (!open) {
      return;
    }
    restoreFocusRef.current =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    const frame = window.requestAnimationFrame(() => closeRef.current?.focus());
    return () => window.cancelAnimationFrame(frame);
  }, [open]);

  useEffect(() => {
    if (open) {
      return;
    }
    restoreFocusRef.current?.focus();
    restoreFocusRef.current = null;
  }, [open]);

  if (!open) {
    return null;
  }

  return (
    <div
      className="modal-backdrop shortcut-help-backdrop"
      role="presentation"
      onClick={(event) => {
        if (event.target === event.currentTarget) {
          onClose();
        }
      }}
    >
      <div
        className="modal-card shortcut-help"
        role="dialog"
        aria-modal="true"
        aria-labelledby="shortcut-help-title"
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            // stopPropagation keeps this Escape from also closing a drawer or
            // panel behind the overlay.
            event.preventDefault();
            event.stopPropagation();
            onClose();
          }
        }}
      >
        <div className="inspector-section__heading">
          <h2 id="shortcut-help-title">{t("shortcutHelp.title")}</h2>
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
        <div className="shortcut-help__groups">
          {groups.map((group) => (
            <section
              key={group.key}
              className="shortcut-help__group"
              aria-label={t(`shortcutHelp.group.${group.key}`)}
            >
              <h3 className="shortcut-help__group-title">
                {t(`shortcutHelp.group.${group.key}`)}
              </h3>
              <dl className="shortcut-help__rows">
                {group.rows
                  .filter((row) => row.keys !== null)
                  .map((row) => (
                    <div className="shortcut-help__row" key={row.id}>
                      <dt className="shortcut-help__keys">
                        <kbd>{row.keys}</kbd>
                      </dt>
                      <dd className="shortcut-help__action">
                        <strong>{t(row.titleKey)}</strong>
                        <span>{t(row.descriptionKey)}</span>
                      </dd>
                    </div>
                  ))}
              </dl>
            </section>
          ))}
        </div>
      </div>
    </div>
  );
}
