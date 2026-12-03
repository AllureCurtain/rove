export const AUTH_REQUIRED_EVENT = "rove-api-auth-required";
let generation = 0;
let notified = false;

export function browserAuthenticationAvailable(): boolean {
  if (typeof window === "undefined" || !window.location) return false;
  return window.location.protocol === "https:" || (
    window.location.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(window.location.hostname)
  );
}

const BINDING_KEY = "rove.browser-binding.v1";
let volatileBinding: string | undefined;

// The binding alone is not authentication: the server also requires the
// HttpOnly cookie. Its origin-scoped storage protects cookies' lack of ports.
export function browserSessionBinding(): string | undefined {
  if (!browserAuthenticationAvailable()) return undefined;
  try {
    const binding = window.sessionStorage.getItem(BINDING_KEY);
    return binding && /^[a-f0-9]{64}$/.test(binding) ? binding : undefined;
  } catch { return volatileBinding; }
}

export function createBrowserSessionBinding(): string {
  const bytes = window.crypto.getRandomValues(new Uint8Array(32));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

export function saveBrowserSessionBinding(binding: string): void {
  volatileBinding = binding;
  try { window.sessionStorage.setItem(BINDING_KEY, binding); } catch { /* Page memory still supports a login. */ }
}

export function clearBrowserSessionBinding(): void {
  volatileBinding = undefined;
  try { window.sessionStorage.removeItem(BINDING_KEY); } catch { /* Storage may be disabled. */ }
}

export function authenticationGeneration(): number { return generation; }

export function browserAuthenticated(): void {
  generation += 1;
  notified = false;
}

export function requireBrowserAuthentication(requestGeneration: number): void {
  if (requestGeneration !== generation || notified || typeof window === "undefined") return;
  notified = true;
  window.dispatchEvent(new Event(AUTH_REQUIRED_EVENT));
}

export function isSameOriginApiRequest(input: RequestInfo | URL): boolean {
  if (!browserAuthenticationAvailable()) return false;
  try {
    const url = new URL(input instanceof Request ? input.url : String(input), window.location.href);
    return url.origin === window.location.origin && (url.pathname === "/api" || url.pathname.startsWith("/api/"));
  } catch { return false; }
}
