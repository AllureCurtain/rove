/**
 * Parsing and querying for the inspector's standalone tabular-data viewer.
 * This module deliberately has no React or browser dependencies so the input
 * limits and data semantics can be tested without a DOM.
 */

export type TabularDataFormat = "csv" | "tsv" | "json";
export type SortDirection = "asc" | "desc";

export interface TabularLimits {
  /** UTF-16 code units, checked before parsing. */
  maxInputCharacters: number;
  /** Data rows retained for viewing; the header is not counted. */
  maxRows: number;
  maxColumns: number;
  /** Maximum nested object/array depth in a JSON row. */
  maxDepth: number;
}

export const DEFAULT_TABULAR_LIMITS: Readonly<TabularLimits> = Object.freeze({
  maxInputCharacters: 2_000_000,
  maxRows: 10_000,
  maxColumns: 200,
  maxDepth: 12,
});

/** Even trusted callers cannot accidentally turn the input bound off. */
export const HARD_TABULAR_LIMITS: Readonly<TabularLimits> = Object.freeze({
  maxInputCharacters: 10_000_000,
  maxRows: 50_000,
  maxColumns: 500,
  maxDepth: 32,
});

export interface TabularColumn {
  /** Positional identity, stable across filtering and sorting. */
  id: string;
  label: string;
}

export interface TabularRow {
  /** One-based data-row number in the parsed source, excluding a CSV header. */
  sourceRow: number;
  values: string[];
}

export interface TabularData {
  columns: TabularColumn[];
  rows: TabularRow[];
  /** Number of source data rows, including rows beyond the retained limit. */
  sourceRowCount: number;
  truncated: boolean;
}

export interface TabularQuery {
  search?: string;
  /** Column id -> case-insensitive substring that the cell must include. */
  filters?: Readonly<Record<string, string>>;
  sort?: { columnId: string; direction: SortDirection } | null;
}

export type TabularDataErrorCode =
  | "invalid-limit"
  | "input-too-large"
  | "too-many-columns"
  | "invalid-delimited"
  | "invalid-json"
  | "unsupported-json"
  | "nesting-too-deep"
  | "duplicate-field";

export class TabularDataError extends Error {
  readonly code: TabularDataErrorCode;

  constructor(code: TabularDataErrorCode, message: string) {
    super(message);
    this.name = "TabularDataError";
    this.code = code;
  }
}

export const DEFAULT_TABLE_PAGE_SIZE = 50;
export const MAX_TABLE_PAGE_SIZE = 200;

export interface TabularPageWindow {
  /** Zero-based, clamped to the available pages. */
  page: number;
  pageCount: number;
  /** Inclusive row offset. */
  start: number;
  /** Exclusive row offset. */
  end: number;
  pageSize: number;
}

const JSON_WRAPPER_KEYS = ["data", "items", "results", "rows", "records"];
const MAX_WRAPPER_DEPTH = 4;
const MAX_WRAPPER_OBJECTS = 64;

/** Parse CSV, TSV, or a JSON array of objects within explicit resource limits. */
export function parseTabularData(
  input: string,
  format: TabularDataFormat,
  limits: Partial<TabularLimits> = {},
): TabularData {
  const resolved = resolveLimits(limits);
  if (input.length > resolved.maxInputCharacters) {
    throw new TabularDataError(
      "input-too-large",
      `Tabular input is ${input.length.toLocaleString()} characters; the limit is ${resolved.maxInputCharacters.toLocaleString()}.`,
    );
  }

  const source = stripBom(input);
  if (source.trim().length === 0) {
    return emptyData();
  }
  if (format === "json") {
    return parseJsonData(source, resolved);
  }
  return parseDelimitedWithLimits(
    source,
    format === "tsv" ? "\t" : ",",
    resolved,
  );
}

/** Parse delimiter-separated text whose first record contains column labels. */
export function parseDelimited(
  input: string,
  delimiter: "," | "\t",
  limits: Partial<TabularLimits> = {},
): TabularData {
  const resolved = resolveLimits(limits);
  if (input.length > resolved.maxInputCharacters) {
    throw new TabularDataError(
      "input-too-large",
      `Tabular input exceeds the ${resolved.maxInputCharacters.toLocaleString()}-character limit.`,
    );
  }
  const source = stripBom(input);
  return source.trim().length === 0
    ? emptyData()
    : parseDelimitedWithLimits(source, delimiter, resolved);
}

function parseDelimitedWithLimits(
  source: string,
  delimiter: "," | "\t",
  limits: TabularLimits,
): TabularData {
  const labels: string[] = [];
  const usedLabels = new Set<string>();
  const rows: TabularRow[] = [];
  let sawHeader = false;
  let sourceRowCount = 0;

  let record: string[] = [];
  let field = "";
  let inQuotes = false;
  let recordActive = false;

  function pushField() {
    if (record.length >= limits.maxColumns) {
      throw new TabularDataError(
        "too-many-columns",
        `A delimited record exceeds the ${limits.maxColumns.toLocaleString()}-column limit.`,
      );
    }
    record.push(field);
    field = "";
  }

  function consumeRecord() {
    if (!sawHeader) {
      sawHeader = true;
      for (let index = 0; index < record.length; index += 1) {
        const base = record[index].trim() || `Column ${index + 1}`;
        labels.push(uniqueLabel(base, usedLabels));
      }
      return;
    }

    sourceRowCount += 1;
    if (sourceRowCount > limits.maxRows) {
      return;
    }
    while (labels.length < record.length) {
      labels.push(uniqueLabel(`Column ${labels.length + 1}`, usedLabels));
    }
    rows.push({ sourceRow: sourceRowCount, values: record });
  }

  for (let index = 0; index < source.length; index += 1) {
    const char = source[index];
    recordActive = true;

    if (inQuotes) {
      if (char === '"') {
        if (source[index + 1] === '"') {
          field += '"';
          index += 1;
        } else {
          inQuotes = false;
        }
      } else {
        // Delimiters and CR/LF are ordinary content inside a quoted field.
        field += char;
      }
      continue;
    }

    if (char === '"' && field.length === 0) {
      inQuotes = true;
    } else if (char === delimiter) {
      pushField();
    } else if (char === "\r" || char === "\n") {
      if (char === "\r" && source[index + 1] === "\n") {
        index += 1;
      }
      pushField();
      consumeRecord();
      record = [];
      recordActive = false;
    } else {
      field += char;
    }
  }

  if (inQuotes) {
    throw new TabularDataError(
      "invalid-delimited",
      "Delimited input ends inside a quoted field.",
    );
  }
  // A final record terminator must not manufacture an additional empty row.
  if (recordActive || record.length > 0 || field.length > 0) {
    pushField();
    consumeRecord();
  }

  for (const row of rows) {
    while (row.values.length < labels.length) {
      row.values.push("");
    }
  }

  return {
    columns: labels.map((label, index) => ({ id: columnId(index), label })),
    rows,
    sourceRowCount,
    truncated: sourceRowCount > rows.length,
  };
}

function parseJsonData(source: string, limits: TabularLimits): TabularData {
  let value: unknown;
  try {
    value = JSON.parse(source) as unknown;
  } catch (caught) {
    const detail = caught instanceof Error ? ` ${caught.message}` : "";
    throw new TabularDataError("invalid-json", `Invalid JSON.${detail}`);
  }

  const jsonRows = findJsonRows(value);
  const paths: string[] = [];
  const knownPaths = new Set<string>();
  const retained: Array<{ sourceRow: number; values: Map<string, string> }> = [];

  for (let index = 0; index < jsonRows.length; index += 1) {
    const row = jsonRows[index];
    if (!isObjectRecord(row)) {
      throw new TabularDataError(
        "unsupported-json",
        `JSON row ${index + 1} is not an object.`,
      );
    }
    if (index >= limits.maxRows) {
      continue;
    }

    const values = new Map<string, string>();
    for (const [key, nested] of Object.entries(row)) {
      flattenJsonValue(nested, pathSegment(key), 0, values, limits);
    }
    for (const path of values.keys()) {
      if (knownPaths.has(path)) {
        continue;
      }
      if (paths.length >= limits.maxColumns) {
        throw new TabularDataError(
          "too-many-columns",
          `Flattened JSON exceeds the ${limits.maxColumns.toLocaleString()}-column limit.`,
        );
      }
      knownPaths.add(path);
      paths.push(path);
    }
    retained.push({ sourceRow: index + 1, values });
  }

  const usedLabels = new Set<string>();
  return {
    columns: paths.map((path, index) => ({
      id: columnId(index),
      label: uniqueLabel(path || `Column ${index + 1}`, usedLabels),
    })),
    rows: retained.map((row) => ({
      sourceRow: row.sourceRow,
      values: paths.map((path) => row.values.get(path) ?? ""),
    })),
    sourceRowCount: jsonRows.length,
    truncated: jsonRows.length > retained.length,
  };
}

/** Locate common envelopes such as { data: [...] } and { data: { items: [...] } }. */
function findJsonRows(root: unknown): unknown[] {
  if (Array.isArray(root)) {
    return root;
  }
  if (!isObjectRecord(root)) {
    throw unsupportedJsonShape();
  }

  const queue: Array<{ value: Record<string, unknown>; depth: number }> = [
    { value: root, depth: 0 },
  ];
  let visited = 0;

  while (queue.length > 0) {
    const current = queue.shift()!;
    visited += 1;
    if (visited > MAX_WRAPPER_OBJECTS) {
      throw unsupportedJsonShape();
    }

    // Named row containers win over unrelated metadata arrays.
    for (const key of JSON_WRAPPER_KEYS) {
      const candidate = current.value[key];
      if (Array.isArray(candidate)) {
        return candidate;
      }
    }

    const entries = Object.entries(current.value);
    const candidates = entries.filter(([, candidate]) => looksLikeRowArray(candidate));
    if (candidates.length === 1) {
      return candidates[0][1] as unknown[];
    }
    if (candidates.length > 1) {
      throw new TabularDataError(
        "unsupported-json",
        "JSON contains multiple possible row arrays; use one named data, items, results, rows, or records.",
      );
    }

    if (current.depth < MAX_WRAPPER_DEPTH) {
      for (const [, nested] of entries) {
        if (isObjectRecord(nested)) {
          queue.push({ value: nested, depth: current.depth + 1 });
        }
      }
    }
  }

  throw unsupportedJsonShape();
}

function looksLikeRowArray(value: unknown): boolean {
  return Array.isArray(value) && (value.length === 0 || isObjectRecord(value[0]));
}

function unsupportedJsonShape(): TabularDataError {
  return new TabularDataError(
    "unsupported-json",
    "JSON must be an array of objects or an object containing one (for example under data, items, results, rows, or records).",
  );
}

function flattenJsonValue(
  value: unknown,
  path: string,
  depth: number,
  output: Map<string, string>,
  limits: TabularLimits,
): void {
  if (Array.isArray(value) || isObjectRecord(value)) {
    const entries = Object.entries(value);
    if (entries.length === 0) {
      addFlattenedValue(path, Array.isArray(value) ? "[]" : "{}", output, limits);
      return;
    }
    if (depth >= limits.maxDepth) {
      throw new TabularDataError(
        "nesting-too-deep",
        `JSON field "${path}" exceeds the ${limits.maxDepth}-level nesting limit.`,
      );
    }
    for (const [key, nested] of entries) {
      const nextPath = path ? `${path}.${pathSegment(key)}` : pathSegment(key);
      flattenJsonValue(nested, nextPath, depth + 1, output, limits);
    }
    return;
  }

  const text = value === null ? "null" : String(value);
  addFlattenedValue(path, text, output, limits);
}

function addFlattenedValue(
  path: string,
  value: string,
  output: Map<string, string>,
  limits: TabularLimits,
): void {
  if (output.has(path)) {
    throw new TabularDataError(
      "duplicate-field",
      `JSON keys collide at flattened path "${path}".`,
    );
  }
  if (output.size >= limits.maxColumns) {
    throw new TabularDataError(
      "too-many-columns",
      `A flattened JSON row exceeds the ${limits.maxColumns.toLocaleString()}-column limit.`,
    );
  }
  output.set(path, value);
}

/** Apply global search, ANDed per-column includes, then an optional stable sort. */
export function queryTabularData(data: TabularData, query: TabularQuery): TabularRow[] {
  const search = normalizeNeedle(query.search ?? "");
  const filters = data.columns.flatMap((column, index) => {
    const needle = normalizeNeedle(query.filters?.[column.id] ?? "");
    return needle ? [{ index, needle }] : [];
  });

  const filtered = data.rows.filter((row) => {
    if (
      search &&
      !row.values.some((value) => value.toLowerCase().includes(search))
    ) {
      return false;
    }
    return filters.every(({ index, needle }) =>
      (row.values[index] ?? "").toLowerCase().includes(needle),
    );
  });

  const sort = query.sort;
  if (!sort) {
    return filtered;
  }
  const columnIndex = data.columns.findIndex((column) => column.id === sort.columnId);
  if (columnIndex < 0) {
    return filtered;
  }

  return filtered
    .map((row, index) => ({ row, index }))
    .sort((left, right) => {
      const compared = compareTabularValues(
        left.row.values[columnIndex] ?? "",
        right.row.values[columnIndex] ?? "",
        sort.direction,
      );
      // sourceRow is the durable tie-breaker; the index also covers malformed
      // caller-built data that happens to repeat a source row number.
      return compared || left.row.sourceRow - right.row.sourceRow || left.index - right.index;
    })
    .map(({ row }) => row);
}

/**
 * Compare complete numeric strings numerically (including arbitrary-size
 * integers), use natural text ordering otherwise, and keep blanks last.
 * Numeric values sort before non-numeric text in both directions so mixed data
 * still has a transitive comparator.
 */
export function compareTabularValues(
  left: string,
  right: string,
  direction: SortDirection,
): number {
  const leftText = left.trim();
  const rightText = right.trim();
  if (!leftText || !rightText) {
    if (leftText === rightText) return 0;
    return leftText ? -1 : 1;
  }

  const leftNumber = parseNumericValue(leftText);
  const rightNumber = parseNumericValue(rightText);
  const sign = direction === "asc" ? 1 : -1;
  if (leftNumber !== null && rightNumber !== null) {
    if (leftNumber < rightNumber) return -sign;
    if (leftNumber > rightNumber) return sign;
    return 0;
  }
  if (leftNumber !== null || rightNumber !== null) {
    return leftNumber !== null ? -1 : 1;
  }

  const natural = leftText.localeCompare(rightText, undefined, {
    numeric: true,
    sensitivity: "base",
  });
  if (natural !== 0) {
    return natural * sign;
  }
  if (leftText === rightText) return 0;
  return (leftText < rightText ? -1 : 1) * sign;
}

function parseNumericValue(value: string): number | bigint | null {
  if (!/^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i.test(value)) {
    return null;
  }
  if (/^[+-]?\d+$/.test(value)) {
    try {
      return BigInt(value);
    } catch {
      return null;
    }
  }
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : null;
}

export function normalizeTablePageSize(value: number | undefined): number {
  if (value === undefined || !Number.isFinite(value)) {
    return DEFAULT_TABLE_PAGE_SIZE;
  }
  return Math.min(MAX_TABLE_PAGE_SIZE, Math.max(1, Math.floor(value)));
}

/** Compute a bounded page. No more than `pageSize` rows need to be sliced/rendered. */
export function tabularPageWindow(
  rowCount: number,
  requestedPage: number,
  requestedPageSize: number | undefined,
): TabularPageWindow {
  const count = Number.isFinite(rowCount) ? Math.max(0, Math.floor(rowCount)) : 0;
  const pageSize = normalizeTablePageSize(requestedPageSize);
  const pageCount = Math.ceil(count / pageSize);
  const requested = Number.isFinite(requestedPage)
    ? Math.max(0, Math.floor(requestedPage))
    : 0;
  const page = Math.min(requested, Math.max(0, pageCount - 1));
  const start = page * pageSize;
  return {
    page,
    pageCount,
    start,
    end: Math.min(count, start + pageSize),
    pageSize,
  };
}

function resolveLimits(limits: Partial<TabularLimits>): TabularLimits {
  return {
    maxInputCharacters: resolveLimit(
      "maxInputCharacters",
      limits.maxInputCharacters,
    ),
    maxRows: resolveLimit("maxRows", limits.maxRows),
    maxColumns: resolveLimit("maxColumns", limits.maxColumns),
    maxDepth: resolveLimit("maxDepth", limits.maxDepth),
  };
}

function resolveLimit(
  name: keyof TabularLimits,
  value: number | undefined,
): number {
  if (value === undefined) {
    return DEFAULT_TABULAR_LIMITS[name];
  }
  if (!Number.isFinite(value) || value < 1) {
    throw new TabularDataError(
      "invalid-limit",
      `${name} must be a finite number of at least 1.`,
    );
  }
  return Math.min(HARD_TABULAR_LIMITS[name], Math.floor(value));
}

function uniqueLabel(base: string, used: Set<string>): string {
  let label = base;
  let suffix = 2;
  while (used.has(label)) {
    label = `${base} (${suffix})`;
    suffix += 1;
  }
  used.add(label);
  return label;
}

function pathSegment(key: string): string {
  return key.length > 0 ? key : "(empty)";
}

function columnId(index: number): string {
  return `column-${index}`;
}

function isObjectRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function normalizeNeedle(value: string): string {
  return value.trim().toLowerCase();
}

function stripBom(value: string): string {
  return value.charCodeAt(0) === 0xfeff ? value.slice(1) : value;
}

function emptyData(): TabularData {
  return { columns: [], rows: [], sourceRowCount: 0, truncated: false };
}
