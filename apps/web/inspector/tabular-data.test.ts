import { describe, expect, it } from "vitest";

import {
  DEFAULT_TABLE_PAGE_SIZE,
  HARD_TABULAR_LIMITS,
  TabularDataError,
  compareTabularValues,
  parseDelimited,
  parseTabularData,
  queryTabularData,
  tabularPageWindow,
} from "./tabular-data";

function values(input: string, format: "csv" | "tsv" | "json" = "csv") {
  const data = parseTabularData(input, format);
  return {
    columns: data.columns.map((column) => column.label),
    rows: data.rows.map((row) => ({ sourceRow: row.sourceRow, values: row.values })),
  };
}

describe("delimited parsing", () => {
  it("handles BOM, quotes, escaped quotes, embedded CRLF, and ragged rows", () => {
    const result = values(
      '﻿name,notes,count\r\nAlice,"Hello, ""world""",2\r\nBob,"line one\r\nline two",10,extra\r\nCara',
    );

    expect(result.columns).toEqual(["name", "notes", "count", "Column 4"]);
    expect(result.rows).toEqual([
      { sourceRow: 1, values: ["Alice", 'Hello, "world"', "2", ""] },
      { sourceRow: 2, values: ["Bob", "line one\r\nline two", "10", "extra"] },
      { sourceRow: 3, values: ["Cara", "", "", ""] },
    ]);
  });

  it("parses quoted TSV tabs and newlines without treating them as record separators", () => {
    expect(values("name\tnote\nAda\t\"a\tb\nc\"\n", "tsv")).toEqual({
      columns: ["name", "note"],
      rows: [{ sourceRow: 1, values: ["Ada", "a\tb\nc"] }],
    });
  });

  it("does not create a row for a final record terminator", () => {
    const data = parseTabularData("a,b\n1,2\n", "csv");
    expect(data.sourceRowCount).toBe(1);
    expect(data.rows).toHaveLength(1);
  });

  it("makes empty and duplicate headers usable and unique", () => {
    const data = parseTabularData("name,name,\n1,2,3", "csv");
    expect(data.columns.map((column) => column.label)).toEqual([
      "name",
      "name (2)",
      "Column 3",
    ]);
    expect(data.columns.map((column) => column.id)).toEqual([
      "column-0",
      "column-1",
      "column-2",
    ]);
  });

  it("reports an unterminated quoted field", () => {
    expect(() => parseTabularData('a,b\n1,"unfinished', "csv")).toThrowError(
      expect.objectContaining({ code: "invalid-delimited" }),
    );
  });

  it("retains a bounded row prefix while still reporting the source count", () => {
    const data = parseTabularData("n\n1\n2\n3\n4", "csv", { maxRows: 2 });
    expect(data.rows.map((row) => row.values[0])).toEqual(["1", "2"]);
    expect(data.rows.map((row) => row.sourceRow)).toEqual([1, 2]);
    expect(data.sourceRowCount).toBe(4);
    expect(data.truncated).toBe(true);
  });

  it("rejects oversized input and records with too many columns", () => {
    expect(() => parseTabularData("a,b\n1,2", "csv", { maxInputCharacters: 4 }))
      .toThrowError(expect.objectContaining({ code: "input-too-large" }));
    expect(() => parseDelimited("a,b,c", ",", { maxColumns: 2 }))
      .toThrowError(expect.objectContaining({ code: "too-many-columns" }));
  });

  it("keeps hard input ceilings even if a caller requests an unbounded limit", () => {
    expect(() =>
      parseTabularData("a", "csv", { maxInputCharacters: Number.MAX_SAFE_INTEGER }),
    ).not.toThrow();
    expect(() =>
      parseTabularData("a", "csv", { maxInputCharacters: Number.POSITIVE_INFINITY }),
    ).toThrowError(expect.objectContaining({ code: "invalid-limit" }));
    expect(HARD_TABULAR_LIMITS.maxRows).toBeLessThan(Number.MAX_SAFE_INTEGER);
  });
});

describe("JSON parsing", () => {
  it("flattens nested objects and arrays into dot paths and unions sparse rows", () => {
    const data = parseTabularData(
      JSON.stringify([
        { id: 1, user: { name: "Ada", active: true }, tags: ["math", "code"] },
        { id: 2, user: { name: "Lin" }, note: null, extra: { value: 3 } },
      ]),
      "json",
    );

    expect(data.columns.map((column) => column.label)).toEqual([
      "id",
      "user.name",
      "user.active",
      "tags.0",
      "tags.1",
      "note",
      "extra.value",
    ]);
    expect(data.rows[0]).toEqual({
      sourceRow: 1,
      values: ["1", "Ada", "true", "math", "code", "", ""],
    });
    expect(data.rows[1]).toEqual({
      sourceRow: 2,
      values: ["2", "Lin", "", "", "", "null", "3"],
    });
  });

  it("unwraps useful named and nested object envelopes", () => {
    const named = parseTabularData('{"data":[{"id":1}]}', "json");
    const nested = parseTabularData(
      '{"meta":{"page":1},"payload":{"records":[{"id":2}]}}',
      "json",
    );
    const unique = parseTabularData('{"payload":{"entries":[{"id":3}]}}', "json");

    expect(named.rows[0].values).toEqual(["1"]);
    expect(nested.rows[0].values).toEqual(["2"]);
    expect(unique.rows[0].values).toEqual(["3"]);
  });

  it("preserves empty nested values instead of making their columns disappear", () => {
    const data = parseTabularData('[{"emptyObject":{},"emptyArray":[]}]', "json");
    expect(data.columns.map((column) => column.label)).toEqual([
      "emptyObject",
      "emptyArray",
    ]);
    expect(data.rows[0].values).toEqual(["{}", "[]"]);
  });

  it("bounds retained JSON rows and nested depth", () => {
    const data = parseTabularData('[{"n":1},{"n":2},{"n":3}]', "json", {
      maxRows: 1,
    });
    expect(data.sourceRowCount).toBe(3);
    expect(data.rows).toHaveLength(1);
    expect(data.truncated).toBe(true);

    expect(() =>
      parseTabularData('[{"a":{"b":{"c":1}}}]', "json", { maxDepth: 1 }),
    ).toThrowError(expect.objectContaining({ code: "nesting-too-deep" }));
  });

  it("rejects malformed JSON, primitive rows, and ambiguous wrappers", () => {
    expect(() => parseTabularData("[{", "json")).toThrowError(TabularDataError);
    expect(() => parseTabularData("[1,2]", "json")).toThrowError(
      expect.objectContaining({ code: "unsupported-json" }),
    );
    expect(() =>
      parseTabularData('{"first":[{"a":1}],"second":[{"b":2}]}', "json"),
    ).toThrowError(expect.objectContaining({ code: "unsupported-json" }));
  });

  it("treats empty and whitespace-only files as empty data", () => {
    expect(parseTabularData("﻿ \n", "json")).toEqual({
      columns: [],
      rows: [],
      sourceRowCount: 0,
      truncated: false,
    });
  });
});

describe("querying and sorting", () => {
  const data = parseTabularData(
    "name,team,score\nAlice,blue,10\nBob,red,2\nCarol,blue,-1\nDave,red,1.5\nErin,blue,unknown",
    "csv",
  );

  it("searches all text case-insensitively without changing source row numbers", () => {
    const rows = queryTabularData(data, { search: "  ALICE " });
    expect(rows.map((row) => row.sourceRow)).toEqual([1]);
    expect(rows[0].values[0]).toBe("Alice");
  });

  it("ANDs per-column include filters with the global search", () => {
    const filters = { [data.columns[1].id]: "BLU" };
    expect(
      queryTabularData(data, { filters }).map((row) => row.values[0]),
    ).toEqual(["Alice", "Carol", "Erin"]);
    expect(
      queryTabularData(data, { filters, search: "car" }).map((row) => row.sourceRow),
    ).toEqual([3]);
  });

  it("sorts complete numbers numerically, not lexicographically", () => {
    const columnId = data.columns[2].id;
    const ascending = queryTabularData(data, {
      sort: { columnId, direction: "asc" },
    });
    const descending = queryTabularData(data, {
      sort: { columnId, direction: "desc" },
    });

    expect(ascending.map((row) => row.values[2])).toEqual([
      "-1",
      "1.5",
      "2",
      "10",
      "unknown",
    ]);
    expect(descending.map((row) => row.values[2])).toEqual([
      "10",
      "2",
      "1.5",
      "-1",
      "unknown",
    ]);
    expect(
      queryTabularData(data, { sort: null }).map((row) => row.sourceRow),
    ).toEqual([1, 2, 3, 4, 5]);
  });

  it("compares integers beyond Number's safe range exactly", () => {
    expect(
      compareTabularValues("9007199254740993", "9007199254740992", "asc"),
    ).toBeGreaterThan(0);
    expect(compareTabularValues("-10", "-2", "desc")).toBeGreaterThan(0);
  });

  it("keeps equal integer, decimal, and exponent representations in source order", () => {
    for (const direction of ["asc", "desc"] as const) {
      expect(compareTabularValues("1", "1.0", direction)).toBe(0);
      expect(compareTabularValues("1e0", "1", direction)).toBe(0);
      const rows = parseTabularData("n\n1.0\n1\n1e0", "csv");
      expect(queryTabularData(rows, { sort: { columnId: "column-0", direction } })
        .map((row) => row.sourceRow)).toEqual([1, 2, 3]);
    }
  });

  it("keeps blanks last and uses source order for ties", () => {
    const tied = parseTabularData("name,n\na,1\nb,\nc,1\nd,2", "csv");
    const columnId = tied.columns[1].id;
    const rows = queryTabularData(tied, {
      sort: { columnId, direction: "desc" },
    });
    expect(rows.map((row) => row.values[0])).toEqual(["d", "a", "c", "b"]);
  });
});

describe("bounded page windows", () => {
  it("uses a bounded default and clamps the requested page and page size", () => {
    expect(DEFAULT_TABLE_PAGE_SIZE).toBe(50);
    expect(tabularPageWindow(120, 0, undefined)).toEqual({
      page: 0,
      pageCount: 3,
      start: 0,
      end: 50,
      pageSize: 50,
    });
    expect(tabularPageWindow(120, 99, 1000)).toEqual({
      page: 0,
      pageCount: 1,
      start: 0,
      end: 120,
      pageSize: 200,
    });
  });

  it("returns an empty window for no rows and clamps negative input", () => {
    expect(tabularPageWindow(0, -4, 25)).toEqual({
      page: 0,
      pageCount: 0,
      start: 0,
      end: 0,
      pageSize: 25,
    });
  });
});
