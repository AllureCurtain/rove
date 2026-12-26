import { installChat } from './chat.js';
import { frames, openStream, read, recover, request, validId } from './client.js';

const panel = document.getElementById('catalog');
const nav = panel.querySelector('nav');
const list = panel.querySelector('ul');
const previewButton = document.getElementById('preview');
const status = panel.querySelector('p');
const dialog = document.querySelector('dialog');
let dispatch;
let sessions;
let selected;
let directory;
let previewOwner;
let pendingPreview;

export function requested_catalog() {
  return new URLSearchParams(location.search).has('catalog');
}

export function install_catalog(callback) {
  dispatch = callback;
  const editor = document.querySelector('body > textarea');
  installChat(callback, editor);
  editor.setAttribute('aria-label', '搜索会话标题');
  editor.addEventListener('keydown', event => {
    if (event.key === 'Tab' && !event.isComposing) event.stopImmediatePropagation();
  }, true);
  editor.addEventListener('focus', () => queueMicrotask(() => {
    if (document.activeElement === editor) dispatch(panel.hidden ? 'chat-editor' : 'search', '');
  }));
  panel.hidden = false;
  previewButton.onclick = () => dispatch('preview', '');
  previewButton.onfocus = () => dispatch('focus-preview', '');
  dialog.onclose = () => closePreview();
  window.addEventListener('pagehide', () => {
    directory.abort();
    sessions?.abort();
    closePreview();
  });
  window.addEventListener('pageshow', e => { if (e.persisted) location.reload(); });
  queueMicrotask(subscribe);
}

export function announce_catalog(message, enabled) {
  if (status.textContent !== message) status.textContent = message;
  previewButton.disabled = !enabled;
}

export function visible_sessions(first, end) {
  if (window.roveMeasurements) Object.assign(window.roveMeasurements, { first, end });
}

export function update_catalog(workspaces, current, items) {
  const buttons = new Map([...nav.children].map(button => [button.value, button]));
  for (const [index, [id, name]] of JSON.parse(workspaces).entries()) {
    const button = buttons.get(id) ?? document.createElement('button');
    buttons.delete(id);
    button.textContent = name;
    button.value = id;
    button.setAttribute('aria-pressed', String(id === current));
    button.onclick = () => dispatch('select', id);
    button.onfocus = () => dispatch('focus', id);
    if (nav.children[index] !== button) nav.insertBefore(button, nav.children[index] ?? null);
  }
  for (const button of buttons.values()) button.remove();
  const rows = new Map([...list.children].map(row => [row.firstChild.value, row]));
  for (const [index, [id, title, state]] of JSON.parse(items).entries()) {
    const row = rows.get(id) ?? document.createElement('li');
    const button = row.firstChild ?? document.createElement('button');
    rows.delete(id);
    button.value = id;
    button.textContent = `${title}　${state}`;
    button.onclick = () => dispatch('open', id);
    button.onfocus = () => dispatch('focus-session', id);
    if (!row.firstChild) row.append(button);
    if (list.children[index] !== row) list.insertBefore(row, list.children[index] ?? null);
  }
  for (const row of rows.values()) row.remove();
}

export function load_sessions(workspace) {
  sessions?.abort();
  if (workspace !== selected) closePreview();
  selected = workspace;
  if (!workspace) return;
  sessions = new AbortController();
  const { signal } = sessions;
  queueMicrotask(async () => {
    if (signal.aborted) return;
    try {
      if (!validId(workspace)) throw new Error('Invalid workspace');
      const query = new URLSearchParams({ workspace_id: workspace, limit: '100' });
      const seen = new Set();
      while (!signal.aborted) {
        const raw = await read(`product/sessions?${query}`, signal);
        if (signal.aborted) return;
        const result = dispatch('sessions', raw);
        if (result === 'ok') return;
        if (!result.startsWith('next:') || seen.has(result)) throw new Error('Invalid page');
        seen.add(result);
        query.set('cursor', result.slice(5));
      }
    } catch (error) {
      if (!signal.aborted) dispatch(error.status === 401 ? 'login' : 'unavailable', '');
    }
  });
}

// Subscribe before taking the snapshot. Changes during the fetch stay queued
// in the stream. After a cursor reset even the selected workspace can be gone.
function subscribe() {
  directory = new AbortController();
  const { signal } = directory;
  let cursor;
  recover(signal, async () => {
    const controller = new AbortController();
    const live = AbortSignal.any([signal, controller.signal]);
    const refresh = async () => {
      const data = await read('product/workspaces', live);
      if (!live.aborted && !dispatch('workspaces', data)) throw new Error('Invalid catalog');
    };
    try {
      let response;
      try {
        response = await openStream('product/events', cursor, live);
      } catch (error) {
        if (error.status !== 409 || dispatch('error', await error.response.text()) !== 'product_events_expired') throw error;
        cursor = undefined;
        response = await openStream('product/events', cursor, live);
      }
      await refresh();
      for await (const { id, data } of frames(response)) {
        if (live.aborted) return;
        if (dispatch('fact', data) !== id || (cursor && BigInt(id) <= BigInt(cursor))) {
          cursor = undefined;
          throw new Error('Invalid product event');
        }
        cursor = id;
        await refresh();
      }
    } finally {
      controller.abort();
    }
  }, dispatch);
}

async function revoke({ workspace, id }) {
  const response = await request(`product/workspaces/${workspace}/previews/${id}`, {
    method: 'DELETE', keepalive: true, signal: AbortSignal.timeout(10000),
  });
  if (!response.ok && response.status !== 404) throw new Error('Preview close failed');
}

function closePreview() {
  if (pendingPreview) pendingPreview.stale = true;
  if (!previewOwner) return;
  const owner = previewOwner;
  previewOwner = undefined;
  dialog.querySelector('iframe')?.remove();
  dialog.close();
  revoke(owner).then(() => dispatch('closed', ''), () => dispatch('preview-error', ''));
}

export async function preview(workspace) {
  pendingPreview = { workspace, stale: false };
  try {
    if (!validId(workspace) || workspace !== selected) throw new Error('Invalid workspace');
    const response = await request(`product/workspaces/${workspace}/previews`, {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ path: 'index.html' }), signal: AbortSignal.timeout(10000),
    });
    if (response.status === 401) return dispatch('login', '');
    if (!response.ok || !dispatch('created', await response.text())) throw new Error('Preview failed');
  } catch {
    dispatch('preview-error', '');
  } finally {
    pendingPreview = undefined;
  }
}

export function show_preview(workspace, id, entry, address) {
  // Only mount the exact local fixture on the separate API-issued origin.
  if (!validId(id) || workspace !== pendingPreview.workspace) {
    queueMicrotask(() => dispatch('preview-error', ''));
    return;
  }
  const url = URL.parse(address);
  if (pendingPreview.stale || selected !== workspace || entry !== 'index.html' || !url ||
      url.origin === location.origin || url.port === location.port || url.username || url.password ||
      !/^http:\/\/127\.0\.0\.1:\d+\/[0-9A-HJKMNP-TV-Z]{52}\/index\.html$/.test(address)) {
    revoke({ workspace, id }).then(() => dispatch('closed', ''), () => dispatch('preview-error', ''));
    return;
  }
  previewOwner = { workspace, id };
  const frame = document.createElement('iframe');
  frame.title = 'index.html';
  frame.sandbox = 'allow-scripts';
  frame.referrerPolicy = 'no-referrer';
  frame.src = address;
  dialog.append(frame);
  dialog.showModal();
}
