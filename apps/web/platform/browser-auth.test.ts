import { afterEach, describe, expect, it, vi } from "vitest";
import { AUTH_REQUIRED_EVENT, browserAuthenticated, browserAuthenticationAvailable, isSameOriginApiRequest } from "./browser-auth";
import { withApiAuthorization } from "./desktop-transport";

afterEach(() => { vi.unstubAllGlobals(); browserAuthenticated(); });

function browser(url = "http://localhost:8787/") {
  const host = Object.assign(new EventTarget(), { location: new URL(url) });
  vi.stubGlobal("window", host);
  return host;
}

describe("browser authentication", () => {
  it("limits browser credentials to same-origin API requests", async () => {
    browser();
    expect(browserAuthenticationAvailable()).toBe(true);
    expect(isSameOriginApiRequest("/api/product/preferences")).toBe(true);
    for (const url of ["http://localhost:9999/api/jobs", "https://evil.example/api/jobs", "/apix", "/assets/test"]) {
      expect(isSameOriginApiRequest(url)).toBe(false);
    }
    browser("http://remote.example/");
    expect(browserAuthenticationAvailable()).toBe(false);
    browser("https://remote.example/");
    expect(browserAuthenticationAvailable()).toBe(true);
  });

  it("uses same-origin cookies, blocks redirects and emits one reauthentication notification", async () => {
    const host = browser();
    const listener = vi.fn();
    host.addEventListener(AUTH_REQUIRED_EVENT, listener);
    const fetchImpl = vi.fn().mockResolvedValue(new Response(null, { status: 401 }));
    const request = withApiAuthorization(fetchImpl, undefined);
    await request("/api/product/preferences");
    await request("/api/product/preferences");
    expect(listener).toHaveBeenCalledTimes(1);
    const init = fetchImpl.mock.calls[0][1];
    expect(init.credentials).toBe("same-origin");
    expect(init.redirect).toBe("error");
    expect(new Headers(init.headers).has("authorization")).toBe(false);
  });

  it("does not invalidate a new login when a previous request fails late", async () => {
    const host = browser();
    const listener = vi.fn();
    host.addEventListener(AUTH_REQUIRED_EVENT, listener);
    let resolve!: (response: Response) => void;
    const request = withApiAuthorization(vi.fn(() => new Promise<Response>((done) => { resolve = done; })), undefined);
    const pending = request("/api/product/preferences");
    browserAuthenticated();
    resolve(new Response(null, { status: 401 }));
    await pending;
    expect(listener).not.toHaveBeenCalled();
  });
});
