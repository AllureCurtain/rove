import { describe, expect, it, vi } from "vitest";

import { proxyRoveApiRequest } from "./rove-api-proxy";

describe("rove API proxy", () => {
  it("injects the server-side API token into upstream requests", async () => {
    const fetchImpl = vi.fn().mockResolvedValue(new Response("{}", { status: 200 }));
    const request = new Request("http://localhost:3000/api/jobs?trace=1", {
      method: "POST",
      headers: {
        "content-type": "application/json",
      },
      body: JSON.stringify({ message: "hello" }),
    });

    await proxyRoveApiRequest(request, ["jobs"], {
      apiBase: "http://127.0.0.1:8787",
      apiToken: "secret-token",
      fetchImpl,
    });

    expect(fetchImpl).toHaveBeenCalledTimes(1);
    const [url, init] = fetchImpl.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("http://127.0.0.1:8787/jobs?trace=1");
    expect(new Headers(init.headers).get("authorization")).toBe(
      "Bearer secret-token",
    );
    expect(new Headers(init.headers).get("content-type")).toBe("application/json");
  });

  it("omits authorization when no server-side token is configured", async () => {
    const fetchImpl = vi.fn().mockResolvedValue(new Response("{}", { status: 200 }));
    const request = new Request("http://localhost:3000/api/jobs/job-1/state");

    await proxyRoveApiRequest(request, ["jobs", "job-1", "state"], {
      apiBase: "http://127.0.0.1:8787",
      apiToken: "",
      fetchImpl,
    });

    const [, init] = fetchImpl.mock.calls[0] as [string, RequestInit];
    expect(new Headers(init.headers).has("authorization")).toBe(false);
  });

  it("rewrites a validated browser Origin for the Rust API and removes Referer", async () => {
    const fetchImpl = vi.fn().mockResolvedValue(new Response("{}", { status: 200 }));
    const request = new Request("http://localhost:3000/api/bench/runs", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        origin: "http://localhost:3000",
        referer: "http://localhost:3000/",
      },
      body: JSON.stringify({ suite: "dataprep", profile: "default" }),
    });

    await proxyRoveApiRequest(request, ["bench", "runs"], {
      apiBase: "http://127.0.0.1:8787",
      fetchImpl,
    });

    const [url, init] = fetchImpl.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("http://127.0.0.1:8787/bench/runs");
    const headers = new Headers(init.headers);
    expect(headers.get("origin")).toBe("http://127.0.0.1:8787");
    expect(headers.has("referer")).toBe(false);
    expect(headers.get("content-type")).toBe("application/json");
  });

  it("rejects rebinding, cross-origin and same-site cross-port requests before using operator credentials", async () => {
    const fetchImpl = vi.fn();
    for (const [url, headers] of [
      ["http://evil.example:3000/api/jobs", {}],
      ["http://localhost:3000/api/jobs", { host: "evil.example" }],
      ["http://localhost:3000/api/jobs", { origin: "http://localhost:9999" }],
      ["http://localhost:3000/api/jobs", { "sec-fetch-site": "same-site" }],
      ["http://localhost:3000/api/jobs", { "sec-fetch-site": "cross-site" }],
    ] as Array<[string, Record<string, string>]>) {
      const response = await proxyRoveApiRequest(new Request(url, { headers }), ["jobs"], { apiToken: "fixture", fetchImpl });
      expect(response.status).toBe(403);
    }
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it.each(["localhost", "127.0.0.1", "[::1]"])("accepts the actual %s browser authority after Next URL normalization", async (hostname) => {
    const fetchImpl = vi.fn().mockResolvedValue(new Response("{}"));
    const response = await proxyRoveApiRequest(new Request("http://localhost:3000/api/jobs", {
      headers: { host: `${hostname}:3000`, origin: `http://${hostname}:3000`, "sec-fetch-site": "same-origin", "x-forwarded-host": "untrusted.example" },
    }), ["jobs"], { apiToken: "fixture", fetchImpl });
    expect(response.status).toBe(200);
    expect(fetchImpl).toHaveBeenCalledTimes(1);
  });

  it.each([
    "localhost:3000,evil.example", "user@localhost:3000", "localhost:3000/path",
    "localhost:3000#evil", "localhost:3000?evil", "localhost:65536",
    "localhost:03000", "127.1:3000", "2130706433:3000", "localhost.:3000",
    "localhost:9999", "[::ffff:127.0.0.1]:3000",
  ])("rejects malformed or mismatched Host %s", async (host) => {
    const fetchImpl = vi.fn();
    const response = await proxyRoveApiRequest(new Request("http://localhost:3000/api/jobs", {
      headers: { host, "x-forwarded-host": "localhost:3000" },
    }), ["jobs"], { apiToken: "fixture", fetchImpl });
    expect(response.status).toBe(403);
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it("binds Origin to the actual Host, not Next's normalized URL", async () => {
    const fetchImpl = vi.fn();
    const response = await proxyRoveApiRequest(new Request("http://localhost:3000/api/jobs", {
      headers: { host: "127.0.0.1:3000", origin: "http://localhost:3000", "sec-fetch-site": "same-origin" },
    }), ["jobs"], { apiToken: "fixture", fetchImpl });
    expect(response.status).toBe(403);
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it("forwards explicit login credentials and HttpOnly session cookies without a configured proxy token", async () => {
    const fetchImpl = vi.fn().mockResolvedValue(new Response(null, {
      status: 204, headers: { "set-cookie": "rove_session=fixture; Path=/api; HttpOnly; SameSite=Strict" },
    }));
    const response = await proxyRoveApiRequest(new Request("http://localhost:3000/api/auth/session", {
      method: "POST", headers: { authorization: "Bearer fixture", origin: "http://localhost:3000", cookie: "rove_session=previous" },
    }), ["auth", "session"], { apiToken: "", fetchImpl });
    const headers = new Headers(fetchImpl.mock.calls[0][1].headers);
    expect(headers.get("authorization")).toBe("Bearer fixture");
    expect(headers.get("cookie")).toBe("rove_session=previous");
    expect(response.headers.get("set-cookie")).toContain("HttpOnly");
  });

  it("passes through SSE response bodies and streaming headers", async () => {
    const stream = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("event: message\n\n"));
        controller.close();
      },
    });
    const upstream = new Response(stream, {
      status: 200,
      headers: {
        "content-type": "text/event-stream",
        "cache-control": "no-cache",
      },
    });
    const fetchImpl = vi.fn().mockResolvedValue(upstream);
    const request = new Request("http://localhost:3000/api/jobs/job-1/events");

    const response = await proxyRoveApiRequest(
      request,
      ["jobs", "job-1", "events"],
      {
        apiBase: "http://127.0.0.1:8787",
        fetchImpl,
      },
    );

    expect(response.headers.get("content-type")).toContain("text/event-stream");
    expect(response.headers.get("cache-control")).toBe("no-cache");
    await expect(response.text()).resolves.toBe("event: message\n\n");
  });
});
