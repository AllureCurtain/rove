import { authenticationGeneration, browserSessionBinding, requireBrowserAuthentication, isSameOriginApiRequest } from "./browser-auth";

export interface DesktopTransport {
  apiPrefix: string;
  token: string;
}

declare global {
  interface Window {
    __ROVE_API_URL__?: string;
    __ROVE_TOKEN__?: string;
    __ROVE_CREDENTIAL_ENTRY__?: "native" | "loopback";
  }
}

export function desktopCredentialEntry(): "native" | "loopback" | null {
  if (!desktopTransport()) return null;
  const entry = window.__ROVE_CREDENTIAL_ENTRY__;
  // Older hosts only expose the native command. Never infer paste support.
  return entry === undefined ? "native" : entry === "native" || entry === "loopback" ? entry : null;
}

export function providerCredentialEntryAvailable(): boolean {
  if (desktopCredentialEntry() === "loopback") return true;
  if (typeof window === "undefined") return false;
  return ["http:", "https:"].includes(window.location.protocol)
    && ["localhost", "127.0.0.1", "::1", "[::1]"].includes(window.location.hostname);
}

export function desktopTransport(): DesktopTransport | null {
  if (typeof window === "undefined") {
    return null;
  }
  const rawBase = window.__ROVE_API_URL__?.trim();
  const token = window.__ROVE_TOKEN__?.trim();
  if (!rawBase || !token) {
    return null;
  }
  let base: URL;
  try {
    base = new URL(rawBase);
  } catch {
    return null;
  }
  if (
    base.protocol !== "http:" ||
    !["127.0.0.1", "localhost", "[::1]"].includes(base.hostname) ||
    base.username !== "" ||
    base.password !== "" ||
    base.search !== "" ||
    base.hash !== ""
  ) {
    return null;
  }
  base.pathname = base.pathname.replace(/\/+$/, "");
  return { apiPrefix: base.toString().replace(/\/$/, ""), token };
}

export function withApiAuthorization(
  fetchImpl: typeof globalThis.fetch,
  token: string | undefined,
): typeof globalThis.fetch {
  return (async (input: RequestInfo | URL, init?: RequestInit) => {
    const browserRequest = token === undefined && isSameOriginApiRequest(input);
    const generation = authenticationGeneration();
    const bearer = token?.trim();
    const headers = new Headers(input instanceof Request ? input.headers : undefined);
    new Headers(init?.headers).forEach((value, name) => headers.set(name, value));
    const binding = browserRequest ? browserSessionBinding() : undefined;
    if (binding) headers.set("x-rove-session-binding", binding);
    if (bearer) headers.set("authorization", `Bearer ${bearer}`);
    const response = bearer || browserRequest
      ? await fetchImpl(input, { ...init, headers, redirect: "error", ...(browserRequest ? { credentials: "same-origin" as const } : {}) })
      : await (init === undefined ? fetchImpl(input) : fetchImpl(input, init));
    if (response.status === 401 && browserRequest) requireBrowserAuthentication(generation);
    return response;
  }) as typeof globalThis.fetch;
}
