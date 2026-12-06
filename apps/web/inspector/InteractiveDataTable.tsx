"use client";

import { useEffect, useMemo, useState } from "react";

import { useCopy } from "../copy/CopyProvider";

import {
  TabularDataError,
  parseTabularData,
  queryTabularData,
  tabularPageWindow,
  type SortDirection,
  type TabularData,
  type TabularDataErrorCode,
  type TabularDataFormat,
  type TabularLimits,
} from "./tabular-data";

export interface InteractiveDataTableProps {
  /** Text already loaded by the host; this component performs no network I/O. */
  content: string | null | undefined;
  format: TabularDataFormat;
  /** Accessible name, normally the workspace-relative file path. */
  label?: string;
  loading?: boolean;
  /** A host loading error. Parse errors are also surfaced by the component. */
  error?: string | null;
  /** Optional pre-parsed result from a host that already validated structure. */
  precomputed?: {
    data: TabularData | null;
    error: TabularDataErrorCode | "unknown" | null;
  } | null;
  /** Optional lower resource limits; hard ceilings remain enforced by the parser. */
  limits?: Partial<TabularLimits>;
  /** Requested page size, clamped to 1–200. Defaults to 50. */
  pageSize?: number;
}

type ColumnSort = { columnId: string; direction: SortDirection } | null;

/**
 * Standalone, dependency-free table for CSV, TSV, and JSON file content.
 * Paging rather than fixed-height virtualization keeps multiline cells safe;
 * filtering and sorting still run against every retained source row.
 */
export function InteractiveDataTable({
  content,
  format,
  label,
  loading = false,
  error: hostError = null,
  precomputed = null,
  limits,
  pageSize,
}: InteractiveDataTableProps) {
  const { t } = useCopy();
  const tableLabel = label ?? t("tablePreview.label");
  const [search, setSearch] = useState("");
  const [filters, setFilters] = useState<Record<string, string>>({});
  const [sort, setSort] = useState<ColumnSort>(null);
  const [requestedPage, setRequestedPage] = useState(0);

  const maxInputCharacters = limits?.maxInputCharacters;
  const maxRows = limits?.maxRows;
  const maxColumns = limits?.maxColumns;
  const maxDepth = limits?.maxDepth;

  const parsed = useMemo(() => {
    if (loading || hostError) {
      return { data: null, error: null };
    }
    if (precomputed) {
      return precomputed;
    }
    try {
      return {
        data: parseTabularData(content ?? "", format, {
          maxInputCharacters,
          maxRows,
          maxColumns,
          maxDepth,
        }),
        error: null,
      };
    } catch (caught) {
      return {
        data: null,
        error: caught instanceof TabularDataError ? caught.code : "unknown",
      };
    }
  }, [
    content,
    format,
    hostError,
    loading,
    maxColumns,
    maxDepth,
    maxInputCharacters,
    maxRows,
    precomputed,
  ]);

  // A new file must not inherit positional column filters from the old file.
  useEffect(() => {
    setSearch("");
    setFilters({});
    setSort(null);
    setRequestedPage(0);
  }, [content, format]);

  const data = parsed.data;
  const visibleRows = useMemo(
    () => (data ? queryTabularData(data, { search, filters, sort }) : []),
    [data, filters, search, sort],
  );
  const window = tabularPageWindow(visibleRows.length, requestedPage, pageSize);
  const pageRows = visibleRows.slice(window.start, window.end);
  const error = hostError || (parsed.error ? t(`tablePreview.errors.${parsed.error}`) : null);
  const hasFilters =
    search.length > 0 || Object.values(filters).some((value) => value.length > 0);

  function updateSearch(value: string) {
    setSearch(value);
    setRequestedPage(0);
  }

  function updateFilter(columnId: string, value: string) {
    setFilters((current) => {
      const next = { ...current };
      if (value.length > 0) {
        next[columnId] = value;
      } else {
        delete next[columnId];
      }
      return next;
    });
    setRequestedPage(0);
  }

  function clearFilters() {
    setSearch("");
    setFilters({});
    setRequestedPage(0);
  }

  function cycleSort(columnId: string) {
    setSort((current) => {
      if (current?.columnId !== columnId) {
        return { columnId, direction: "asc" };
      }
      if (current.direction === "asc") {
        return { columnId, direction: "desc" };
      }
      return null;
    });
    setRequestedPage(0);
  }

  return (
    <section
      className="inspector-section idt-root"
      aria-label={tableLabel}
      aria-busy={loading}
    >
      {loading ? (
        <p className="inspector-empty-line idt-state idt-state--loading" role="status">
          {t("tablePreview.loading")}
        </p>
      ) : null}

      {!loading && error ? (
        <p className="inspector-empty-line idt-state idt-state--error" role="alert">
          {error}
        </p>
      ) : null}

      {!loading && !error && data ? (
        <>
          <p className="idt-counts" role="status" aria-live="polite" aria-atomic="true">
            {t("tablePreview.counts", { visible: visibleRows.length, loaded: data.rows.length, columns: data.columns.length })}
          </p>

          {data.truncated ? (
            <p className="inspector-empty-line idt-truncated" role="status">
              {t("tablePreview.truncated", { loaded: data.rows.length, total: data.sourceRowCount })}
            </p>
          ) : null}

          {data.rows.length === 0 ? (
            <p className="inspector-empty-line idt-state idt-state--empty" role="status">
              {t("tablePreview.empty")}
            </p>
          ) : (
            <>
              <div className="idt-toolbar" role="group" aria-label={t("tablePreview.controls")}>
                <label className="idt-search">
                  <span className="idt-search__label">{t("tablePreview.search")}</span>
                  <input
                    type="search"
                    value={search}
                    onChange={(event) => updateSearch(event.target.value)}
                    placeholder={t("tablePreview.searchPlaceholder")}
                  />
                </label>
                <button
                  type="button"
                  className="ghost idt-clear"
                  onClick={clearFilters}
                  disabled={!hasFilters}
                >
                  {t("tablePreview.clear")}
                </button>
              </div>

              <div className="idt-table-region" tabIndex={0} role="region" aria-label={t("tablePreview.scrollRegion", { name: tableLabel })}>
                <table className="idt-table" aria-label={tableLabel}>
                  <thead>
                    <tr>
                      <th className="idt-row-number-heading" scope="col">
                        {t("tablePreview.row")}
                      </th>
                      {data.columns.map((column) => {
                        const active = sort?.columnId === column.id ? sort : null;
                        const nextDirection: SortDirection =
                          active?.direction === "asc"
                            ? "desc"
                            : active?.direction === "desc"
                              ? "asc"
                              : "asc";
                        return (
                          <th
                            key={column.id}
                            scope="col"
                            aria-sort={
                              active
                                ? active.direction === "asc"
                                  ? "ascending"
                                  : "descending"
                                : "none"
                            }
                          >
                            <button
                              type="button"
                              className="ghost idt-sort"
                              onClick={() => cycleSort(column.id)}
                              aria-label={t("tablePreview.sort", { column: column.label })}
                              title={
                                active?.direction === "desc"
                                  ? t("tablePreview.unsort")
                                  : t(nextDirection === "asc" ? "tablePreview.ascending" : "tablePreview.descending")
                              }
                            >
                              <span>{column.label}</span>
                              <span className="idt-sort__marker" aria-hidden="true">
                                {active ? (active.direction === "asc" ? "↑" : "↓") : "↕"}
                              </span>
                            </button>
                          </th>
                        );
                      })}
                    </tr>
                    {data.columns.length > 0 ? (
                      <tr className="idt-filter-row">
                        <th scope="col">{t("tablePreview.filter")}</th>
                        {data.columns.map((column) => (
                          <td key={column.id}>
                            <label className="idt-filter">
                              <span className="idt-filter__label">{t("tablePreview.include")}</span>
                              <input
                                type="search"
                                value={filters[column.id] ?? ""}
                                onChange={(event) => updateFilter(column.id, event.target.value)}
                                aria-label={t("tablePreview.filterColumn", { column: column.label })}
                                placeholder={t("tablePreview.contains")}
                              />
                            </label>
                          </td>
                        ))}
                      </tr>
                    ) : null}
                  </thead>
                  <tbody>
                    {pageRows.map((row) => (
                      <tr key={row.sourceRow} data-source-row={row.sourceRow}>
                        <th className="idt-row-number" scope="row">
                          {row.sourceRow}
                        </th>
                        {data.columns.map((column, index) => (
                          <td className="idt-cell" key={column.id}>
                            {row.values[index] ?? ""}
                          </td>
                        ))}
                      </tr>
                    ))}
                    {pageRows.length === 0 ? (
                      <tr className="idt-no-results">
                        <td colSpan={data.columns.length + 1}>
                          {t("tablePreview.noResults")}
                        </td>
                      </tr>
                    ) : null}
                  </tbody>
                </table>
              </div>

              {visibleRows.length > 0 ? (
                <nav className="idt-pagination" aria-label={t("tablePreview.pages")}>
                  <button
                    type="button"
                    className="ghost idt-page-button"
                    onClick={() => setRequestedPage(window.page - 1)}
                    disabled={window.page <= 0}
                  >
                    {t("tablePreview.previous")}
                  </button>
                  <span className="idt-page-status">
                    {t("tablePreview.pageStatus", { page: window.page + 1, pages: window.pageCount, start: window.start + 1, end: window.end, total: visibleRows.length })}
                  </span>
                  <button
                    type="button"
                    className="ghost idt-page-button"
                    onClick={() => setRequestedPage(window.page + 1)}
                    disabled={window.page + 1 >= window.pageCount}
                  >
                    {t("tablePreview.next")}
                  </button>
                </nav>
              ) : null}
            </>
          )}
        </>
      ) : null}
    </section>
  );
}
