// @vitest-environment jsdom
import { act } from "react";
import { CopyProvider } from "../copy/CopyProvider";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import {
  InteractiveDataTable,
  type InteractiveDataTableProps,
} from "./InteractiveDataTable";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  localStorage.setItem("rove.locale", "en-US");
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  localStorage.removeItem("rove.locale");
});

async function renderTable(overrides: Partial<InteractiveDataTableProps> = {}) {
  const props: InteractiveDataTableProps = {
    content: "name\nAda",
    format: "csv",
    label: "data.csv",
    ...overrides,
  };
  await act(async () => {
    root.render(<CopyProvider><InteractiveDataTable {...props} /></CopyProvider>);
  });
}

async function click(button: HTMLButtonElement) {
  await act(async () => {
    button.click();
  });
}

async function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(
    window.HTMLInputElement.prototype,
    "value",
  )!.set!;
  await act(async () => {
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

function button(label: string): HTMLButtonElement {
  const found = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).find(
    (candidate) => candidate.textContent?.trim() === label,
  );
  if (!found) throw new Error(`Button not found: ${label}`);
  return found;
}

function sourceRows(): number[] {
  return Array.from(
    container.querySelectorAll<HTMLTableRowElement>("tbody tr[data-source-row]"),
  ).map((row) => Number(row.dataset.sourceRow));
}

describe("InteractiveDataTable states and accessibility", () => {
  it("renders host loading and error states, parse errors, and empty data", async () => {
    await renderTable({ loading: true });
    expect(container.querySelector('[role="status"]')?.textContent).toContain("Loading");
    expect(container.querySelector("section")?.getAttribute("aria-busy")).toBe("true");
    expect(container.querySelector("table")).toBeNull();

    await renderTable({ loading: false, error: "File could not be read" });
    expect(container.querySelector('[role="alert"]')?.textContent).toBe(
      "File could not be read",
    );
    expect(container.querySelector("table")).toBeNull();

    await renderTable({ error: null, content: 'a,b\n1,"unterminated' });
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(
      "invalid quotation marks",
    );

    await renderTable({ content: "" });
    expect(container.textContent).toContain("No tabular rows to display");
    expect(container.querySelector(".idt-counts")?.textContent).toContain("0 of 0 loaded rows");
  });

  it("names the region/table and associates every control with a label", async () => {
    await renderTable({ content: "name,score\nAda,2" });
    expect(container.querySelector("section")?.getAttribute("aria-label")).toBe("data.csv");
    expect(container.querySelector("table")?.getAttribute("aria-label")).toBe("data.csv");
    expect(container.querySelector('input[type="search"]')?.closest("label")).not.toBeNull();

    const sort = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Sort by score"]',
    )!;
    expect(sort.type).toBe("button");
    sort.focus();
    expect(document.activeElement).toBe(sort);
    expect(container.querySelector('input[aria-label="Filter score"]')?.closest("label"))
      .not.toBeNull();
  });

  it("shows clear row and column counts and a bounded-input notice", async () => {
    await renderTable({ content: "a,b,c\n1,2,3\n4,5,6", limits: { maxRows: 1 } });
    expect(container.querySelector(".idt-counts")?.textContent).toContain("1 of 1 loaded rows");
    expect(container.querySelector(".idt-counts")?.textContent).toContain("3 columns");
    expect(container.querySelector(".idt-truncated")?.textContent).toContain(
      "first 1 of 2 rows",
    );
  });
});

describe("InteractiveDataTable querying", () => {
  it("searches and applies per-column include filters without renumbering rows", async () => {
    await renderTable({ content: "name,team,score\nAmy,blue,10\nBob,red,4\nAlice,blue,2" });
    const search = container.querySelector<HTMLInputElement>(
      'input[type="search"]',
    )!;
    await setInputValue(search, "a");
    expect(sourceRows()).toEqual([1, 3]);

    const nameFilter = container.querySelector<HTMLInputElement>(
      'input[aria-label="Filter name"]',
    )!;
    await setInputValue(nameFilter, "ali");
    expect(sourceRows()).toEqual([3]);
    expect(container.querySelector(".idt-counts")?.textContent).toContain(
      "1 of 3 loaded rows",
    );
  });

  it("cycles ascending, descending, and unsorted with honest numeric ordering", async () => {
    await renderTable({ content: "name,score\ntwo,2\nten,10\nnegative,-1\none,1" });
    const sort = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Sort by score"]',
    )!;

    await click(sort);
    expect(sourceRows()).toEqual([3, 4, 1, 2]);
    expect(sort.closest("th")?.getAttribute("aria-sort")).toBe("ascending");

    await click(sort);
    expect(sourceRows()).toEqual([2, 1, 4, 3]);
    expect(sort.closest("th")?.getAttribute("aria-sort")).toBe("descending");

    await click(sort);
    expect(sourceRows()).toEqual([1, 2, 3, 4]);
    expect(sort.closest("th")?.getAttribute("aria-sort")).toBe("none");
  });

  it("offers a no-results state and a keyboard-focusable clear control", async () => {
    await renderTable({ content: "name\nAda\nLin" });
    const clear = button("Clear filters");
    expect(clear.disabled).toBe(true);
    await setInputValue(container.querySelector<HTMLInputElement>('input[type="search"]')!, "nobody");

    expect(sourceRows()).toEqual([]);
    expect(container.querySelector(".idt-no-results")?.textContent).toContain("No rows match");
    expect(clear.disabled).toBe(false);
    clear.focus();
    expect(document.activeElement).toBe(clear);
    await click(clear);
    expect(sourceRows()).toEqual([1, 2]);
    expect(clear.disabled).toBe(true);
  });

  it("renders nested JSON columns and scalar values", async () => {
    await renderTable({
      format: "json",
      label: "data.json",
      content: '{"items":[{"user":{"name":"Ada"},"active":true}]}',
    });
    expect(container.textContent).toContain("user.name");
    expect(container.textContent).toContain("active");
    expect(container.querySelector("tbody tr")?.textContent).toContain("Ada");
    expect(container.querySelector("tbody tr")?.textContent).toContain("true");
  });
});

describe("InteractiveDataTable bounded rendering", () => {
  it("renders only one page of a large file and pages through all filtered rows", async () => {
    const csv = [
      "name,n",
      ...Array.from({ length: 1000 }, (_, index) => `row-${index + 1},${index + 1}`),
    ].join("\n");
    await renderTable({ content: csv });

    expect(container.querySelectorAll("tbody tr[data-source-row]")).toHaveLength(50);
    expect(sourceRows()[0]).toBe(1);
    expect(sourceRows().at(-1)).toBe(50);
    expect(container.querySelector(".idt-page-status")?.textContent).toContain("Page 1 of 20");
    expect(button("Previous page").disabled).toBe(true);

    await click(button("Next page"));
    expect(container.querySelectorAll("tbody tr[data-source-row]")).toHaveLength(50);
    expect(sourceRows()[0]).toBe(51);
    expect(sourceRows().at(-1)).toBe(100);
    expect(container.querySelector(".idt-page-status")?.textContent).toContain(
      "Showing 51–100 of 1000 rows",
    );

    await setInputValue(
      container.querySelector<HTMLInputElement>('input[aria-label="Filter name"]')!,
      "row-1000",
    );
    expect(sourceRows()).toEqual([1000]);
    expect(container.querySelector(".idt-page-status")?.textContent).toContain(
      "Showing 1–1 of 1 rows",
    );
    expect(button("Next page").disabled).toBe(true);
  });

  it("honors a smaller page size and disables both controls on a single page", async () => {
    await renderTable({ content: "n\n1\n2\n3", pageSize: 2 });
    expect(sourceRows()).toEqual([1, 2]);
    await click(button("Next page"));
    expect(sourceRows()).toEqual([3]);
    expect(button("Previous page").disabled).toBe(false);
    expect(button("Next page").disabled).toBe(true);
    await click(button("Previous page"));
    expect(sourceRows()).toEqual([1, 2]);
  });
});
