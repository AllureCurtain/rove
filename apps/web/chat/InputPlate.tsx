"use client";

import { QuestionMarkCircledIcon } from "@radix-ui/react-icons";
import { useEffect, useRef, useState, type FormEvent } from "react";

import { useCopy } from "../copy/CopyProvider";
import type { TranscriptInputView } from "../lib/rove-state";

const OTHER_OPTION_VALUE = "__other__";

/**
 * The pending-input card on the composer plate (design §6): while a run waits
 * on `request_input`, the question lives beside the composer — in the same
 * single pending-interaction slot the plan-approval bar owns — instead of an
 * inline transcript row. Once answered or closed the transcript's own card
 * stays as evidence; this plate renders nothing.
 *
 * With no `options` the card is the same single prompt + free-text field the
 * inline card always was. With `options` it renders a single-choice wizard:
 * a radio per offered option plus an always-present "Other" free-text path,
 * because the resolve contract still takes a plain string — a pick submits
 * the option's label as the answer.
 */
export function InputPlate({
  input,
  busy,
  onSubmit,
  onCancel,
  cancelBusy = false,
}: {
  input: TranscriptInputView;
  busy: boolean;
  onSubmit: (inputId: string, answer: string) => void;
  onCancel?: () => Promise<void>;
  cancelBusy?: boolean;
}) {
  const { t } = useCopy();
  const options = input.options ?? [];
  const hasOptions = options.length > 0;
  const [selected, setSelected] = useState<string | null>(null);
  const [freeText, setFreeText] = useState("");
  const answerRef = useRef<HTMLInputElement>(null);

  const isOther = !hasOptions || selected === OTHER_OPTION_VALUE;
  const pickedOption = hasOptions
    ? options.find((option) => option.id === selected)
    : undefined;
  const answer = pickedOption ? pickedOption.label.trim() : freeText.trim();
  const canSubmit = !busy && answer.length > 0 && (hasOptions ? selected !== null : true);

  useEffect(() => {
    if (isOther && selected === OTHER_OPTION_VALUE) {
      answerRef.current?.focus();
    }
  }, [isOther, selected]);

  function handleSubmit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) {
      return;
    }
    onSubmit(input.id, answer);
  }

  return (
    <section
      className="input-plate"
      aria-label={t("chat.inputCardTitle")}
      role="alert"
    >
      <div className="input-plate__head">
        <QuestionMarkCircledIcon aria-hidden="true" />
        <span className="input-plate__title">{t("chat.inputCardTitle")}</span>
        {busy ? <span role="status">{t("chat.inputCardSubmitting")}</span> : null}
      </div>
      <p className="input-plate__prompt">{input.prompt}</p>
      <form className="input-plate__form" onSubmit={handleSubmit}>
        {hasOptions ? (
          <ul className="input-plate__options" role="radiogroup" aria-label={input.prompt}>
            {options.map((option) => (
              <li key={option.id}>
                <label className="input-plate__option" data-checked={selected === option.id || undefined}>
                  <input
                    type="radio"
                    name={`input-plate-${input.id}`}
                    value={option.id}
                    checked={selected === option.id}
                    disabled={busy}
                    onChange={() => setSelected(option.id)}
                  />
                  <span className="input-plate__option-label">{option.label}</span>
                  {option.description ? (
                    <span className="input-plate__option-description">{option.description}</span>
                  ) : null}
                </label>
              </li>
            ))}
            <li>
              <label className="input-plate__option" data-checked={selected === OTHER_OPTION_VALUE || undefined}>
                <input
                  type="radio"
                  name={`input-plate-${input.id}`}
                  value={OTHER_OPTION_VALUE}
                  checked={selected === OTHER_OPTION_VALUE}
                  disabled={busy}
                  onChange={() => setSelected(OTHER_OPTION_VALUE)}
                />
                <span className="input-plate__option-label">{t("chat.wizardOther")}</span>
              </label>
            </li>
          </ul>
        ) : null}
        {isOther ? (
          <div className="chat-composer__row">
            <input
              ref={answerRef}
              type="text"
              value={freeText}
              onChange={(event) => setFreeText(event.target.value)}
              placeholder={t("chat.inputCardPlaceholder")}
              disabled={busy}
              aria-label={input.prompt}
            />
          </div>
        ) : null}
        <div className="field-actions">
          {onCancel ? (
            <button type="button" className="secondary" disabled={cancelBusy} onClick={() => void onCancel()}>
              {cancelBusy ? t("common.loading") : t("chat.stop")}
            </button>
          ) : null}
          <button type="submit" disabled={!canSubmit}>
            {t("chat.send")}
          </button>
        </div>
      </form>
    </section>
  );
}
