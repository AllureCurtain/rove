"use client";

import {
  CheckIcon,
  Cross2Icon,
  Pencil1Icon,
  PlusIcon,
  ReloadIcon,
} from "@radix-ui/react-icons";
import {
  useEffect,
  useId,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
} from "react";

import {
  collaborationErrorMessage,
  createAgentRole,
  isRevisionConflict,
  listAgentRoles,
  updateAgentRole,
  type AgentRole,
  type AgentRoleInput,
} from "../product/collaboration-client";
import {
  CAPABILITY_DESCRIPTIONS,
  CAPABILITY_LABELS,
  ROLE_CAPABILITIES,
  roleSkillRefs,
} from "./model";
import { SkillAttachmentControl } from "../chat/SkillAttachmentControl";
import { RoleModelFields } from "./RoleModelFields";

interface RoleFormState {
  id: string | null;
  name: string;
  description: string;
  instructions: string;
  profileId: string;
  model: string;
  capabilities: string[];
  skillRefs: string[];
  maxSteps: string;
  expectedRevision: number | null;
}

function emptyRoleForm(): RoleFormState {
  return {
    id: null,
    name: "",
    description: "",
    instructions: "",
    profileId: "",
    model: "",
    capabilities: ["files.read"],
    skillRefs: [],
    maxSteps: "32",
    expectedRevision: null,
  };
}

function roleForm(role: AgentRole): RoleFormState {
  return {
    id: role.id,
    name: role.name,
    description: role.description,
    instructions: role.instructions,
    profileId: role.profile_id ?? "",
    model: role.model ?? "",
    capabilities: [...role.capabilities],
    skillRefs: roleSkillRefs(role),
    maxSteps: String(role.max_steps),
    expectedRevision: role.revision,
  };
}

function validateRoleForm(form: RoleFormState): string | null {
  if (!form.name.trim()) return "请填写角色名称。";
  if (form.name.trim().length > 80) return "角色名称不能超过 80 个字符。";
  if (form.description.length > 2_000) return "职责说明不能超过 2000 个字符。";
  if (form.instructions.length > 32_000) return "角色指令不能超过 32000 个字符。";
  const steps = Number(form.maxSteps);
  if (!Number.isInteger(steps) || steps < 1 || steps > 256) {
    return "max_steps 必须是 1 到 256 之间的整数。";
  }
  if (form.skillRefs.length > 0 && !form.capabilities.includes("skills")) {
    return "绑定 Skill 时必须明确勾选 skills 能力；不会自动授予 shell 或文件权限。";
  }
  return null;
}

export function AgentRolesDialog({
  workspaceId,
  onClose,
}: {
  /** Workspace whose trust/enablement metadata scopes the real Skill catalog. */
  workspaceId: string | null;
  onClose: () => void;
}) {
  const titleId = useId();
  const dialogRef = useRef<HTMLDivElement>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const [roles, setRoles] = useState<AgentRole[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [form, setForm] = useState<RoleFormState | null>(null);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [conflict, setConflict] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [reloadingConflict, setReloadingConflict] = useState(false);

  async function loadRoles() {
    setLoading(true);
    setLoadError(null);
    try {
      const response = await listAgentRoles();
      setRoles(response.roles);
      return response.roles;
    } catch (error) {
      setLoadError(collaborationErrorMessage(error));
      return null;
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    previousFocusRef.current =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    void loadRoles();
    closeRef.current?.focus();
    return () => previousFocusRef.current?.focus();
  }, []);

  function startCreate() {
    setForm(emptyRoleForm());
    setFormError(null);
    setConflict(false);
    setNotice(null);
  }

  function startEdit(role: AgentRole) {
    setForm(roleForm(role));
    setFormError(null);
    setConflict(false);
    setNotice(null);
  }

  function updateForm(patch: Partial<RoleFormState>) {
    setForm((current) => (current ? { ...current, ...patch } : current));
    setFormError(null);
    if (!conflict) setNotice(null);
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!form || saving) return;
    const validationError = validateRoleForm(form);
    if (validationError) {
      setFormError(validationError);
      return;
    }
    const input: AgentRoleInput = {
      name: form.name.trim(),
      description: form.description.trim(),
      instructions: form.instructions.trim(),
      profile_id: form.profileId.trim() || null,
      model: form.model.trim() || null,
      capabilities: [...form.capabilities].sort(),
      skill_refs: [...new Set(form.skillRefs)].sort(),
      max_steps: Number(form.maxSteps),
      ...(form.id && form.expectedRevision !== null
        ? { expected_revision: form.expectedRevision }
        : {}),
    };
    setSaving(true);
    setFormError(null);
    setConflict(false);
    setNotice("正在保存角色…");
    try {
      const saved = form.id
        ? await updateAgentRole(form.id, input)
        : await createAgentRole(input);
      setRoles((current) => {
        const index = current.findIndex((role) => role.id === saved.id);
        if (index < 0) return [...current, saved];
        const next = [...current];
        next[index] = saved;
        return next;
      });
      setForm(roleForm(saved));
      setNotice(
        form.id
          ? `已保存为 revision ${saved.revision}；新任务将使用此版本，旧任务保留原快照。`
          : `已创建 ${saved.name}（revision ${saved.revision}）。`,
      );
    } catch (error) {
      if (isRevisionConflict(error)) {
        setConflict(true);
        setFormError(
          `保存冲突：该角色已更新，当前表单基于 revision ${form.expectedRevision ?? "?"}。请载入最新版本后重新合并修改。`,
        );
      } else {
        setFormError(collaborationErrorMessage(error));
      }
      setNotice(null);
    } finally {
      setSaving(false);
    }
  }

  async function reloadAfterConflict() {
    if (!form?.id) return;
    setReloadingConflict(true);
    const latest = await loadRoles();
    const current = latest?.find((role) => role.id === form.id);
    if (current) {
      setForm(roleForm(current));
      setConflict(false);
      setFormError(null);
      setNotice(`已载入 revision ${current.revision}，请重新应用修改后保存。`);
    } else if (latest) {
      setForm(null);
      setConflict(false);
      setFormError("该角色已不存在于最新列表中。");
    }
    setReloadingConflict(false);
  }

  function onDialogKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
      return;
    }
    if (event.key !== "Tab") return;
    const focusable = Array.from(
      event.currentTarget.querySelectorAll<HTMLElement>(
        'button:not([disabled]), input:not([disabled]), textarea:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])',
      ),
    ).filter((element) => element.getClientRects().length > 0);
    const first = focusable[0];
    const last = focusable.at(-1);
    if (!first || !last) return;
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  }

  const prefix = useId();
  const nameId = `${prefix}-name`;
  const descriptionId = `${prefix}-description`;
  const instructionsId = `${prefix}-instructions`;
  const stepsId = `${prefix}-steps`;

  return (
    <div className="collaboration-dialog-backdrop" role="presentation">
      <div
        ref={dialogRef}
        className="collaboration-role-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        onKeyDown={onDialogKeyDown}
      >
        <header className="collaboration-dialog__header">
          <div>
            <h2 id={titleId}>Agent 角色</h2>
            <p>角色快照会随子任务保存；更新角色不会改写旧任务。</p>
          </div>
          <button
            ref={closeRef}
            type="button"
            className="ghost icon-button"
            onClick={onClose}
            aria-label="关闭 Agent 角色管理"
            title="关闭"
          >
            <Cross2Icon />
          </button>
        </header>

        <div className="collaboration-role-layout">
          <section
            className="collaboration-role-list"
            aria-label="角色列表"
            aria-busy={loading}
          >
            <button
              type="button"
              className="secondary collaboration-role-new"
              onClick={startCreate}
            >
              <PlusIcon aria-hidden="true" />
              新建角色
            </button>
            {loading ? (
              <p className="collaboration-muted" role="status">
                正在加载角色…
              </p>
            ) : null}
            {loadError ? (
              <div className="collaboration-inline-error" role="alert">
                <p>{loadError}</p>
                <button
                  type="button"
                  className="secondary"
                  onClick={() => void loadRoles()}
                  disabled={loading}
                >
                  <ReloadIcon aria-hidden="true" />
                  重试
                </button>
              </div>
            ) : null}
            {!loading && !loadError && roles.length === 0 ? (
              <div className="collaboration-empty">
                <strong>还没有自定义角色</strong>
                <p>新建角色后，主 Agent 才能把独立子任务分派给它。</p>
              </div>
            ) : null}
            <ul>
              {roles.map((role) => (
                <li key={role.id}>
                  <button
                    type="button"
                    className="collaboration-role-row"
                    data-active={form?.id === role.id ? "true" : undefined}
                    onClick={() => startEdit(role)}
                    aria-pressed={form?.id === role.id}
                  >
                    <span className="collaboration-role-row__name">
                      {role.name}
                      <small>v{role.revision}</small>
                    </span>
                    <span className="collaboration-role-row__description">
                      {role.description || "未填写职责说明"}
                    </span>
                    <span className="collaboration-role-row__meta">
                      {role.model || role.profile_id || "默认模型"}
                      <Pencil1Icon aria-hidden="true" />
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          </section>

          <section className="collaboration-role-editor" aria-label="角色编辑">
            {!form ? (
              <div className="collaboration-empty collaboration-empty--center">
                <strong>选择一个角色，或新建角色</strong>
                <p>名称、职责、指令、能力和步数上限都会进入任务快照。</p>
              </div>
            ) : (
              <form onSubmit={(event) => void save(event)}>
                <div className="collaboration-fields">
                  <div className="collaboration-field">
                    <label htmlFor={nameId}>名称</label>
                    <input
                      id={nameId}
                      value={form.name}
                      onChange={(event) => updateForm({ name: event.target.value })}
                      maxLength={80}
                      required
                      autoFocus={!form.id}
                      disabled={saving}
                    />
                  </div>
                  <div className="collaboration-field">
                    <label htmlFor={descriptionId}>职责说明</label>
                    <textarea
                      id={descriptionId}
                      value={form.description}
                      onChange={(event) =>
                        updateForm({ description: event.target.value })
                      }
                      maxLength={2_000}
                      rows={3}
                      disabled={saving}
                    />
                    <small>显示在角色列表和任务分派中，建议说明适用边界。</small>
                  </div>
                  <div className="collaboration-field">
                    <label htmlFor={instructionsId}>角色指令</label>
                    <textarea
                      id={instructionsId}
                      value={form.instructions}
                      onChange={(event) =>
                        updateForm({ instructions: event.target.value })
                      }
                      maxLength={32_000}
                      rows={7}
                      disabled={saving}
                    />
                  </div>
                  <RoleModelFields
                    key={form.id ?? "new-role"}
                    profileId={form.profileId}
                    model={form.model}
                    disabled={saving}
                    onProfileChange={(profileId) => updateForm({ profileId })}
                    onModelChange={(model) => updateForm({ model })}
                  />
                  <section className="collaboration-field" aria-label="角色 Skill 绑定">
                    {workspaceId ? (
                      <SkillAttachmentControl
                        workspaceId={workspaceId}
                        skillRefs={form.skillRefs}
                        onSkillRefsChange={(skillRefs) => updateForm({ skillRefs })}
                        disabled={saving}
                        label="绑定 Skills"
                      />
                    ) : (
                      <p className="collaboration-inline-note">
                        选择工作区后可读取 Skill 元数据并绑定角色；已有绑定会在选择工作区后显示。
                      </p>
                    )}
                    {form.skillRefs.length > 0 ? (
                      <p className="collaboration-inline-note" role="note">
                        绑定 Skill 需要下方明确的 <code>skills</code> 能力。它只开放 Skill 加载工具，不会自动授予 shell、文件读写或命令执行权限。
                      </p>
                    ) : null}
                  </section>
                  <fieldset className="collaboration-capabilities" disabled={saving}>
                    <legend>能力</legend>
                    <div className="collaboration-capability-grid">
                      {ROLE_CAPABILITIES.map((capability) => {
                        const checkboxId = `${prefix}-${capability}`;
                        const checked = form.capabilities.includes(capability);
                        return (
                          <div
                            key={capability}
                            className="collaboration-checkbox"
                            data-required-for-skills={
                              capability === "skills" && form.skillRefs.length > 0 ? "true" : undefined
                            }
                          >
                            <input
                              id={checkboxId}
                              type="checkbox"
                              checked={checked}
                              onChange={(event) =>
                                updateForm({
                                  capabilities: event.target.checked
                                    ? [...form.capabilities, capability]
                                    : form.capabilities.filter(
                                        (item) => item !== capability,
                                      ),
                                })
                              }
                            />
                            <label htmlFor={checkboxId}>
                              {CAPABILITY_LABELS[capability]}
                              <code>{capability}</code>
                              <small>{CAPABILITY_DESCRIPTIONS[capability]}</small>
                              {capability === "skills" && form.skillRefs.length > 0 ? (
                                <strong>{checked ? "已明确授予 Skill 加载" : "绑定 Skill 所必需，请明确勾选"}</strong>
                              ) : null}
                            </label>
                          </div>
                        );
                      })}
                    </div>
                  </fieldset>
                  <div className="collaboration-field collaboration-field--steps">
                    <label htmlFor={stepsId}>最大执行步数</label>
                    <input
                      id={stepsId}
                      type="number"
                      min={1}
                      max={256}
                      step={1}
                      value={form.maxSteps}
                      onChange={(event) =>
                        updateForm({ maxSteps: event.target.value })
                      }
                      required
                      disabled={saving}
                    />
                  </div>
                </div>

                {formError ? (
                  <div className="collaboration-form-error" role="alert">
                    <p>{formError}</p>
                    {conflict && form.id ? (
                      <button
                        type="button"
                        className="secondary"
                        onClick={() => void reloadAfterConflict()}
                        disabled={reloadingConflict}
                      >
                        <ReloadIcon aria-hidden="true" />
                        {reloadingConflict ? "正在载入…" : "载入最新版本"}
                      </button>
                    ) : null}
                  </div>
                ) : null}
                <p className="collaboration-save-status" role="status" aria-live="polite">
                  {notice ?? ""}
                </p>
                <div className="modal-actions collaboration-form-actions">
                  <button type="button" className="secondary" onClick={onClose}>
                    关闭
                  </button>
                  <button type="submit" disabled={saving || conflict}>
                    {saving ? (
                      <ReloadIcon className="collaboration-spin" aria-hidden="true" />
                    ) : (
                      <CheckIcon aria-hidden="true" />
                    )}
                    {saving ? "保存中…" : form.id ? "保存新版本" : "创建角色"}
                  </button>
                </div>
              </form>
            )}
          </section>
        </div>
      </div>
    </div>
  );
}
