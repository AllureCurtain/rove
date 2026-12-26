import { browserSessionBinding, clearBrowserSessionBinding } from './browser-auth.js';

export const validId = value => /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/.test(value);

export class ApiError extends Error {
  constructor(status, response) {
    super(`HTTP ${status}`);
    this.status = status;
    this.response = response;
  }
}

export async function request(path, { method = 'GET', binding = browserSessionBinding(), headers, signal, body, keepalive } = {}) {
  if (!binding) throw new ApiError(401);
  const response = await fetch(`/api/${path}`, {
    method, signal, body, keepalive, credentials: 'same-origin', redirect: 'error', cache: 'no-store',
    headers: { 'X-Rove-Session-Binding': binding, ...headers },
  });
  if (response.status === 401 && binding === browserSessionBinding()) clearBrowserSessionBinding();
  return response;
}

export async function read(path, signal) {
  const response = await request(path, { signal: AbortSignal.any([signal, AbortSignal.timeout(10000)]) });
  if (!response.ok) throw new ApiError(response.status);
  return response.text();
}

export async function openStream(path, after, signal) {
  const headers = { Accept: 'text/event-stream' };
  if (after !== undefined) headers['Last-Event-ID'] = after;
  const opening = new AbortController();
  const timeout = setTimeout(() => opening.abort(), 10000);
  try {
    const response = await request(path, { headers, signal: AbortSignal.any([signal, opening.signal]) });
    if (!response.ok) throw new ApiError(response.status, response);
    if (!response.headers.get('content-type')?.startsWith('text/event-stream')) {
      await response.body?.cancel();
      throw new Error('Expected SSE');
    }
    return response;
  } finally {
    clearTimeout(timeout);
  }
}

export async function* frames(response) {
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
  let buffer = '';
  let timeout;
  try {
    while (true) {
      // Axum sends a keep-alive comment every 15s on an idle stream.
      timeout = setTimeout(() => reader.cancel().catch(() => {}), 45000);
      const { done, value } = await reader.read();
      clearTimeout(timeout);
      if (done) throw new Error('EOF');
      buffer += value;
      const frames = buffer.split(/\r?\n\r?\n/);
      buffer = frames.pop();
      for (const frame of frames) {
        if (frame.length > 4 * 1024 * 1024) throw new Error('Frame too large');
        const id = /^id: *(\d+)\r?$/m.exec(frame)?.[1];
        const data = frame.split(/\r?\n/).filter(line => line.startsWith('data:'));
        if (!data.length) continue;
        if (!id || id.length > 20) throw new Error('Invalid id');
        yield { id, data: data.map(line => line.slice(5).trimStart()).join('\n') };
      }
      if (buffer.length > 4 * 1024 * 1024) throw new Error('Frame too large');
    }
  } finally {
    clearTimeout(timeout);
    await reader.cancel().catch(() => {});
  }
}

// Retry reads only. A persistent failure leaves the controls disabled.
export async function recover(signal, attempt, notify) {
  let failures = 0;
  while (!signal.aborted) {
    const start = performance.now();
    try {
      await attempt();
      return;
    } catch (error) {
      if (signal.aborted) return;
      if (error.status === 401) return notify('login', '');
      if (performance.now() - start > 15000) failures = 0;
      if (failures >= 5 || [400, 403, 404].includes(error.status)) return notify('unavailable', '');
      notify('retry', '');
      await new Promise(resolve => setTimeout(resolve, 250 * 2 ** failures));
      failures++;
    }
  }
}
