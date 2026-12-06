export const SKILL_SCOPES = ["global", "workspace"] as const;
export type SkillScope = (typeof SKILL_SCOPES)[number];

export const SKILL_LIMITS = {
  nameChars: 64,
  // The restricted frontmatter grammar caps every scalar at 512 characters.
  descriptionChars: 512,
  titleChars: 200,
  versionChars: 32,
  bodyBytes: 56 * 1024,
  documentBytes: 64 * 1024,
  resourceBytes: 64 * 1024,
  resourcePathBytes: 240,
  resources: 64,
  aggregateResourceBytes: 1024 * 1024,
  sequenceItems: 32,
  importBytes: 2 * 1024 * 1024,
} as const;

export interface SkillResourceInput {
  path: string;
  content: string;
  media_type?: string;
}

export interface SkillBundle {
  name: string;
  description: string;
  version?: string;
  title?: string;
  tags: string[];
  references: string[];
  body: string;
  resources: SkillResourceInput[];
}

export interface SkillWriteRequest extends SkillBundle {
  scope: SkillScope;
  overwrite: boolean;
}

export interface SkillSummary {
  skill_ref: string;
  name: string;
  description: string;
  version: string;
  title: string;
  trust: string;
  source_path: string;
  content_hash: string;
  tags: string[];
  references: string[];
  eligible: boolean;
  ineligibility_codes: string[];
}

export interface SkillResourceMetadata {
  path: string;
  byte_length: number;
  content_hash: string;
  media_type?: string;
}

export interface SkillView {
  skill_ref: string;
  summary?: SkillSummary;
  resources: SkillResourceMetadata[];
  enabled: boolean;
  blocked_reason?: string;
  error?: string;
}

export interface SkillListResponse {
  workspace_id: string;
  skills: SkillView[];
}

export interface SkillResourceContent extends SkillResourceInput {
  content_hash: string;
}

export interface SkillDetail {
  skill: SkillView;
  body: string;
  resources: SkillResourceContent[];
}

export interface SkillDraftView extends SkillBundle {
  id: string;
  workspace_id: string;
  session_id: string;
  status: "draft" | "saved";
  created_at: string;
  updated_at: string;
}

export interface SkillDraftListResponse {
  drafts: SkillDraftView[];
}

export interface SkillDraftSaveRequest {
  scope: SkillScope;
  enable: boolean;
  overwrite: boolean;
}

export interface SkillDraftSaveResponse {
  draft: SkillDraftView;
  skill: SkillDetail;
}

export interface SkillSnapshotSummary {
  run_id: string;
  session_id: string;
  skill_ref: string;
  name: string;
  version: string;
  content_hash: string;
  source_label: string;
  binding_reason: string;
  attached_at: string;
  loaded_at?: string;
  load_count: number;
  body_bytes: number;
  resource_count: number;
}

export interface SkillSnapshotListResponse {
  session_id: string;
  snapshots: SkillSnapshotSummary[];
  total: number;
  truncated: boolean;
}

export interface SkillRunSnapshot {
  run_id: string;
  session_id: string;
  skill_ref: string;
  name: string;
  version: string;
  content_hash: string;
  source_label: string;
  binding_reason: string;
  body: string;
  resources_json: string;
  attached_at: string;
  loaded_at?: string;
  load_count: number;
}

export interface FrozenSkillResource {
  path: string;
  content: string;
  content_hash: string;
  media_type?: string;
}

export interface SkillRequestOptions {
  signal?: AbortSignal;
}

/** Structural subset supplied by createWorkbenchApiClient. */
export interface SkillsWorkbenchClient {
  listSkills(
    workspaceId: string,
    options?: SkillRequestOptions,
  ): Promise<SkillListResponse>;
  getSkill(
    workspaceId: string,
    scope: SkillScope,
    name: string,
    options?: SkillRequestOptions,
  ): Promise<SkillDetail>;
  createSkill(
    workspaceId: string,
    request: SkillWriteRequest,
    options?: SkillRequestOptions,
  ): Promise<SkillDetail>;
  importSkill(
    workspaceId: string,
    request: SkillWriteRequest,
    options?: SkillRequestOptions,
  ): Promise<SkillDetail>;
  updateSkill(
    workspaceId: string,
    scope: SkillScope,
    name: string,
    request: SkillWriteRequest,
    options?: SkillRequestOptions,
  ): Promise<SkillDetail>;
  setSkillEnabled(
    workspaceId: string,
    scope: SkillScope,
    name: string,
    request: { enabled: boolean },
    options?: SkillRequestOptions,
  ): Promise<SkillView>;
  listSkillDrafts(
    sessionId: string,
    options?: SkillRequestOptions,
  ): Promise<SkillDraftListResponse>;
  createSkillDraft(
    sessionId: string,
    request: SkillBundle,
    options?: SkillRequestOptions,
  ): Promise<SkillDraftView>;
  updateSkillDraft(
    draftId: string,
    request: SkillBundle,
    options?: SkillRequestOptions,
  ): Promise<SkillDraftView>;
  saveSkillDraft(
    draftId: string,
    request: SkillDraftSaveRequest,
    options?: SkillRequestOptions,
  ): Promise<SkillDraftSaveResponse>;
  listSkillSnapshots(
    sessionId: string,
    query?: { runId?: string },
    options?: SkillRequestOptions,
  ): Promise<SkillSnapshotListResponse>;
  getSkillSnapshot(
    sessionId: string,
    skillRef: string,
    query?: { runId?: string },
    options?: SkillRequestOptions,
  ): Promise<SkillRunSnapshot>;
}

export interface SkillEditorDraft {
  name: string;
  description: string;
  title: string;
  version: string;
  tagsText: string;
  referencesText: string;
  body: string;
  resources: SkillResourceInput[];
}

export interface SkillResourceTemplate {
  id: string;
  label: string;
  path: string;
  mediaType: string;
  content: string;
}

export const SKILL_RESOURCE_TEMPLATES: readonly SkillResourceTemplate[] = [
  {
    id: "markdown",
    label: "Markdown reference",
    path: "references/reference.md",
    mediaType: "text/markdown",
    content: "# Reference\n\nAdd the durable reference text here.\n",
  },
  {
    id: "checklist",
    label: "Review checklist",
    path: "references/checklist.md",
    mediaType: "text/markdown",
    content: "# Checklist\n\n- [ ] Define the expected result\n- [ ] Inspect evidence\n- [ ] Record verification\n",
  },
  {
    id: "json",
    label: "JSON data",
    path: "references/data.json",
    mediaType: "application/json",
    content: "{\n  \"items\": []\n}\n",
  },
  {
    id: "text",
    label: "Plain text",
    path: "references/notes.txt",
    mediaType: "text/plain",
    content: "",
  },
] as const;

export function createEmptySkillDraft(): SkillEditorDraft {
  return {
    name: "",
    description: "",
    title: "",
    version: "",
    tagsText: "",
    referencesText: "",
    body: "",
    resources: [],
  };
}

export function skillDraftFromBundle(bundle: SkillBundle): SkillEditorDraft {
  return {
    name: bundle.name,
    description: bundle.description,
    title: bundle.title ?? "",
    version: bundle.version ?? "",
    tagsText: bundle.tags.join(", "),
    referencesText: bundle.references.join("\n"),
    body: bundle.body,
    resources: bundle.resources.map((resource) => ({ ...resource })),
  };
}

export function skillDraftFromDetail(detail: SkillDetail): SkillEditorDraft {
  const summary = detail.skill.summary;
  return skillDraftFromBundle({
    name: summary?.name ?? parseSkillRef(detail.skill.skill_ref).name,
    description: summary?.description ?? "",
    title: summary?.title,
    version: summary?.version,
    tags: summary?.tags ?? [],
    references: summary?.references ?? [],
    body: detail.body,
    resources: detail.resources.map(({ path, content, media_type }) => ({
      path,
      content,
      media_type,
    })),
  });
}

export function skillDraftFromDraft(draft: SkillDraftView): SkillEditorDraft {
  return skillDraftFromBundle({
    name: draft.name,
    description: draft.description,
    title: draft.title,
    version: draft.version,
    tags: draft.tags,
    references: draft.references,
    body: draft.body,
    resources: draft.resources,
  });
}

export function parseSkillRef(reference: string): {
  scope: SkillScope;
  name: string;
} {
  const separator = reference.indexOf(":");
  const scope = reference.slice(0, separator);
  const name = reference.slice(separator + 1);
  if (
    separator <= 0 ||
    !SKILL_SCOPES.includes(scope as SkillScope) ||
    !name ||
    name.includes(":")
  ) {
    throw new Error("The API returned an invalid Skill reference.");
  }
  return { scope: scope as SkillScope, name };
}

function utf8Length(value: string): number {
  return new TextEncoder().encode(value).byteLength;
}

function assertUtf8Bytes(value: string, maximum: number, label: string): void {
  if (utf8Length(value) > maximum) {
    throw new Error(`${label} exceeds the ${maximum.toLocaleString("en-US")}-byte UTF-8 limit.`);
  }
}

function requiredString(
  value: unknown,
  field: string,
  options?: { allowEmpty?: boolean },
): string {
  if (typeof value !== "string" || (!options?.allowEmpty && !value.trim())) {
    throw new Error(`${field} must be a ${options?.allowEmpty ? "string" : "non-empty string"}.`);
  }
  return value;
}

function optionalString(value: unknown, field: string): string | undefined {
  if (value === undefined || value === null) {
    return undefined;
  }
  return requiredString(value, field, { allowEmpty: true });
}

function stringArray(value: unknown, field: string): string[] {
  if (!Array.isArray(value)) {
    throw new Error(`${field} must be an array of strings.`);
  }
  return value.map((item, index) =>
    requiredString(item, `${field}[${index}]`),
  );
}

function assertKnownKeys(
  value: Record<string, unknown>,
  allowed: readonly string[],
  label: string,
): void {
  const unknown = Object.keys(value).filter((key) => !allowed.includes(key));
  if (unknown.length > 0) {
    throw new Error(`${label} contains unsupported field(s): ${unknown.join(", ")}.`);
  }
}

export const SKILL_BUNDLE_FORMAT = "rove-skill-bundle-v1" as const;

const BUNDLE_KEYS = [
  "name",
  "description",
  "version",
  "title",
  "tags",
  "references",
  "body",
  "resources",
] as const;

// JSON bundles may declare their envelope version. It is validated and consumed
// here rather than forwarded to ProductSkillBundle, whose schema rejects it.
const JSON_BUNDLE_KEYS = [...BUNDLE_KEYS, "format"] as const;

export function parseSkillBundle(text: string): SkillBundle {
  assertUtf8Bytes(text, SKILL_LIMITS.importBytes, "Import text");
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    throw new Error("The .rove-skill.json bundle is not valid JSON.");
  }
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error("A .rove-skill.json bundle must be a JSON object.");
  }
  const record = value as Record<string, unknown>;
  assertKnownKeys(record, JSON_BUNDLE_KEYS, "Skill bundle");
  if (record.format !== undefined && record.format !== SKILL_BUNDLE_FORMAT) {
    throw new Error(`Skill bundle format must be ${SKILL_BUNDLE_FORMAT}.`);
  }
  const resourcesValue = record.resources ?? [];
  if (!Array.isArray(resourcesValue)) {
    throw new Error("resources must be an array.");
  }
  const resources = resourcesValue.map((item, index): SkillResourceInput => {
    if (typeof item !== "object" || item === null || Array.isArray(item)) {
      throw new Error(`resources[${index}] must be an object.`);
    }
    const resource = item as Record<string, unknown>;
    assertKnownKeys(resource, ["path", "content", "media_type"], `resources[${index}]`);
    const mediaType = optionalString(resource.media_type, `resources[${index}].media_type`);
    return {
      path: requiredString(resource.path, `resources[${index}].path`),
      content: requiredString(resource.content, `resources[${index}].content`, {
        allowEmpty: true,
      }),
      ...(mediaType !== undefined ? { media_type: mediaType } : {}),
    };
  });
  const version = optionalString(record.version, "version");
  const title = optionalString(record.title, "title");
  return {
    name: requiredString(record.name, "name"),
    description: requiredString(record.description, "description"),
    ...(version !== undefined ? { version } : {}),
    ...(title !== undefined ? { title } : {}),
    tags: record.tags === undefined ? [] : stringArray(record.tags, "tags"),
    references:
      record.references === undefined ? [] : stringArray(record.references, "references"),
    body: requiredString(record.body, "body"),
    resources,
  };
}

function unquoteFrontmatter(value: string): string {
  const trimmed = value.trim();
  const unquoted =
    (trimmed.startsWith('"') && trimmed.endsWith('"')) ||
    (trimmed.startsWith("'") && trimmed.endsWith("'"))
      ? trimmed.slice(1, -1)
      : trimmed;
  return Array.from(unquoted)
    .filter((character) => {
      const code = character.charCodeAt(0);
      return code > 31 || character === "\t";
    })
    .join("")
    .trim();
}

/** Parse the deliberately restricted, standard SKILL.md frontmatter grammar. */
export function parseSkillMarkdown(text: string): SkillBundle {
  assertUtf8Bytes(text, SKILL_LIMITS.documentBytes, "SKILL.md");
  const normalized = text.replace(/^﻿/u, "").replace(/\r\n?/gu, "\n");
  if (!normalized.startsWith("---\n")) {
    throw new Error("SKILL.md must start with a --- frontmatter fence.");
  }
  const afterOpening = normalized.slice(4);
  const lines = afterOpening.split("\n");
  const closingIndex = lines.indexOf("---");
  if (closingIndex < 0) {
    throw new Error("SKILL.md frontmatter is missing its closing --- fence.");
  }
  const frontmatterLines = lines.slice(0, closingIndex);
  assertUtf8Bytes(frontmatterLines.join("\n"), 8 * 1024, "SKILL.md frontmatter");
  const scalars = new Map<string, string>();
  const sequences = new Map<string, string[]>();
  const allowed = new Set<string>(BUNDLE_KEYS.filter((key) => key !== "body" && key !== "resources"));

  frontmatterLines.forEach((line, index) => {
    const lineNumber = index + 2;
    if (!line.trim() || line.trimStart().startsWith("#")) {
      return;
    }
    if (/^[\s-]/u.test(line)) {
      throw new Error(`SKILL.md line ${lineNumber}: nested or indented metadata is not supported.`);
    }
    const separator = line.indexOf(":");
    if (separator < 0) {
      throw new Error(`SKILL.md line ${lineNumber}: expected key: value.`);
    }
    const key = line.slice(0, separator).trim();
    const value = line.slice(separator + 1).trim();
    if (!/^[a-z0-9_]+$/u.test(key) || !allowed.has(key)) {
      throw new Error(`SKILL.md line ${lineNumber}: unsupported metadata key ${key || "(empty)"}.`);
    }
    if (scalars.has(key) || sequences.has(key)) {
      throw new Error(`SKILL.md line ${lineNumber}: duplicate metadata key ${key}.`);
    }
    if (/^(?:&|\*|!|\{|\||>)/u.test(value)) {
      throw new Error(`SKILL.md line ${lineNumber}: unsupported YAML feature.`);
    }
    if (key === "tags" || key === "references") {
      if (!value.startsWith("[") || !value.endsWith("]")) {
        throw new Error(`${key} must use the [one, two] sequence form.`);
      }
      const inner = value.slice(1, -1).trim();
      const items = inner ? inner.split(",").map(unquoteFrontmatter) : [];
      if (items.length > SKILL_LIMITS.sequenceItems || items.some((item) => !item)) {
        throw new Error(`${key} contains an empty item or too many items.`);
      }
      sequences.set(key, items);
      return;
    }
    const scalar = unquoteFrontmatter(value);
    if (Array.from(scalar).length > 512) {
      throw new Error(`${key} exceeds the restricted frontmatter scalar limit.`);
    }
    scalars.set(key, scalar);
  });

  const name = scalars.get("name") ?? "";
  const description = scalars.get("description") ?? "";
  const body = lines.slice(closingIndex + 1).join("\n").replace(/^\n+/u, "").trim();
  const bundle: SkillBundle = {
    name,
    description,
    title: scalars.get("title"),
    version: scalars.get("version"),
    tags: sequences.get("tags") ?? [],
    references: sequences.get("references") ?? [],
    body,
    resources: [],
  };
  validateSkillBundle(bundle);
  return bundle;
}

export function parseSkillSource(text: string): SkillBundle {
  const withoutBom = text.replace(/^﻿/u, "");
  return withoutBom.trimStart().startsWith("{")
    ? parseSkillBundle(withoutBom)
    : parseSkillMarkdown(withoutBom);
}

export function validateResourcePath(path: string): string | null {
  if (!path || utf8Length(path) > SKILL_LIMITS.resourcePathBytes) {
    return "Resource paths must contain 1–240 UTF-8 bytes.";
  }
  if (
    path.startsWith("/") ||
    path.startsWith("\\") ||
    path.includes(":") ||
    path.includes("\\") ||
    Array.from(path).some((character) => {
      const code = character.charCodeAt(0);
      return code < 32 || code === 127;
    }) ||
    path.split("/").some((part) => !part || part === "." || part === "..")
  ) {
    return "Use a relative logical path with printable characters and portable / separators; '..', drive names, and URIs are not allowed.";
  }
  return null;
}

function validateSequence(items: string[], label: string, maxItemChars: number): void {
  if (items.length > SKILL_LIMITS.sequenceItems) {
    throw new Error(`${label} supports at most ${SKILL_LIMITS.sequenceItems} items.`);
  }
  if (new Set(items).size !== items.length) {
    throw new Error(`${label} cannot contain duplicate items.`);
  }
  for (const item of items) {
    if (!item || Array.from(item).length > maxItemChars) {
      throw new Error(`${label} items must contain 1–${maxItemChars} characters.`);
    }
    if (Array.from(item).some((character) => {
      const code = character.charCodeAt(0);
      return code < 32 || code === 127;
    })) {
      throw new Error(`${label} items cannot contain control characters.`);
    }
  }
}

export function validateSkillBundle(bundle: SkillBundle): void {
  const name = bundle.name.trim();
  if (
    !name ||
    Array.from(name).length > SKILL_LIMITS.nameChars ||
    !/^[a-z0-9]+(?:-[a-z0-9]+)*$/u.test(name)
  ) {
    throw new Error("Name must be 1–64 lowercase ASCII letters, digits, or single hyphen-separated tokens.");
  }
  const description = bundle.description.trim();
  if (!description || Array.from(description).length > SKILL_LIMITS.descriptionChars) {
    throw new Error(`Description must contain 1–${SKILL_LIMITS.descriptionChars} characters.`);
  }
  if (Array.from(description).some((character) => {
    const code = character.charCodeAt(0);
    return code < 32 || code === 127;
  })) {
    throw new Error("Description cannot contain control characters or newlines.");
  }
  if (bundle.title && Array.from(bundle.title).length > SKILL_LIMITS.titleChars) {
    throw new Error(`Title cannot exceed ${SKILL_LIMITS.titleChars} characters.`);
  }
  if (bundle.version && Array.from(bundle.version).length > SKILL_LIMITS.versionChars) {
    throw new Error(`Version cannot exceed ${SKILL_LIMITS.versionChars} characters.`);
  }
  for (const [label, value] of [["Title", bundle.title], ["Version", bundle.version]] as const) {
    if (value && Array.from(value).some((character) => {
      const code = character.charCodeAt(0);
      return code < 32 || code === 127;
    })) {
      throw new Error(`${label} cannot contain control characters or newlines.`);
    }
  }
  if (!bundle.body.trim()) {
    throw new Error("SKILL.md body cannot be empty.");
  }
  assertUtf8Bytes(bundle.body.trim(), SKILL_LIMITS.bodyBytes, "SKILL.md body");
  validateSequence(bundle.tags, "Tags", SKILL_LIMITS.nameChars);
  validateSequence(bundle.references, "References", 500);
  for (const reference of bundle.references) {
    const problem = validateResourcePath(reference);
    if (problem) {
      throw new Error(`Reference ${reference}: ${problem}`);
    }
  }
  if (bundle.resources.length > SKILL_LIMITS.resources) {
    throw new Error(`A Skill supports at most ${SKILL_LIMITS.resources} resources.`);
  }
  const paths = new Set<string>();
  let aggregateBytes = 0;
  for (const resource of bundle.resources) {
    const problem = validateResourcePath(resource.path);
    if (problem) {
      throw new Error(problem);
    }
    if (resource.path === "SKILL.md") {
      throw new Error("SKILL.md is edited in the body field, not as a resource.");
    }
    if (paths.has(resource.path)) {
      throw new Error(`Resource path ${resource.path} is duplicated.`);
    }
    paths.add(resource.path);
    assertUtf8Bytes(resource.content, SKILL_LIMITS.resourceBytes, `Resource ${resource.path}`);
    aggregateBytes += utf8Length(resource.content);
    if (aggregateBytes > SKILL_LIMITS.aggregateResourceBytes) {
      throw new Error("Resources exceed the 1 MiB aggregate UTF-8 limit.");
    }
    if (
      resource.media_type &&
      (resource.media_type.length > 255 || /[\u0000-\u001F\u007F]/u.test(resource.media_type))
    ) {
      throw new Error(`Resource ${resource.path} has an invalid media type.`);
    }
  }
}

export function skillBundleFromDraft(draft: SkillEditorDraft): SkillBundle {
  const tags = draft.tagsText
    .split(/[,\n]/u)
    .map((tag) => tag.trim())
    .filter(Boolean);
  const references = draft.referencesText
    .split("\n")
    .map((reference) => reference.trim())
    .filter(Boolean);
  const bundle: SkillBundle = {
    name: draft.name.trim(),
    description: draft.description.trim(),
    title: draft.title.trim() || undefined,
    version: draft.version.trim() || undefined,
    tags,
    references,
    body: draft.body.trim(),
    resources: draft.resources.map((resource) => ({
      path: resource.path.trim(),
      content: resource.content,
      media_type: resource.media_type?.trim() || undefined,
    })),
  };
  validateSkillBundle(bundle);
  return bundle;
}

export function parseSnapshotResources(resourcesJson: string): FrozenSkillResource[] {
  assertUtf8Bytes(resourcesJson, 2 * 1024 * 1024, "Snapshot resources");
  let value: unknown;
  try {
    value = JSON.parse(resourcesJson);
  } catch {
    throw new Error("The frozen snapshot contains invalid resource JSON.");
  }
  if (!Array.isArray(value)) {
    throw new Error("The frozen snapshot resources must be an array.");
  }
  return value.map((item, index) => {
    if (typeof item !== "object" || item === null || Array.isArray(item)) {
      throw new Error(`Frozen resource ${index} is invalid.`);
    }
    const resource = item as Record<string, unknown>;
    return {
      path: requiredString(resource.path, `resources[${index}].path`),
      content: requiredString(resource.content, `resources[${index}].content`, {
        allowEmpty: true,
      }),
      content_hash: requiredString(resource.content_hash, `resources[${index}].content_hash`),
      media_type: optionalString(resource.media_type, `resources[${index}].media_type`),
    };
  });
}

export type SkillsTranslator = (
  path: string,
  params?: Record<string, string | number>,
) => string;

export function describeSkillBlockers(skill: SkillView, t?: SkillsTranslator): string[] {
  const reasons: string[] = [];
  if (skill.blocked_reason) {
    if (skill.blocked_reason.startsWith("project_trust_required")) {
      reasons.push(
        t
          ? t("skills.settings.blockerTrustRequired", { reason: skill.blocked_reason })
          : `Project Trust required: ${skill.blocked_reason}. This workspace Skill is ineligible and cannot be attached until trust is granted for its current content.`,
      );
    } else if (skill.blocked_reason.startsWith("project_trust_unavailable")) {
      reasons.push(
        t
          ? t("skills.settings.blockerTrustUnavailable", { reason: skill.blocked_reason })
          : `Project Trust unavailable: ${skill.blocked_reason}. This workspace Skill is ineligible and cannot be attached.`,
      );
    } else {
      reasons.push(
        t
          ? t("skills.settings.blockerGeneric", { reason: skill.blocked_reason })
          : `Blocked: ${skill.blocked_reason}. It cannot be attached while this blocker remains.`,
      );
    }
  }
  const disabled = skill.summary?.ineligibility_codes.includes("disabled") ?? !skill.enabled;
  if (disabled) {
    reasons.push(
      t
        ? t("skills.settings.blockerDisabled")
        : "Disabled: durable enablement is off, so the Skill cannot be attached.",
    );
  }
  const otherCodes = (skill.summary?.ineligibility_codes ?? []).filter(
    (code) =>
      code !== "disabled" &&
      code !== "project_trust_required" &&
      code !== "project_trust_unavailable",
  );
  if (otherCodes.length > 0) {
    reasons.push(
      t
        ? t("skills.settings.blockerIneligible", { codes: otherCodes.join(", ") })
        : `Ineligible: ${otherCodes.join(", ")}.`,
    );
  }
  if (skill.error) {
    reasons.push(skill.error);
  }
  return reasons;
}

export function skillAvailabilityLabel(skill: SkillView, t?: SkillsTranslator): string {
  if (!skill.enabled) {
    return t ? t("skills.settings.availabilityDisabled") : "Disabled";
  }
  if (skill.blocked_reason) {
    return t ? t("skills.settings.availabilityBlocked") : "Enabled · blocked";
  }
  if (skill.summary && !skill.summary.eligible) {
    return t ? t("skills.settings.availabilityIneligible") : "Enabled · ineligible";
  }
  return t ? t("skills.settings.availabilityEligible") : "Enabled · eligible for attachment";
}
