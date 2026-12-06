"use client";

import {
  useEffect,
  useId,
  useMemo,
  useState,
  type ChangeEvent,
} from "react";

import { useCopy } from "../copy/CopyProvider";
import {
  createWorkbenchApiClient,
  type WorkbenchApiClient,
} from "../product/product-client";
import {
  MAX_WORKBENCH_SKILL_REFS,
  type ProductSkillView,
} from "../product/product-api-types";

export interface SkillAttachmentControlProps {
  workspaceId: string;
  skillRefs: readonly string[];
  onSkillRefsChange: (refs: string[]) => void;
  disabled?: boolean;
  /** Test/host transport injection. Production defaults to the real same-origin API. */
  client?: Pick<WorkbenchApiClient, "listSkills">;
  label?: string;
}

type LoadState = "loading" | "ready" | "error";

type Translator = (
  path: string,
  params?: Record<string, string | number>,
) => string;

/**
 * Metadata-only Skill attachment control. The list route deliberately supplies
 * blockers, versions and trust facts without returning a Skill body or resource
 * content. The server resolves the selected refs again when a run is accepted.
 */
export function SkillAttachmentControl({
  workspaceId,
  skillRefs,
  onSkillRefsChange,
  disabled = false,
  client,
  label,
}: SkillAttachmentControlProps) {
  const { t } = useCopy();
  const effectiveLabel = label ?? t("skills.attachment.label");
  const selectId = useId();
  const helpId = `${selectId}-help`;
  const [skills, setSkills] = useState<ProductSkillView[]>([]);
  const [loadState, setLoadState] = useState<LoadState>("loading");
  const [loadError, setLoadError] = useState<string | null>(null);
  const [selectionError, setSelectionError] = useState<string | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    let current = true;
    setLoadState("loading");
    setLoadError(null);
    setSelectionError(null);
    // Never show one workspace's version/trust metadata while another is loading.
    setSkills([]);
    const api = client ?? createWorkbenchApiClient();
    void api
      .listSkills(workspaceId, { signal: controller.signal })
      .then((response) => {
        if (!current) return;
        if (response.workspace_id !== workspaceId) {
          throw new Error(t("skills.attachment.workspaceMismatch"));
        }
        setSkills(response.skills);
        setLoadState("ready");
      })
      .catch((error: unknown) => {
        if (!current || controller.signal.aborted) return;
        setSkills([]);
        setLoadState("error");
        setLoadError(
          error instanceof Error ? error.message : t("skills.attachment.loadErrorFallback"),
        );
      });
    return () => {
      current = false;
      controller.abort();
    };
  }, [client, t, workspaceId, reloadNonce]);

  const selectedRefs = useMemo(
    () => [...new Set(skillRefs)].sort(),
    [skillRefs],
  );
  const byRef = useMemo(
    () => new Map(skills.map((skill) => [skill.skill_ref, skill])),
    [skills],
  );
  const grouped = useMemo(
    () => ({
      global: skills.filter((skill) => skill.skill_ref.startsWith("global:")),
      workspace: skills.filter((skill) => skill.skill_ref.startsWith("workspace:")),
    }),
    [skills],
  );

  function remove(ref: string) {
    setSelectionError(null);
    onSkillRefsChange(selectedRefs.filter((candidate) => candidate !== ref));
  }

  function onSelectionChange(event: ChangeEvent<HTMLSelectElement>) {
    const next = [...new Set(Array.from(event.currentTarget.selectedOptions, (option) => option.value))].sort();
    if (next.length > MAX_WORKBENCH_SKILL_REFS) {
      setSelectionError(
        t("skills.attachment.maxSelected", { max: MAX_WORKBENCH_SKILL_REFS }),
      );
      return;
    }
    // A disabled option cannot be newly selected through the native control.
    // Keep this guard as well for programmatic/restore paths: a known blocker
    // must never become attachable merely because its ref was already present.
    const blocked = next.find((ref) => {
      const skill = byRef.get(ref);
      return skill !== undefined && !skillIsSelectable(skill) && !skillRefs.includes(ref);
    });
    if (blocked) {
      setSelectionError(
        t("skills.attachment.blockedError", {
          ref: blocked,
          reason: skillBlockReason(byRef.get(blocked)!, t) ?? "",
        }),
      );
      return;
    }
    setSelectionError(null);
    onSkillRefsChange(next);
  }

  return (
    <section className="skill-attachment-control" aria-label={effectiveLabel}>
      <div className="skill-attachment-control__heading">
        <label htmlFor={selectId}>{effectiveLabel}</label>
        <span className="collaboration-muted">{selectedRefs.length}/{MAX_WORKBENCH_SKILL_REFS}</span>
      </div>
      <select
        id={selectId}
        multiple
        value={selectedRefs}
        disabled={disabled || loadState !== "ready"}
        aria-describedby={helpId}
        aria-busy={loadState === "loading"}
        onChange={onSelectionChange}
        size={Math.max(2, Math.min(6, skills.length))}
      >
        <SkillOptgroup
          label={t("skills.attachment.globalGroup")}
          skills={grouped.global}
          selectedRefs={selectedRefs}
          t={t}
        />
        <SkillOptgroup
          label={t("skills.attachment.workspaceGroup")}
          skills={grouped.workspace}
          selectedRefs={selectedRefs}
          t={t}
        />
      </select>
      <p id={helpId} className="collaboration-muted">
        {t("skills.attachment.help")}
      </p>
      {loadState === "loading" ? <p role="status">{t("skills.attachment.loading")}</p> : null}
      {loadState === "error" ? (
        <div className="collaboration-inline-error" role="alert">
          <p>{t("skills.attachment.loadError", { error: loadError ?? "" })}</p>
          <button
            type="button"
            className="secondary"
            disabled={disabled}
            onClick={() => setReloadNonce((value) => value + 1)}
          >
            {t("skills.attachment.retry")}
          </button>
        </div>
      ) : null}
      {loadState === "ready" && skills.length === 0 ? (
        <p className="collaboration-muted">{t("skills.attachment.empty")}</p>
      ) : null}
      {selectionError ? <p role="alert">{selectionError}</p> : null}
      {selectedRefs.length > 0 ? (
        <ul
          className="chat-composer__attachments skill-attachment-control__selected"
          aria-label={t("skills.attachment.selectedAriaLabel")}
        >
          {selectedRefs.map((ref) => {
            const skill = byRef.get(ref);
            const summary = skill?.summary;
            const title = summary?.title || summary?.name || ref;
            const blocked = skill !== undefined && !skillIsSelectable(skill);
            return (
              <li className="file-chip skill-attachment-chip" key={ref} data-blocked={blocked || skill === undefined || undefined}>
                <span className="file-chip__name">{title}</span>
                <code>{ref}</code>
                <span className="file-chip__meta">
                  {summary ? `v${summary.version} · ${summary.trust}` : t("skills.attachment.metadataUnavailable")}
                </span>
                {summary?.description ? <span>{summary.description}</span> : null}
                {blocked ? (
                  <span className="collaboration-inline-error">
                    {skillBlockReason(skill, t)}
                  </span>
                ) : null}
                {skill === undefined && loadState === "ready" ? (
                  <span className="collaboration-inline-error">{t("skills.attachment.notInCatalog")}</span>
                ) : null}
                <button
                  type="button"
                  className="icon-button"
                  disabled={disabled}
                  onClick={() => remove(ref)}
                  aria-label={t("skills.attachment.removeAriaLabel", { ref })}
                  title={t("skills.attachment.removeTitle", { ref })}
                >
                  ×
                </button>
              </li>
            );
          })}
        </ul>
      ) : null}
    </section>
  );
}

function SkillOptgroup({
  label,
  skills,
  selectedRefs,
  t,
}: {
  label: string;
  skills: ProductSkillView[];
  selectedRefs: readonly string[];
  t: Translator;
}) {
  return (
    <optgroup label={label}>
      {skills.map((skill) => {
        const summary = skill.summary;
        const title = summary?.title || summary?.name || skill.skill_ref;
        const blockedReason = skillBlockReason(skill, t);
        const version = summary ? ` · v${summary.version}` : "";
        const trust = summary ? ` · ${summary.trust}` : "";
        return (
          <option
            key={skill.skill_ref}
            value={skill.skill_ref}
            disabled={!skillIsSelectable(skill)}
            // A previously selected ref can become blocked after metadata reload.
            // It remains visible so its remove chip can consume the stale binding.
            aria-label={`${title} ${skill.skill_ref}${version}${trust}${blockedReason ? ` · ${blockedReason}` : ""}`}
          >
            {title}{version}{trust}{blockedReason ? ` · ${blockedReason}` : t("skills.attachment.optionEligible")}
            {selectedRefs.includes(skill.skill_ref) ? t("skills.attachment.optionSelected") : ""}
          </option>
        );
      })}
    </optgroup>
  );
}

export function skillIsSelectable(skill: ProductSkillView): boolean {
  return skill.enabled && skill.summary?.eligible === true && !skill.blocked_reason && !skill.error;
}

export function skillBlockReason(skill: ProductSkillView, t?: Translator): string | null {
  if (skillIsSelectable(skill)) return null;
  const reasons = [
    !skill.enabled ? (t ? t("skills.attachment.blockDisabled") : "Disabled") : null,
    skill.blocked_reason,
    skill.error,
    ...(skill.summary?.ineligibility_codes ?? []).map((code) =>
      code === "disabled"
        ? null
        : code.startsWith("project_trust")
          ? (t ? t("skills.attachment.blockTrust", { code }) : `Trust blocked: ${code}`)
          : code,
    ),
  ].filter((reason): reason is string => Boolean(reason));
  return [...new Set(reasons)].join(" · ") || (t ? t("skills.attachment.blockNotEligible") : "Not eligible");
}
