"use client";

import { CheckIcon, ReloadIcon } from "@radix-ui/react-icons";
import { useRef, useState, type FormEvent } from "react";

import type { Subtask, SubtaskAttempt } from "../product/collaboration-client";
import { appendAttemptStatusMessage, nextIdempotencyKey } from "./model";

export function AppendComposer({
  task,
  attempts,
  disabled,
  onSubmit,
}: {
  task: Subtask;
  attempts: SubtaskAttempt[];
  disabled: boolean;
  onSubmit: (content: string, key: string) => Promise<SubtaskAttempt>;
}) {
  const [content, setContent] = useState("");
  const [sending, setSending] = useState(false);
  const [status, setStatus] = useState<string | null>(null);
  const [acceptedAttempt, setAcceptedAttempt] = useState<SubtaskAttempt | null>(null);
  const keyRef = useRef<string | null>(null);
  const inputId = `subtask-message-${task.id}`;
  const currentAcceptedAttempt = acceptedAttempt
    ? attempts.find((attempt) => attempt.attempt_no === acceptedAttempt.attempt_no) ?? acceptedAttempt
    : null;
  const visibleStatus = currentAcceptedAttempt
    ? appendAttemptStatusMessage(currentAcceptedAttempt)
    : status;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!content.trim() || sending || disabled) return;
    keyRef.current = nextIdempotencyKey(keyRef.current);
    setAcceptedAttempt(null);
    setSending(true);
    setStatus("发送中…");
    try {
      const attempt = await onSubmit(content, keyRef.current);
      setAcceptedAttempt(attempt);
      setStatus(appendAttemptStatusMessage(attempt));
      setContent("");
      keyRef.current = null;
    } catch (caught) {
      setStatus(
        `发送失败：${caught instanceof Error ? caught.message : "请重试"}。再次发送会复用同一幂等键，不会重复执行。`,
      );
    } finally {
      setSending(false);
    }
  }

  return (
    <form className="collaboration-composer" onSubmit={(event) => void submit(event)}>
      <label htmlFor={inputId}>向子任务追加内容</label>
      <textarea
        id={inputId}
        rows={3}
        value={content}
        onChange={(event) => setContent(event.target.value)}
        disabled={sending || disabled || task.status === "stopping"}
        placeholder={
          task.status === "completed" || task.status === "stopped"
            ? "继续这个子任务；会创建新的追加尝试并保留历史"
            : "补充上下文或修正当前执行方向"
        }
      />
      <div className="collaboration-composer__actions">
        <span role="status" aria-live="polite" data-error={visibleStatus?.startsWith("发送失败") ? "true" : undefined}>
          {visibleStatus ?? "发送失败后可安全重试；同一请求使用相同幂等键。"}
        </span>
        <button
          type="submit"
          disabled={sending || disabled || !content.trim() || task.status === "stopping"}
        >
          {sending ? <ReloadIcon className="collaboration-spin" /> : <CheckIcon />}
          {sending ? "发送中…" : "发送"}
        </button>
      </div>
    </form>
  );
}
