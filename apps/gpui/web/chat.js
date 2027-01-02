import { frames, openStream, read, recover, request, validId } from './client.js';

const panel = document.querySelector('#conversation');
const catalog = document.querySelector('#catalog');
const log = panel.querySelector('[role="log"]');
let current;
let dispatch;
let composing = false;
const unresolved = new Map();

export function installChat(callback, editor) {
  dispatch = callback;
  editor.addEventListener('compositionstart', () => { composing = true; });
  editor.addEventListener('compositionend', () => { composing = false; });
  for (const button of panel.querySelectorAll('button')) {
    button.onclick = () => dispatch(button.id, button.value);
    button.onfocus = () => dispatch('chat-focus', button.id);
  }
  window.addEventListener('pagehide', () => current?.controller.abort());
}

export function is_composing() { return composing; }
export function requested_workspace() { return new URLSearchParams(location.search).get('workspace') ?? ''; }
export function requested_session() { return new URLSearchParams(location.search).get('session') ?? ''; }

export function open_chat(workspace, session, title) {
  if (!validId(workspace) || !validId(session)) return;
  const chat = current = { session, controller: new AbortController(), base: `product/sessions/${session}` };
  history.replaceState(null, '', `?catalog&workspace=${workspace}&session=${session}`);
  catalog.hidden = true;
  panel.hidden = false;
  panel.querySelector('h1').textContent = title;
  document.querySelector('body > textarea').setAttribute('aria-label', '消息');
  queueMicrotask(() => sync(chat));
}

export function close_chat() {
  current?.controller.abort();
  current = undefined;
  composing = false;
  panel.hidden = true;
  catalog.hidden = false;
  log.replaceChildren();
  for (const node of panel.querySelectorAll('h1, p, pre')) node.textContent = '';
  document.querySelector('body > textarea').setAttribute('aria-label', '搜索会话标题');
  history.replaceState(null, '', '?catalog');
}

export function back_to_catalog() { queueMicrotask(() => dispatch('back', '')); }

export function show_chat(
  status,
  details,
  gateId,
  canStop,
  older,
  send,
  accept,
  revise,
  endDiscussion,
  reject,
  busy,
) {
  const text = (selector, value) => {
    const node = panel.querySelector(selector);
    if (node.textContent !== value) node.textContent = value;
  };
  text('[role="status"]', status);
  text('pre', details);
  text('#chat-accept', accept);
  panel.querySelector('#chat-accept').hidden = !accept;
  panel.querySelector('#chat-revise').hidden = !revise;
  panel.querySelector('#chat-end-discussion').hidden = !endDiscussion;
  panel.querySelector('#chat-reject').hidden = !reject;
  for (const key of ['accept', 'revise', 'end-discussion', 'reject']) {
    panel.querySelector(`#chat-${key}`).value = gateId;
  }
  panel.querySelector('#chat-stop').hidden = !canStop;
  panel.querySelector('#chat-older').hidden = !older;
  panel.querySelector('#chat-send').disabled = !send;
  panel.querySelector('#chat-back').disabled = busy;
}

export function show_rows(data, start) {
  // Preserve existing nodes (and the reader's position) during delta updates.
  const rows = JSON.parse(data);
  while (log.children.length > start + rows.length) log.lastChild.remove();
  rows.forEach(([role, content], index) => {
    const node = log.children[start + index] ?? document.createElement('p');
    if (!node.parentNode) log.append(node);
    if (node.getAttribute('aria-label') !== role) node.setAttribute('aria-label', role);
    if (node.textContent !== content) node.textContent = content;
  });
}

function notify(action, data = '') {
  return action === 'login' ? dispatch('login', '') : dispatch(`chat-${action}`, data);
}

function checked(action, data) {
  const result = notify(action, data);
  if (!result) throw new Error('Invalid conversation response');
  return result;
}

const transcript = chat => `${chat.base}/transcript?event_contract=4&limit_runs=8`;

export async function load_older(cursor) {
  const chat = current;
  const { signal } = chat.controller;
  try {
    const data = await read(`${transcript(chat)}&before_ordinal=${cursor}`, signal);
    if (!signal.aborted) checked('older-page', data);
  } catch (error) {
    if (!signal.aborted) notify(error.status === 401 ? 'login' : 'older-failed');
  }
}

// Track the selected session when a deferred message gets its run binding or
// another tab starts a turn. A directory refresh must not interrupt live SSE.
export function update_binding(job) {
  const chat = current;
  if (!chat || chat.binding === job) return;
  chat.binding = job;
  if (!chat.syncing && !chat.posting && job && chat.lastJob !== job) queueMicrotask(() => sync(chat));
}

async function sync(chat) {
  if (current !== chat || chat.syncing || chat.posting) return;
  chat.syncing = true;
  let settling = 0;
  const { signal } = chat.controller;
  try {
    await recover(signal, async () => {
      while (!signal.aborted) {
        const history = await read(transcript(chat), signal);
        if (signal.aborted) return;
        const snapshot = JSON.parse(checked('history', history));
        chat.lastJob = snapshot.job;
        if (!snapshot.live) {
          const unresolvedSend = chat.uncertain && chat.previousJob === snapshot.job;
          if (unresolvedSend || (chat.awaiting && !snapshot.claimed)) {
            if (++chat.awaiting > 16) {
              notify(unresolvedSend ? 'ready' : 'waiting');
              chat.uncertain = false;
              chat.awaiting = 0;
              return;
            }
            await new Promise(resolve => setTimeout(resolve, 250));
            continue;
          }
          chat.awaiting = 0;
          notify('ready');
          return;
        }
        chat.awaiting = 0;
        chat.uncertain = false;
        const job = snapshot.job;
        if (!validId(job)) throw new Error('Invalid binding');
        const state = await read(`jobs/${job}/state`, signal);
        if (signal.aborted) return;
        const cursor = checked('state', state);
        if (cursor === '0') {
          if (++settling > 10) throw new Error('Terminal state still unavailable');
          await new Promise(resolve => setTimeout(resolve, 100));
          continue;
        }
        const response = await openStream(`jobs/${job}/events`, cursor, signal);
        if (signal.aborted) return;
        checked('connected', '');
        let last = BigInt(cursor);
        for await (const { id, data } of frames(response)) {
          if (signal.aborted) return;
          if (BigInt(id) !== ++last) throw new Error('Sequence gap');
          const action = checked(`event-${id}`, data);
          if (action === 'chunk' && window.roveMeasurements) {
            window.roveMeasurements.chunks = (window.roveMeasurements.chunks ?? 0) + 1;
          }
          if (action === 'refresh' || action === 'state') break;
        }
      }
    }, notify);
  } finally {
    chat.syncing = false;
  }
}

export async function send_message(content) {
  const chat = current;
  const { signal } = chat.controller;
  const previous = unresolved.get(chat.session);
  const key = previous?.content === content ? previous.key : crypto.randomUUID();
  unresolved.set(chat.session, { key, content });
  chat.posting = true;
  chat.previousJob = chat.lastJob;
  chat.uncertain = false;
  try {
    const response = await request(`${chat.base}/messages`, {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ content, idempotency_key: key }), signal: AbortSignal.any([signal, AbortSignal.timeout(15000)]),
    });
    const data = await response.text();
    if (signal.aborted) return;
    if (response.status === 401) return notify('login');
    if (!response.ok) throw new Error('Submission failed');
    checked('accepted', data);
    unresolved.delete(chat.session);
    chat.awaiting = 1;
  } catch {
    if (!signal.aborted) {
      chat.awaiting = 1;
      chat.uncertain = true;
      notify('unknown');
    }
  } finally {
    chat.posting = false;
    if (!signal.aborted) sync(chat);
  }
}

export async function submit_action(job, route, id, action, mode = '', feedback = '') {
  const chat = current;
  const { signal } = chat.controller;
  if (!validId(job) || !['approvals', 'plan-approvals', 'cancel'].includes(route) || (route !== 'cancel' && !validId(id))) {
    queueMicrotask(() => { if (!signal.aborted) notify('unavailable'); });
    return;
  }
  const note = typeof feedback === 'string' ? feedback.trim() : '';
  let body;
  if (route === 'plan-approvals') {
    if (action === true || action === 'approve') {
      const chosen = typeof mode === 'string' && mode.trim() ? mode.trim() : 'ask';
      body = { action: 'approve', mode: chosen, ...(note ? { feedback: note } : {}) };
    } else if (action === 'revise' || action === 'end_discussion' || action === 'reject') {
      body = { action, ...(note ? { feedback: note } : {}) };
    } else {
      body = { action: 'reject', mode: 'reject', ...(note ? { feedback: note } : {}) };
    }
  } else if (route === 'approvals') {
    const decision = action === true || action === 'approve' ? 'approve' : 'reject';
    body = decision === 'reject' && note ? { decision, feedback: note } : { decision };
  }
  try {
    const response = await request(`jobs/${job}/${route}${id ? `/${id}` : ''}`, {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: route === 'cancel' ? undefined : JSON.stringify(body), signal: AbortSignal.any([signal, AbortSignal.timeout(10000)]),
    });
    if (signal.aborted) return;
    if (response.status === 401) return notify('login');
    await response.body?.cancel();
  } catch {
    // Keep the live stream. Re-read after a lost response without replaying the decision.
  }
  // Give the active SSE reader a chance to deliver the resolution and any fast reply.
  await new Promise(resolve => setTimeout(resolve, 750));
  if (signal.aborted || !notify('action-pending', id)) return;
  chat.controller.abort();
  current = { ...chat, controller: new AbortController(), syncing: false };
  sync(current);
}
