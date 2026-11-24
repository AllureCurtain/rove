import {
  effectiveShortcutBinding,
  KEYBOARD_SHORTCUTS,
} from "../settings/keyboard-settings-model";
import {
  formatShortcutBinding,
  type ShortcutOverride,
} from "../settings/keybindings";
import type { SendKeyPreference } from "../state/use-send-key";

/**
 * The cheat-sheet model behind `ShortcutHelpOverlay`.
 *
 * Two data sources feed the same row shape: the bindable shortcut registry —
 * resolved through `effectiveShortcutBinding` so a re-bound or unbound chord is
 * shown as it actually is — and the composer's fixed keys, which live in
 * `Composer.handleKeyDown` rather than the registry. Keeping the builder pure
 * means the rendered rows are testable without a DOM, and the overlay stays a
 * view.
 */

export type ShortcutHelpGroupKey = "global" | "composer";

export interface ShortcutHelpRow {
  /** Stable per row: the action id for registry entries, a fixed key otherwise. */
  id: string;
  /** The chord label to render, or null when the reader unbound the action. */
  keys: string | null;
  /** Copy path for the title column. */
  titleKey: string;
  /** Copy path for the description column. */
  descriptionKey: string;
}

export interface ShortcutHelpGroup {
  key: ShortcutHelpGroupKey;
  rows: ShortcutHelpRow[];
}

const GLOBAL_ROW_COPY: Record<string, { titleKey: string; descriptionKey: string }> = {
  "focus-composer": {
    titleKey: "shortcutHelp.focusComposer",
    descriptionKey: "shortcutHelp.focusComposerDesc",
  },
  "new-session": {
    titleKey: "shortcutHelp.newSession",
    descriptionKey: "shortcutHelp.newSessionDesc",
  },
  "open-settings": {
    titleKey: "shortcutHelp.openSettings",
    descriptionKey: "shortcutHelp.openSettingsDesc",
  },
  "toggle-inspector": {
    titleKey: "shortcutHelp.toggleInspector",
    descriptionKey: "shortcutHelp.toggleInspectorDesc",
  },
  "open-command-palette": {
    titleKey: "shortcutHelp.openCommandPalette",
    descriptionKey: "shortcutHelp.openCommandPaletteDesc",
  },
};

/**
 * Composer keys verified against `Composer.handleKeyDown`: Enter/Shift+Enter
 * follow the send-key preference, Alt+Enter interjects in either mode, the
 * arrows recall sent drafts while the field is empty, and Escape dismisses the
 * trigger menu. `Ctrl/Cmd+Enter` is an always-on send alias in both modes, so
 * it is listed once under its own row.
 */
function composerRows(sendKey: SendKeyPreference): ShortcutHelpRow[] {
  const rows: ShortcutHelpRow[] = [
    {
      id: "composer-send",
      keys: sendKey === "enter" ? "Enter" : "Ctrl / Cmd + Enter",
      titleKey: "shortcutHelp.composerSend",
      descriptionKey:
        sendKey === "enter"
          ? "shortcutHelp.composerSendEnterDesc"
          : "shortcutHelp.composerSendModEnterDesc",
    },
    {
      id: "composer-newline",
      keys: sendKey === "enter" ? "Shift + Enter" : "Enter",
      titleKey: "shortcutHelp.composerNewline",
      descriptionKey: "shortcutHelp.composerNewlineDesc",
    },
    {
      id: "composer-send-alias",
      keys: sendKey === "enter" ? "Ctrl / Cmd + Enter" : null,
      titleKey: "shortcutHelp.composerSendAlias",
      descriptionKey: "shortcutHelp.composerSendAliasDesc",
    },
    {
      id: "composer-interject",
      keys: "Alt + Enter",
      titleKey: "shortcutHelp.composerInterject",
      descriptionKey: "shortcutHelp.composerInterjectDesc",
    },
    {
      id: "composer-recall",
      keys: "↑ / ↓",
      titleKey: "shortcutHelp.composerRecall",
      descriptionKey: "shortcutHelp.composerRecallDesc",
    },
    {
      id: "composer-escape",
      keys: "Esc",
      titleKey: "shortcutHelp.composerEscape",
      descriptionKey: "shortcutHelp.composerEscapeDesc",
    },
  ];
  // The mod-enter mode has no separate Ctrl/Cmd+Enter alias — it is already the
  // send row — so that row's binding is null and the overlay drops it.
  return rows;
}

/** The help overlay's own trigger, listed at the top of the global group. */
const HELP_ROW: ShortcutHelpRow = {
  id: "show-shortcut-help",
  keys: "?",
  titleKey: "shortcutHelp.showHelp",
  descriptionKey: "shortcutHelp.showHelpDesc",
};

export function buildShortcutHelpGroups(
  overrides: Readonly<Record<string, ShortcutOverride>>,
  sendKey: SendKeyPreference,
): ShortcutHelpGroup[] {
  const globalRows: ShortcutHelpRow[] = [HELP_ROW];
  for (const descriptor of KEYBOARD_SHORTCUTS) {
    const binding = effectiveShortcutBinding(descriptor, overrides);
    const copy = GLOBAL_ROW_COPY[descriptor.action];
    globalRows.push({
      id: descriptor.action,
      keys: binding === null ? null : formatShortcutBinding(binding),
      titleKey: copy.titleKey,
      descriptionKey: copy.descriptionKey,
    });
  }
  return [
    { key: "global", rows: globalRows },
    { key: "composer", rows: composerRows(sendKey) },
  ];
}
