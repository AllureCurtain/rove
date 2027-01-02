"use client";

import {
  FormEvent,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type CompositionEvent,
  type KeyboardEvent,
  type ReactNode,
  type Ref,
} from "react";
import { PlusIcon, PieChartIcon } from "@radix-ui/react-icons";

import { useCopy } from "../copy/CopyProvider";
import type { ComposerDraftBinding } from "../state/composer-draft-store";
import { useComposerDraft } from "../state/use-composer-draft";
import {
  MAX_PASTE_ATTACHMENTS,
  MAX_PASTE_BYTES,
  codePointLength,
  composeMessageWithAttachments,
  decidePaste,
  plainPasteText,
} from "./composer-paste";
import {
  COMPOSER_MENU_LIMIT,
  detectTrigger,
  fileMentionInsert,
  type ComposerTrigger,
} from "./composer-trigger";
import {
  ATTACHMENT_ACCEPT,
  MAX_FILE_ATTACHMENTS,
  attachmentByteCap,
  decideFileSelection,
  failureCopyKey,
  formatAttachmentBytes,
  hasUnfinishedFiles,
  isRetryableFailure,
  probeFailureFromError,
  requestAttachmentsForSend,
  rowFromUpload,
  rowsFromSendSnapshot,
  sendReferencesFromRows,
  uploadFailureFromError,
  warningCopyKey,
  type ComposerFileFailure,
  type ComposerFileRow,
} from "./composer-files";
import type { ContextUsage } from "./context-usage";
import { ContextUsageRing } from "./ContextUsageRing";
import { useActiveMarker } from "../lib/active-marker";
import {
  useSendKeyPreference,
  type SendKeyPreference,
} from "../state/use-send-key";
import { QuickModelControl } from "../product-v2/QuickModelControl";
import type {
  ProviderProfileRecord,
  SessionModelConfig,
  SessionModelConfigInput,
} from "../state/product-types";
import type {
  ProductAttachmentUpload,
  ProductMessageAttachmentRequest,
  ProductMessageDelivery,
  ProductProviderModelsResponse,
} from "../product/product-api-types";
import { SkillAttachmentControl } from "./SkillAttachmentControl";

export interface ComposerSendOptions {
  skillRefs?: readonly string[];
}

/** Slash command offered in the composer menu, sourced by the product shell. */
export interface ComposerCommand {
  id: string;
  label: string;
  /** Optional draft text inserted in place of the `/query` trigger instead of clearing it. */
  insertText?: string;
  run: () => void;
}

export interface ComposerFileSuggestion {
  path: string;
  directory: boolean;
}

/** The file source caps its own list; the menu only reports the cap. */
export const COMPOSER_FILE_SOURCE_LIMIT = 200;

interface MenuItem {
  key: string;
  label: string;
  accept: () => void;
}

/**
 * The morphing glyph's lifecycle: `"send"` and `"stop"` are the settled sides
 * of the mutex, `"to-stop"` and `"to-send"` the transitions between them. The
 * transient states exist so a swap re-triggers the CSS keyframes; the stem's
 * `animationend` settles them back.
 */
type SendMorphState = "send" | "to-stop" | "stop" | "to-send";

export function Composer({
  draftBinding,
  variant = "session",
  placeholder,
  disabled,
  sendDisabled = false,
  onSendBlocked,
  sendPaused = false,
  busy,
  disabledReason,
  error,
  profiles,
  modelConfig,
  modelConfigSaving,
  textareaRef,
  onSend,
  onUploadAttachment,
  onProbeAttachment,
  onCancel,
  stopping = false,
  runtimeStatus,
  children,
  onLoadProviderModels,
  onModelConfigChange,
  controlError,
  contextUsage,
  onOpenContextTools,
  commands,
  findFiles,
  queuedEditNotice,
  interactionSuppressed = false,
  workspaceId,
  skillRefs,
  onSkillRefsChange,
  onDistillSession,
}: {
  draftBinding?: ComposerDraftBinding;
  /**
   * §9.1: `"home"` is the same composer without the session furniture — the
   * send slot, key bindings, and hint stay identical, while the model control
   * and session-scoped rows only exist where a session does.
   */
  variant?: "session" | "home";
  placeholder?: string;
  disabled: boolean;
  /**
   * §9.2: blocks only the send — the draft stays editable. A submit attempt
   * while blocked fires `onSendBlocked` so the surface can answer inline.
   */
  sendDisabled?: boolean;
  onSendBlocked?: () => void;
  /**
   * A transcript re-read is in flight for the session on screen.
   *
   * The send waits for it, but the composer does not: the reader keeps typing,
   * keeps attaching, and a send pressed in this window is deferred until the
   * read lands instead of being swallowed. Locking the whole surface here is what
   * made a `Control+Enter` right after a stop do nothing — the disabled textarea
   * never even received the keystroke.
   */
  sendPaused?: boolean;
  busy: boolean;
  disabledReason?: string;
  error: string | null;
  profiles: ProviderProfileRecord[];
  modelConfig: SessionModelConfig | null;
  modelConfigSaving: boolean;
  textareaRef?: Ref<HTMLTextAreaElement>;
  onSend: (
    message: string,
    attachments: ProductMessageAttachmentRequest[],
    /**
     * §6.1: `"current_run"` is the Alt+Enter interjection — the send lands in
     * the durable queue and is immediately promoted to steer the live turn.
     * Absent (or when nothing is running) the send is the plain one.
     */
    delivery?: ProductMessageDelivery,
    options?: ComposerSendOptions,
  ) => Promise<boolean> | boolean;
  /**
   * Uploads one file for the active session (R8). Absent disables file
   * attachments entirely — the composer then keeps only its paste chips.
   */
  onUploadAttachment?: (file: File, name: string) => Promise<ProductAttachmentUpload>;
  /**
   * Asks the server whether a restored reference is still readable. Rejects
   * with a typed `ProductApiError` when it is not, and the row says so instead
   * of carrying a dead id into the next send.
   */
  onProbeAttachment?: (attachmentId: string) => Promise<void>;
  onCancel: (hasDraftExtras: () => boolean, submission: Promise<boolean> | null) => void;
  stopping?: boolean;
  runtimeStatus?: ReactNode;
  children?: ReactNode;
  onLoadProviderModels: (profileId: string) => Promise<ProductProviderModelsResponse>;
  onModelConfigChange: (config: SessionModelConfigInput) => Promise<boolean>;
  controlError: string | null;
  contextUsage?: ContextUsage | null;
  onOpenContextTools?: () => void;
  commands?: ComposerCommand[];
  findFiles?: (query: string) => Promise<ComposerFileSuggestion[]>;
  queuedEditNotice?: string | null;
  /**
   * §6: a pending interaction owns the composer's attention while it is
   * waiting — the shell never unmounts (the draft and focus survive), but it
   * crossfades to inert, leaves the accessibility tree, and its run-time
   * error row folds away so the plate is the one alert on the band.
   */
  interactionSuppressed?: boolean;
  /** Active workspace and controlled explicit Skill attachments for this draft. */
  workspaceId?: string;
  skillRefs?: readonly string[];
  onSkillRefsChange?: (refs: string[]) => void;
  /** Present only when the host has a completed, idle session that can distill. */
  onDistillSession?: () => Promise<boolean> | boolean;
}) {
  const { t } = useCopy();
  const draft = useComposerDraft(draftBinding);
  const { text: message, submitting } = draft;
  const displayError = error || (draft.sendFailed ? t("chat.sendUnexpectedError") : null);
  const recallCursor = useRef(-1);
  const attachments = useMemo(
    () => draft.pastes.map((chip) => ({ id: createAttachmentId(), text: chip.text })),
    [draft.pastes],
  );
  const [files, setFiles] = useState<ComposerFileRow[]>([]);
  const selectedSkillRefs = useMemo(
    () => [...new Set(skillRefs ?? [])].sort(),
    [skillRefs],
  );
  const selectedSkillRefsRef = useRef<readonly string[]>(selectedSkillRefs);
  selectedSkillRefsRef.current = selectedSkillRefs;
  const [skillsPanelOpen, setSkillsPanelOpen] = useState(false);
  const [distillBusy, setDistillBusy] = useState(false);

  useEffect(() => {
    setSkillsPanelOpen(false);
  }, [workspaceId]);
  const [fileNotice, setFileNotice] = useState<string | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  // Bytes for a row that failed and may be retried. Cleared the moment a row
  // succeeds or leaves, so a 20 MiB file is never held after it is uploaded.
  const fileBlobsRef = useRef(new Map<string, File>());
  const [dropActive, setDropActive] = useState(false);
  // A pasted file lands with no drag for the outline to follow, so the same
  // highlight is flashed for a beat instead: the composer still answers "the
  // files arrived" in the vocabulary the drop target already established.
  const [pasteFlash, setPasteFlash] = useState(false);
  const pasteFlashTimerRef = useRef<number | null>(null);
  const [pasteNotice, setPasteNotice] = useState<string | null>(null);
  const [trigger, setTrigger] = useState<ComposerTrigger>(null);
  const composingRef = useRef(false);
  const attachmentBytes = useMemo(
    () =>
      attachments.reduce(
        (total, attachment) => total + new TextEncoder().encode(attachment.text).length,
        0,
      ),
    [attachments],
  );

  useEffect(() => {
    setFiles([]);
    fileBlobsRef.current.clear();
    setFileNotice(null);
    setPasteNotice(null);
    setTrigger(null);
    // Attachments belong to one session's draft; they never follow a switch.
  }, [draftBinding?.productSessionId, draftBinding?.workspaceId]);

  useEffect(
    () => () => {
      if (pasteFlashTimerRef.current !== null) {
        window.clearTimeout(pasteFlashTimerRef.current);
      }
    },
    [],
  );

  // A smart stop can restore the send as it was, chips included (design F6).
  // The store carries the chips because the sent message has them folded into
  // its text, and un-folding that would be guesswork. A text-only restore means
  // the chips that were in the composer no longer match it, so they go away.
  const lastRestore = draft.lastRestore;
  useEffect(() => {
    if (lastRestore === null) {
      return;
    }
    const chips = lastRestore.source === "snapshot" ? lastRestore.chips : [];
    setPasteNotice(
      chips.length > 0 ? t("chat.smartStopRestoredPastes", { n: chips.length }) : null,
    );
    // R8: the snapshot carries references, not bytes, so a restored row is
    // shown immediately and then confirmed against the server. A reference the
    // server no longer resolves turns into a visible re-attach row instead of
    // an id that only fails once the message is already on its way.
    const restored =
      lastRestore.source === "snapshot"
        ? rowsFromSendSnapshot(lastRestore.attachments, createAttachmentId)
        : [];
    setFiles(restored);
    setFileNotice(null);
    fileBlobsRef.current.clear();
    if (onProbeAttachment) {
      const probe = onProbeAttachment;
      for (const row of restored) {
        const attachmentId = row.attachmentId;
        if (!attachmentId) {
          continue;
        }
        void probe(attachmentId).catch((error: unknown) => {
          const failure = probeFailureFromError(error);
          setFiles((current) =>
            current.map((candidate) =>
              candidate.id === row.id && candidate.attachmentId === attachmentId
                ? { ...candidate, status: "failed", failure, retrying: false, restored: false }
                : candidate,
            ),
          );
        });
      }
    }
    // The store hands over a fresh object per restore; the copy function is
    // stable and must not re-fire this.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [lastRestore]);

  const [pendingSend, setPendingSend] = useState<string | null>(null);
  /**
   * The draft a deferred send was armed with.
   *
   * The pause is short, but not instantaneous: a reader can keep editing while
   * it lasts. A send only goes out if the draft is the one that was submitted —
   * anything else and the press is spent on the version the reader has since
   * changed, which is nothing anyone asked to send. The delivery intent is
   * armed with it: an Alt+Enter pressed while the transcript re-reads still
   * asks for the live turn once the send lands.
   */
  const pendingSendRef = useRef<{
    text: string;
    chips: string[];
    files: string[];
    skillRefs: string[];
    delivery?: ProductMessageDelivery;
    workspaceId?: string;
    productSessionId?: string;
    store?: ComposerDraftBinding["store"];
  } | null>(null);
  // The outgoing arrow is the "a message just left the composer" flourish: it
  // only flies when a send was accepted a moment ago — never when the slot
  // turns into Stop for another reason (a cleared draft mid-run, a session
  // switch), because then nothing was sent and the flight would lie.
  const lastSendAcceptedAtRef = useRef<number | null>(null);
  const submissionRef = useRef<Promise<boolean> | null>(null);
  const sendKey = useSendKeyPreference();

  const canRequestSubmit =
    Boolean(message.trim()) &&
    !submitting &&
    !interactionSuppressed &&
    !stopping &&
    !disabled &&
    !sendDisabled &&
    // A row that is still uploading, still retrying, or already failed is not
    // something a send may quietly drop: the attachment stays visible until the
    // reader removes it or the upload lands.
    !hasUnfinishedFiles(files);
  const canSubmit = canRequestSubmit && !sendPaused;

  useEffect(() => {
    const armed = pendingSendRef.current;
    if (!armed) {
      return;
    }
    if (
      armed.workspaceId !== draftBinding?.workspaceId ||
      armed.productSessionId !== draftBinding?.productSessionId ||
      armed.store !== draftBinding?.store
    ) {
      pendingSendRef.current = null;
      setPendingSend(null);
      return;
    }
    // A structural lock replaces the pause: the draft is still the reader's, so
    // it stays armed for the next window rather than being sent into a state the
    // shell cannot bind a send to.
    if (disabled) {
      return;
    }
    const changed =
      armed.text !== message ||
      armed.chips.length !== attachments.length ||
      armed.chips.some((chip, index) => chip !== attachments[index]?.text) ||
      armed.files.length !== files.length ||
      armed.files.some((id, index) => id !== files[index]?.id) ||
      armed.skillRefs.length !== selectedSkillRefs.length ||
      armed.skillRefs.some((ref, index) => ref !== selectedSkillRefs[index]);
    if (changed) {
      pendingSendRef.current = null;
      setPendingSend(null);
      return;
    }
    if (sendPaused || submitting || !canSubmit) {
      return;
    }
    const armedDelivery = armed.delivery;
    pendingSendRef.current = null;
    setPendingSend(null);
    void submitDraft(armedDelivery);
    // `submitDraft` reads the current draft, attachments, and rows; every value
    // it reads is in this list.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    attachments,
    canSubmit,
    disabled,
    files,
    message,
    selectedSkillRefs,
    sendPaused,
    submitting,
    draftBinding?.workspaceId,
    draftBinding?.productSessionId,
    draftBinding?.store,
  ]);

  function failureText(failure: ComposerFileFailure, name: string): string {
    return t(failureCopyKey(failure), {
      name,
      limit: formatAttachmentBytes(attachmentByteCap(name)),
      n: MAX_FILE_ATTACHMENTS,
    });
  }

  /**
   * Upload one row, then keep it in step with the result. A failure the server
   * may answer differently next time gets exactly one retry, and that retry is
   * a new upload: an attempt that failed never left an id behind, so a retry
   * cannot reuse one.
   */
  async function uploadFile(rowId: string, file: File): Promise<void> {
    const upload = onUploadAttachment;
    if (!upload) {
      return;
    }
    const attempt = async (isRetry: boolean): Promise<void> => {
      setFiles((current) =>
        current.map((row) =>
          row.id === rowId
            ? { ...row, status: "uploading", failure: undefined, retrying: isRetry }
            : row,
        ),
      );
      try {
        const response = await upload(file, file.name);
        fileBlobsRef.current.delete(rowId);
        setFiles((current) =>
          current.map((row) => (row.id === rowId ? rowFromUpload(rowId, file.name, response) : row)),
        );
      } catch (error) {
        const failure = uploadFailureFromError(error);
        if (!isRetry && isRetryableFailure(failure)) {
          await attempt(true);
          return;
        }
        setFiles((current) =>
          current.map((row) =>
            row.id === rowId ? { ...row, status: "failed", failure, retrying: false } : row,
          ),
        );
      }
    };
    await attempt(false);
  }

  function addFiles(picked: readonly File[]): void {
    if (!onUploadAttachment || picked.length === 0) {
      return;
    }
    const decisions = decideFileSelection(
      picked.map((file) => ({ name: file.name, size: file.size })),
      files.length,
    );
    const accepted: { row: ComposerFileRow; file: File }[] = [];
    let refusal: { failure: ComposerFileFailure; name: string } | null = null;
    for (let index = 0; index < picked.length; index += 1) {
      const file = picked[index];
      const decision = decisions[index];
      if (decision.kind === "accept") {
        accepted.push({
          row: {
            id: createAttachmentId(),
            name: file.name,
            size: file.size,
            status: "uploading",
            warnings: [],
            retrying: false,
            restored: false,
          },
          file,
        });
        continue;
      }
      // One notice per selection: the first refusal is the one worth naming,
      // and the row-level failures below carry everything else.
      if (refusal === null) {
        refusal = { failure: decision.failure, name: file.name };
      }
    }
    if (accepted.length > 0) {
      for (const entry of accepted) {
        fileBlobsRef.current.set(entry.row.id, entry.file);
      }
      setFiles((current) => [...current, ...accepted.map((entry) => entry.row)]);
      setFileNotice(null);
    }
    if (refusal !== null) {
      setFileNotice(failureText(refusal.failure, refusal.name));
    }
    for (const entry of accepted) {
      void uploadFile(entry.row.id, entry.file);
    }
  }

  function removeFile(rowId: string): void {
    fileBlobsRef.current.delete(rowId);
    setFiles((current) => current.filter((row) => row.id !== rowId));
    setFileNotice(null);
  }

  function retryFile(row: ComposerFileRow): void {
    const file = fileBlobsRef.current.get(row.id);
    if (!file) {
      return;
    }
    void uploadFile(row.id, file);
  }

  async function submitDraft(delivery?: ProductMessageDelivery) {
    if (!canSubmit) {
      if (disabled || submitting || interactionSuppressed || stopping) {
        return;
      }
      if (sendDisabled) {
        // §9.2: a blocked send still answers — the surface escalates its hint
        // into an inline message with a direct action.
        if (message.trim()) {
          onSendBlocked?.();
        }
        return;
      }
      if (sendPaused && message.trim() && !hasUnfinishedFiles(files)) {
        // The one press a stop can swallow: the transcript is being re-read for
        // the session on screen, so the send waits for it instead of vanishing.
        // An unfinished attachment still refuses, exactly as it does when the
        // composer is idle, because the bytes are not the server's yet.
        pendingSendRef.current = {
          text: message,
          chips: attachments.map((attachment) => attachment.text),
          files: files.map((row) => row.id),
          skillRefs: [...selectedSkillRefs],
          delivery,
          workspaceId: draftBinding?.workspaceId,
          productSessionId: draftBinding?.productSessionId,
          store: draftBinding?.store,
        };
        setPendingSend(message);
      }
      return;
    }
    // Capture the chips and the attachment references before the send clears
    // them: an accepted send keeps both as this draft's restore snapshot.
    const sentChips = attachments.map((attachment) => ({ text: attachment.text }));
    const sentFiles = sendReferencesFromRows(files);
    const sentAttachments = requestAttachmentsForSend(files);
    const sentSkillRefs = [...selectedSkillRefs];
    const submission = draft.submit(
      async (sent) => {
        const accepted = sentSkillRefs.length > 0
          ? await onSend(
              composeMessageWithAttachments(sent, attachments),
              sentAttachments,
              delivery,
              { skillRefs: sentSkillRefs },
            )
          : await onSend(
              composeMessageWithAttachments(sent, attachments),
              sentAttachments,
              delivery,
            );
        if (accepted) {
          lastSendAcceptedAtRef.current = Date.now();
          const sentRowIds = new Set(files.map((row) => row.id));
          setFiles((current) => current.filter((row) => !sentRowIds.has(row.id)));
          setPasteNotice(null);
          setFileNotice(null);
          if (sentSkillRefs.length > 0 && onSkillRefsChange) {
            // Consume exactly what the durable message accepted. A selection
            // added while the request was in flight belongs to the next draft.
            const sentSet = new Set(sentSkillRefs);
            onSkillRefsChange(
              selectedSkillRefsRef.current.filter((ref) => !sentSet.has(ref)),
            );
          }
          setSkillsPanelOpen(false);
        }
        return accepted;
      },
      sentChips,
      sentFiles,
      !busy,
    );
    submissionRef.current = submission;
    try {
      await submission;
    } finally {
      if (submissionRef.current === submission) {
        submissionRef.current = null;
      }
    }
  }

  function handleSubmit(event: FormEvent) {
    event.preventDefault();
    void submitDraft();
  }

  async function distillSession() {
    if (!onDistillSession || distillBusy || disabled || busy) return;
    setDistillBusy(true);
    try {
      // This is a real host-owned send, not a synthetic draft or a local success
      // state. Saving/enabling any resulting draft remains a separate action.
      await onDistillSession();
    } catch {
      // The host's continuity surface owns the durable-send error. Do not turn
      // a rejected callback into an unhandled event or a local success notice.
    } finally {
      setDistillBusy(false);
    }
  }

  function refreshTrigger(value: string, caret: number | null) {
    if (composingRef.current) {
      // During an IME composition the menu must not follow the pinyin.
      return;
    }
    setTrigger(detectTrigger(value, caret ?? value.length));
  }

  function handlePaste(event: ClipboardEvent<HTMLTextAreaElement>) {
    // Clipboard files (a copied screenshot, a cut image) take the same path as
    // picked or dropped files. An image+text paste attaches the image; the text
    // only falls through to the large-text pipeline when the clipboard carries
    // no files at all.
    const pastedFiles = event.clipboardData.files;
    if (onUploadAttachment && pastedFiles.length > 0) {
      event.preventDefault();
      addFiles(Array.from(pastedFiles));
      if (pasteFlashTimerRef.current !== null) {
        window.clearTimeout(pasteFlashTimerRef.current);
      }
      setPasteFlash(true);
      pasteFlashTimerRef.current = window.setTimeout(() => {
        setPasteFlash(false);
        pasteFlashTimerRef.current = null;
      }, 1_000);
      return;
    }
    const text = plainPasteText(event.clipboardData.getData("text/plain"));
    if (!text) return;
    const decision = decidePaste(text, {
      count: attachments.length,
      bytes: attachmentBytes,
    });
    if (decision.kind === "insert") return;
    event.preventDefault();
    if (decision.kind === "reject") {
      setPasteNotice(
        decision.reason === "too-many"
          ? t("chat.pasteRejectedTooMany", { n: MAX_PASTE_ATTACHMENTS })
          : t("chat.pasteRejectedTooLarge", { n: Math.round(MAX_PASTE_BYTES / 1024) }),
      );
      return;
    }
    draft.setPastes([...draft.pastes, { text }]);
    setPasteNotice(null);
  }

  function handleCompositionStart(_event: CompositionEvent<HTMLTextAreaElement>) {
    composingRef.current = true;
  }

  function handleCompositionEnd(event: CompositionEvent<HTMLTextAreaElement>) {
    composingRef.current = false;
    refreshTrigger(event.currentTarget.value, event.currentTarget.selectionStart);
  }

  // Latest wins: only the newest file query may paint the menu.
  const [fileItems, setFileItems] = useState<ComposerFileSuggestion[]>([]);
  const [fileListCapped, setFileListCapped] = useState(false);
  const filesSequenceRef = useRef(0);
  const fileQuery = trigger?.kind === "file" ? trigger.query : null;
  useEffect(() => {
    if (!findFiles || fileQuery === null) {
      // Bail without dispatching: a fresh [] per run would still schedule a
      // nested update per parent render, which never lets the passive-effect
      // cascade settle during a stream.
      setFileItems((current) => (current.length === 0 ? current : []));
      setFileListCapped((current) => (current ? false : current));
      return;
    }
    const sequence = ++filesSequenceRef.current;
    let cancelled = false;
    findFiles(fileQuery)
      .then((items) => {
        if (cancelled || sequence !== filesSequenceRef.current) {
          return;
        }
        setFileItems(items);
        setFileListCapped(items.length >= COMPOSER_FILE_SOURCE_LIMIT);
      })
      .catch(() => {
        // A failed source shows an empty menu; typing keeps working.
        if (!cancelled && sequence === filesSequenceRef.current) {
          setFileItems([]);
          setFileListCapped(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [fileQuery, findFiles]);

  const menuItems = useMemo<MenuItem[]>(() => {
    if (!trigger) {
      return [];
    }
    if (trigger.kind === "slash") {
      const query = trigger.query.toLocaleLowerCase();
      return (commands ?? [])
        .filter((command) => command.label.toLocaleLowerCase().includes(query))
        .slice(0, COMPOSER_MENU_LIMIT)
        .map((command) => ({
          key: command.id,
          label: command.label,
          accept: () => {
            if (command.insertText !== undefined) {
              replaceTriggerText(command.insertText);
              command.run();
              return;
            }
            command.run();
            clearTriggerText();
          },
        }));
    }
    return fileItems.slice(0, COMPOSER_MENU_LIMIT).map((suggestion) => ({
      key: suggestion.path,
      label: suggestion.path,
      accept: () => {
        acceptFileSuggestion(suggestion);
      },
    }));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [trigger, commands, fileItems, message]);

  const [activeIndex, setActiveIndex] = useState(0);
  // A file trigger keeps its menu open even when the source returned nothing:
  // the empty note lives inside the menu, so the reader can tell "no match"
  // apart from "no trigger". A slash trigger with no matching command closes.
  const menuOpen =
    trigger !== null && (trigger.kind === "file" || menuItems.length > 0);
  useEffect(() => {
    setActiveIndex(0);
  }, [menuItems]);

  // The sliding accent bar beside the active option. One hook instance per
  // composer, so a menu open in two sessions never shares a bar.
  const menuMarker = useActiveMarker<HTMLUListElement>({
    activeSelector: '[data-active="true"]',
  });

  function replaceTriggerText(insertion: string) {
    if (!trigger) {
      return;
    }
    const [start, end] = trigger.range;
    draft.setText(message.slice(0, start) + insertion + message.slice(end));
    setTrigger(null);
  }

  function clearTriggerText() {
    replaceTriggerText("");
  }

  function acceptFileSuggestion(suggestion: ComposerFileSuggestion) {
    if (!trigger) {
      return;
    }
    const [start, end] = trigger.range;
    const insertion = fileMentionInsert(suggestion.path, suggestion.directory);
    draft.setText(message.slice(0, start) + insertion + message.slice(end));
    setTrigger(null);
  }

  function acceptActiveMenuItem() {
    menuItems[activeIndex]?.accept();
  }

  function handleKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (menuOpen && !event.nativeEvent.isComposing) {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        const delta = event.key === "ArrowDown" ? 1 : -1;
        setActiveIndex(
          (current) => (current + delta + menuItems.length) % menuItems.length,
        );
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        setTrigger(null);
        return;
      }
      // Tab must not move focus out while the menu offers a completion.
      if (event.key === "Tab") {
        event.preventDefault();
        acceptActiveMenuItem();
        return;
      }
      if (
        event.key === "Enter" &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.shiftKey &&
        // Alt+Enter is the send/interject binding, not a menu accept.
        !event.altKey
      ) {
        event.preventDefault();
        acceptActiveMenuItem();
        return;
      }
    }
    if ((event.key === "ArrowUp" || event.key === "ArrowDown") && message.trim() === "") {
      const recalled = draft.recall(event.key === "ArrowUp" ? "older" : "newer", recallCursor.current);
      if (recalled) {
        event.preventDefault();
        recallCursor.current = recalled.cursor;
        draft.setText(recalled.text);
      }
      return;
    }
    if (event.key !== "Enter" || event.shiftKey) {
      // Shift+Enter is the newline in every keymap (design §6.2).
      return;
    }
    if (event.nativeEvent.isComposing || event.keyCode === 229) {
      return;
    }
    const altOnly = event.altKey && !event.ctrlKey && !event.metaKey;
    const modOnly = (event.ctrlKey || event.metaKey) && !event.altKey;
    const plain = !event.altKey && !event.ctrlKey && !event.metaKey;
    // Enter-mode sends on Enter (Ctrl/Cmd+Enter stays an alias so the old
    // habit keeps working); mod-enter mode only sends on the chord. Alt+Enter
    // sends in both — it is the interjection binding, not a newline.
    if (!altOnly && !modOnly && !(plain && sendKey === "enter")) {
      return;
    }
    event.preventDefault();
    if (event.repeat) return;
    // Alt+Enter is the interjection: while a turn is running it asks for the
    // current_run delivery, and idle it is just a send.
    void submitDraft(altOnly && busy ? "current_run" : undefined);
  }

  const hasDraftExtras = files.length > 0 || selectedSkillRefs.length > 0;
  const hasDraft = message.length > 0 || attachments.length > 0 || hasDraftExtras || submitting;
  const hasDraftExtrasRef = useRef(hasDraftExtras);
  hasDraftExtrasRef.current = hasDraftExtras;
  const placeholderText = placeholder ?? t("chat.placeholder");

  // The run controls own Stop for the entire turn. The glyph is a single
  // persistent shape — a stem with two arrowhead wings — that morphs between
  // the arrow (send) and the rounded square (stop) instead of swapping icons.
  // The state machine below tracks which side of the mutex is showing; a swap
  // enters through the matching transient state ("to-stop" / "to-send") so the
  // CSS keyframes play, and the stem's `animationend` settles it again, which
  // is what lets a later swap re-trigger the same animation.
  const slotKind: "send" | "stop" = busy ? "stop" : "send";
  const [iconState, setIconState] = useState<SendMorphState>(slotKind);
  const [showOutgoingArrow, setShowOutgoingArrow] = useState(false);
  const slotKindRef = useRef(slotKind);
  useEffect(() => {
    const previous = slotKindRef.current;
    slotKindRef.current = slotKind;
    if (previous === slotKind) {
      return;
    }
    if (slotKind === "stop") {
      setIconState("to-stop");
      const acceptedAt = lastSendAcceptedAtRef.current;
      setShowOutgoingArrow(acceptedAt !== null && Date.now() - acceptedAt < 600);
    } else {
      setIconState("to-send");
      setShowOutgoingArrow(false);
    }
  }, [slotKind]);

  function handleStemAnimationEnd() {
    // Settling the transient state re-arms the animation: a state that stays
    // "to-stop" forever would never play the morph again on the next swap.
    if (iconState === "to-stop") {
      setIconState("stop");
    } else if (iconState === "to-send") {
      setIconState("send");
    }
  }

  const pendingSendLabel = pendingSend !== null ? t("chat.sendQueuedRestoring") : null;

  const sendLabel = variant === "home" && !sendDisabled ? t("home.startTask") : t("chat.send");
  const slot = (
    <span
      className="chat-composer__slot-wrap"
      data-streaming={busy ? "true" : undefined}
      data-pending={pendingSendLabel !== null ? "true" : undefined}
    >
      {slotKind === "stop" && pendingSendLabel === null ? (
        // The rings live in the wrapper, not the button, because the
        // button is overflow-hidden: an inside ring would clip at the
        // button's own edge instead of expanding past it.
        <>
          <span aria-hidden className="chat-composer__ripple" />
          <span aria-hidden className="chat-composer__ripple" />
        </>
      ) : null}
      {slotKind === "stop" ? (
        <button
          // The two sides of the mutex must stay distinct elements: a stop
          // click can hand the draft back synchronously, and reusing this
          // node would leave a `type="submit"` button under the same pointer
          // — the click's own default action would then send the restored
          // draft right back out.
          key="stop"
          type="button"
          className="chat-composer__slot"
          data-slot="stop"
          data-icon-state={iconState}
          disabled={stopping}
          onClick={() => onCancel(() => hasDraftExtrasRef.current, submissionRef.current)}
          aria-label={t("chat.stop")}
          title={t("chat.stop")}
        >
          {showOutgoingArrow ? (
            <span
              aria-hidden
              className="send-morph-outgoing"
              onAnimationEnd={() => setShowOutgoingArrow(false)}
            >
              <span className="send-morph-outgoing__stem" />
              <span className="send-morph-outgoing__side send-morph-outgoing__side--left" />
              <span className="send-morph-outgoing__side send-morph-outgoing__side--right" />
            </span>
          ) : null}
          <span aria-hidden className="send-morph">
            <span className="send-morph__stem" onAnimationEnd={handleStemAnimationEnd} />
            <span className="send-morph__side send-morph__side--left" />
            <span className="send-morph__side send-morph__side--right" />
          </span>
        </button>
      ) : (
        <button
          key="send"
          type="submit"
          className="chat-composer__slot"
          data-slot="send"
          data-icon-state={iconState}
          disabled={!canRequestSubmit || pendingSendLabel !== null}
          aria-busy={pendingSendLabel !== null || undefined}
          aria-label={sendLabel}
          title={pendingSendLabel ?? sendLabel}
        >
          {pendingSendLabel !== null ? (
            <span className="chat-composer__slot-pending">
              <span aria-hidden className="chat-composer__slot-spinner" />
              {/* The label's width animates with the 0fr → 1fr grid trick,
                  so the pill expansion stays in CSS — no JS measurement. */}
              <span className="chat-composer__slot-pending-label">
                <span>{pendingSendLabel}</span>
              </span>
            </span>
          ) : null}
          <span
            aria-hidden
            className="send-morph"
            data-hidden={pendingSendLabel !== null || undefined}
          >
            <span className="send-morph__stem" onAnimationEnd={handleStemAnimationEnd} />
            <span className="send-morph__side send-morph__side--left" />
            <span className="send-morph__side send-morph__side--right" />
          </span>
        </button>
      )}
    </span>
  );

  const form = (
    <form
      className="chat-composer"
      onSubmit={handleSubmit}
      aria-label={placeholderText}
      aria-hidden={interactionSuppressed ? true : undefined}
      inert={interactionSuppressed ? true : undefined}
      data-suppressed={interactionSuppressed ? "true" : undefined}
      data-drop-active={dropActive ? "true" : undefined}
      data-paste-active={pasteFlash ? "true" : undefined}
      onDragOver={(event) => {
        if (!onUploadAttachment || !event.dataTransfer.types.includes("Files")) {
          return;
        }
        // Only a drag that carries files is claimed; a text drag keeps its
        // native target behavior.
        event.preventDefault();
        setDropActive(true);
      }}
      onDragLeave={(event) => {
        if (event.currentTarget.contains(event.relatedTarget as Node | null)) {
          return;
        }
        setDropActive(false);
      }}
      onDrop={(event) => {
        if (!onUploadAttachment) {
          return;
        }
        const picked = Array.from(event.dataTransfer.files);
        setDropActive(false);
        if (picked.length === 0) {
          return;
        }
        event.preventDefault();
        addFiles(picked);
      }}
    >
      {displayError ? (
        <div
          className="chat-error"
          id="composer-error"
          role={interactionSuppressed ? undefined : "alert"}
        >
          {displayError}
        </div>
      ) : null}
      <div className="chat-composer__meta">
        {disabledReason ? <span>{disabledReason}</span> : null}
        {/* The deferred send is announced twice on purpose: this status line is
            the polite live region assistive tech reads, and the send slot's
            pending pill is the in-place visual answer where the press landed. */}
        {pendingSend !== null ? (
          <span role="status">{t("chat.sendQueuedRestoring")}</span>
        ) : null}
        {queuedEditNotice ? <span>{queuedEditNotice}</span> : null}
      </div>
      {dropActive ? (
        <p className="chat-composer__drop-hint" role="status">
          {t("chat.attachmentDropHint")}
        </p>
      ) : null}
      {variant === "session" && workspaceId && onSkillRefsChange && skillsPanelOpen ? (
        <div id="composer-skills-panel" className="chat-composer__skills-panel">
          <SkillAttachmentControl
            workspaceId={workspaceId}
            skillRefs={selectedSkillRefs}
            onSkillRefsChange={onSkillRefsChange}
            disabled={disabled || submitting}
          />
        </div>
      ) : null}
      {variant === "session" && workspaceId && onSkillRefsChange && !skillsPanelOpen && selectedSkillRefs.length > 0 ? (
        <ul
          className="chat-composer__attachments skill-attachment-control__selected"
          aria-label={t("skills.attachment.selectedAriaLabel")}
        >
          {selectedSkillRefs.map((ref) => (
            <li className="file-chip skill-attachment-chip" key={ref}>
              <code>{ref}</code>
              <button
                type="button"
                aria-label={t("skills.attachment.removeAria", { ref })}
                disabled={disabled || submitting}
                onClick={() =>
                  onSkillRefsChange(selectedSkillRefs.filter((item) => item !== ref))
                }
              >
                {t("skills.attachment.remove")}
              </button>
            </li>
          ))}
        </ul>
      ) : null}
      {attachments.length > 0 ? (
        <div className="chat-composer__attachments">
          {attachments.map((attachment) => (
            <div className="paste-chip" key={attachment.id}>
              <details>
                <summary>{t("chat.pasteChip", { count: codePointLength(attachment.text) })}</summary>
                <pre tabIndex={0}>{attachment.text}</pre>
              </details>
              <span className="paste-chip__preview">
                {attachment.text.slice(0, 40)}
                {attachment.text.length > 40 ? "…" : ""}
              </span>
              <button
                type="button"
                className="icon-button"
                aria-label={t("common.close")}
                onClick={() =>
                  draft.setPastes(attachments.filter((item) => item.id !== attachment.id).map(({ text }) => ({ text })))
                }
              >
                ×
              </button>
            </div>
          ))}
        </div>
      ) : null}
      {files.length > 0 ? (
        <div className="chat-composer__files">
          {files.map((row) => (
            <div
              className="file-chip"
              key={row.id}
              data-status={row.status}
              data-restored={row.restored ? "true" : undefined}
            >
              <span className="file-chip__name" title={row.name}>
                {row.name}
              </span>
              <span className="file-chip__meta">
                {row.status === "uploading"
                  ? row.retrying
                    ? t("chat.attachmentRetrying")
                    : t("chat.attachmentUploading")
                  : row.status === "uploaded"
                    ? row.restored
                      ? t("chat.attachmentRestored")
                      : t("chat.attachmentUploaded")
                    : null}
                {row.size > 0 ? ` · ${formatAttachmentBytes(row.size)}` : ""}
              </span>
              {row.status === "uploading" ? (
                // Indeterminate on purpose: `fetch` reports no bytes-uploaded
                // progress, and the server has not answered yet either, so a
                // percentage here would be invented.
                <span
                  className="file-chip__progress"
                  role="progressbar"
                  aria-label={t("chat.attachmentUploading")}
                />
              ) : null}
              {row.status === "failed" && row.failure ? (
                <span className="file-chip__error" role="alert">
                  {failureText(row.failure, row.name)}
                </span>
              ) : null}
              {row.warnings.map((code) => (
                <span className="file-chip__warning" key={code} data-code={code}>
                  {t(warningCopyKey(code))}
                </span>
              ))}
              {row.status === "failed" &&
              row.failure &&
              isRetryableFailure(row.failure) &&
              fileBlobsRef.current.has(row.id) ? (
                // A manual retry is offered on the same terms as the automatic
                // one: only a failure the server may answer differently next
                // time, and only while the bytes are still here to send.
                <button type="button" className="secondary" onClick={() => retryFile(row)}>
                  {t("chat.retry")}
                </button>
              ) : null}
              <button
                type="button"
                className="icon-button"
                aria-label={t("chat.attachmentRemove", { name: row.name })}
                onClick={() => removeFile(row.id)}
              >
                ×
              </button>
            </div>
          ))}
        </div>
      ) : null}
      {fileNotice ? (
        <p className="chat-composer__paste-notice" role="status">
          {fileNotice}
        </p>
      ) : null}
      {pasteNotice ? <p className="chat-composer__paste-notice" role="status">{pasteNotice}</p> : null}
      <div className="chat-composer__row">
        <textarea
          ref={textareaRef}
          aria-label={placeholderText}
          aria-keyshortcuts={sendKeyShortcuts(sendKey)}
          aria-activedescendant={menuOpen ? `composer-menu-item-${activeIndex}` : undefined}
          value={message}
          onChange={(event) => {
            draft.setText(event.target.value);
            refreshTrigger(event.target.value, event.target.selectionStart);
          }}
          onPaste={handlePaste}
          onKeyDown={handleKeyDown}
          onCompositionStart={handleCompositionStart}
          onCompositionEnd={handleCompositionEnd}
          onSelect={(event) => {
            refreshTrigger(event.currentTarget.value, event.currentTarget.selectionStart);
          }}
          placeholder={placeholderText}
          disabled={disabled || submitting}
          aria-invalid={displayError ? "true" : undefined}
          aria-describedby={displayError ? "composer-error" : undefined}
        />
        {menuOpen ? (
          <ul
            ref={menuMarker.containerRef}
            className="composer-menu"
            id="composer-menu"
            role="listbox"
            aria-label={trigger?.kind === "slash" ? t("chat.triggerCommands") : t("chat.triggerFiles")}
          >
            {menuMarker.visible ? (
              // The bar is pure presentation: the listbox rows already carry
              // `aria-activedescendant` selection semantics. It is an `li`
              // because a `<ul>` may only contain list items.
              <li
                ref={menuMarker.markerRef}
                className="active-marker"
                role="presentation"
                aria-hidden="true"
              />
            ) : null}
            {menuItems.map((item, index) => (
              <li
                key={item.key}
                id={`composer-menu-item-${index}`}
                role="option"
                aria-selected={index === activeIndex}
                data-active={index === activeIndex || undefined}
                // PreventDefault keeps the caret (and focus) in the textarea.
                onMouseDown={(event) => {
                  event.preventDefault();
                  item.accept();
                }}
              >
                {item.label}
              </li>
            ))}
            {trigger?.kind === "file" && fileListCapped ? (
              <li className="composer-menu__note" role="presentation">
                {t("chat.triggerFilesLimited", { n: COMPOSER_FILE_SOURCE_LIMIT })}
              </li>
            ) : null}
            {trigger?.kind === "file" && fileItems.length === 0 ? (
              <li className="composer-menu__note" role="presentation">
                {t("chat.triggerNoFiles")}
              </li>
            ) : null}
          </ul>
        ) : null}
      </div>
      {controlError ? <p className="control-queue__error" role="alert">{controlError}</p> : null}
      <div className="chat-composer__controls">
        <div className="chat-composer__tools">
        {onUploadAttachment ? (
          <>
            <input
              ref={fileInputRef}
              type="file"
              multiple
              accept={ATTACHMENT_ACCEPT}
              className="chat-composer__file-input"
              onChange={(event) => {
                // The value is cleared first so picking the same file twice in
                // a row still fires a change event.
                const picked = Array.from(event.target.files ?? []);
                event.target.value = "";
                addFiles(picked);
              }}
            />
            <button
              type="button"
              className="icon-button chat-composer__attach"
              aria-label={t("chat.attachFile")}
              title={t("chat.attachFileHint")}
              disabled={disabled || submitting}
              onClick={() => fileInputRef.current?.click()}
            >
              <PlusIcon />
            </button>
          </>
        ) : null}
        {variant === "session" && workspaceId && onSkillRefsChange ? (
          <button
            type="button"
            className="icon-button chat-composer__skills-toggle"
            disabled={disabled || submitting}
            aria-expanded={skillsPanelOpen}
            aria-controls={skillsPanelOpen ? "composer-skills-panel" : undefined}
            aria-label={t("skills.attachment.label")}
            title={t("skills.attachment.label")}
            onClick={() => setSkillsPanelOpen((open) => !open)}
          >
            <span className="chat-composer__skills-toggle-label">
              Skills{selectedSkillRefs.length > 0 ? ` (${selectedSkillRefs.length})` : ""}
            </span>
          </button>
        ) : null}
        {/* The model control and review launcher are session furniture: the
            home variant has no session yet, so its controls row carries only
            the persistent key hint. */}
        {variant === "session" ? (
          modelConfig ? (
            <QuickModelControl
              profiles={profiles}
              modelConfig={modelConfig}
              saving={modelConfigSaving}
              loadProviderModels={onLoadProviderModels}
              onModelConfigChange={onModelConfigChange}
            />
          ) : (
            <span>{t("chat.disabledSettings")}</span>
          )
        ) : null}
        </div>
        <div className="chat-composer__actions">
          {onDistillSession ? (
            <button
              type="button"
              className="secondary"
              disabled={disabled || busy || distillBusy}
              aria-busy={distillBusy || undefined}
              onClick={() => void distillSession()}
              title={t("skills.distill.title")}
            >
              {distillBusy ? t("skills.distill.pending") : t("skills.distill.action")}
            </button>
          ) : null}
          {/* §6.2: the binding is persistent furniture, not placeholder copy —
              it stays readable while a draft is being typed and follows the
              send-key preference. */}
          <span className="chat-composer__sendkey-hint">
            {busy
              ? t("chat.queueKeyHint", { key: sendKey === "enter" ? "Enter" : "Ctrl+Enter" }) + " · " + t("chat.sendKeyHintAltEnter")
              : sendKeyHint(sendKey, t)}
          </span>
          {contextUsage && contextUsage.used > 0 ? (
            <ContextUsageRing usage={contextUsage} onOpenContextTools={onOpenContextTools} />
          ) : onOpenContextTools ? (
            <button type="button" className="context-usage" onClick={onOpenContextTools}
              aria-label={t("chat.contextTools")} title={t("chat.contextTools")}>
              <PieChartIcon />
            </button>
          ) : null}
          {!busy ? slot : null}
        </div>
      </div>
      {busy && (hasDraft || pendingSend) ? (
        <div className="field-actions composer-delivery">
          <button type="button" className="secondary" disabled={!canRequestSubmit || !!pendingSend}
            title={t("chat.sendWhileRunningHint")} onClick={() => void submitDraft("current_run")}>
            {t("chat.interject")}
          </button>
          <button type="submit" disabled={!canRequestSubmit || !!pendingSend}>
            {pendingSendLabel ?? t("chat.queueFollowup")}
          </button>
        </div>
      ) : null}
    </form>
  );

  return (
    <>
      {busy ? (
        <div className="task-controls">
          {runtimeStatus}
          {slot}
        </div>
      ) : null}
      {children}
      {form}
    </>
  );
}

function sendKeyShortcuts(sendKey: SendKeyPreference): string {
  // The chords the composer actually answers to, in preference order.
  return sendKey === "enter"
    ? "Enter Alt+Enter Control+Enter Meta+Enter"
    : "Control+Enter Meta+Enter Alt+Enter";
}

function sendKeyHint(
  sendKey: SendKeyPreference,
  t: (path: string) => string,
): string {
  const send =
    sendKey === "enter"
      ? t("chat.sendKeyHintEnter")
      : t("chat.sendKeyHintModEnter");
  const newline =
    sendKey === "enter"
      ? t("chat.sendKeyHintShiftEnter")
      : t("chat.sendKeyHintPlainEnter");
  return [send, newline, t("chat.sendKeyHintAltEnter")].join(" · ");
}

function createAttachmentId(): string {
  if (typeof crypto !== "undefined" && "randomUUID" in crypto) {
    return crypto.randomUUID();
  }
  return `paste_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 12)}`;
}
