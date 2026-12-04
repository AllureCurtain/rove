const DEFAULT_API_BASE = "http://127.0.0.1:8787";

const HOP_BY_HOP_HEADERS = new Set([
  "connection",
  "keep-alive",
  "proxy-authenticate",
  "proxy-authorization",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
]);

export interface RoveApiProxyOptions {
  apiBase?: string;
  apiToken?: string;
  fetchImpl?: typeof fetch;
}

export async function proxyRoveApiRequest(
  request: Request,
  pathSegments: string[],
  options: RoveApiProxyOptions = {},
): Promise<Response> {
  const browserUrl = new URL(request.url);
  const origin = request.headers.get("origin");
  const host = request.headers.get("host");
  const site = request.headers.get("sec-fetch-site");
  // The development proxy can hold an operator credential, so it is a local
  // authority boundary before it rewrites browser headers for the API hop.
  const browserOrigin = loopbackBrowserOrigin(browserUrl, host);
  if (browserOrigin === null
    || (origin !== null && origin !== browserOrigin)
    || (site !== null && site !== "same-origin")) {
    return new Response("request origin not allowed", { status: 403 });
  }
  const fetchImpl = options.fetchImpl ?? fetch;
  const upstreamUrl = buildUpstreamUrl(
    request.url,
    pathSegments,
    options.apiBase ?? process.env.ROVE_API_BASE ?? DEFAULT_API_BASE,
  );
  const headers = proxyRequestHeaders(
    request.headers,
    options.apiToken ?? process.env.ROVE_API_TOKEN,
  );
  if (origin !== null) {
    const upstreamOrigin = new URL(upstreamUrl);
    upstreamOrigin.protocol = browserUrl.protocol;
    headers.set("origin", upstreamOrigin.origin);
  }
  const upstream = await fetchImpl(upstreamUrl, {
    method: request.method,
    headers,
    body: request.body,
    redirect: "manual",
    duplex: "half",
  } as RequestInit);

  return new Response(upstream.body, {
    status: upstream.status,
    statusText: upstream.statusText,
    headers: proxyResponseHeaders(upstream.headers),
  });
}

function loopbackBrowserOrigin(serverUrl: URL, host: string | null): string | null {
  // Next can normalize request.url to localhost even when the browser uses
  // 127.0.0.1 or [::1]. Validate the actual Host independently; forwarded
  // headers never supply browser authority.
  if (serverUrl.protocol !== "http:" && serverUrl.protocol !== "https:") return null;
  const authority = host ?? serverUrl.host;
  const match = /^(localhost|127\.0\.0\.1|\[::1\])(?::([1-9][0-9]{0,4}))?$/.exec(authority);
  if (!match || (match[2] !== undefined && Number(match[2]) > 65535)) return null;
  const actual = new URL(`${serverUrl.protocol}//${authority}`);
  if (actual.port !== serverUrl.port) return null;
  return actual.origin;
}

function buildUpstreamUrl(
  requestUrl: string,
  pathSegments: string[],
  apiBase: string,
): string {
  const request = new URL(requestUrl);
  const base = new URL(apiBase.endsWith("/") ? apiBase : `${apiBase}/`);
  const encodedPath = pathSegments.map(encodeURIComponent).join("/");
  base.pathname = joinPath(base.pathname, encodedPath);
  base.search = request.search;
  return base.toString();
}

function joinPath(basePath: string, path: string): string {
  const trimmedBase = basePath.replace(/\/+$/, "");
  const trimmedPath = path.replace(/^\/+/, "");
  if (!trimmedPath) {
    return trimmedBase || "/";
  }
  return `${trimmedBase}/${trimmedPath}`;
}

function proxyRequestHeaders(
  source: Headers,
  apiToken: string | undefined,
): Headers {
  const headers = new Headers();
  source.forEach((value, key) => {
    // Browser Origin/Referer belong to the Next.js hop. Forwarding them makes the
    // Rust API treat a same-origin proxy call as a cross-origin browser request
    // and reject it when cors_origins is empty.
    if (
      !HOP_BY_HOP_HEADERS.has(key) &&
      key !== "host" &&
      key !== "content-length" &&
      key !== "origin" &&
      key !== "referer"
    ) {
      headers.set(key, value);
    }
  });
  const token = apiToken?.trim();
  if (token) {
    headers.set("authorization", `Bearer ${token}`);
  }
  return headers;
}

function proxyResponseHeaders(source: Headers): Headers {
  const headers = new Headers();
  source.forEach((value, key) => {
    if (!HOP_BY_HOP_HEADERS.has(key) && key !== "content-length") {
      headers.set(key, value);
    }
  });
  return headers;
}
