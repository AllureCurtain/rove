import { request, frames, openStream, read, recover, validId } from './client.js';

const panel = document.getElementById('job');
const decisions = document.getElementById('decisions');
const status = document.getElementById('result');
const details = document.getElementById('details');
let job;
let dispatch;
let stream;

export function requestedJob() {
  return new URLSearchParams(location.search).get('job') ?? undefined;
}

export function connect(id, callback) {
  job = id;
  dispatch = callback;
  const editor = document.querySelector('body > textarea');
  editor.tabIndex = -1;
  editor.blur();
  editor.setAttribute('aria-hidden', 'true');
  editor.addEventListener('focus', () => editor.blur());
  for (const button of decisions.querySelectorAll('button')) {
    button.onfocus = () => dispatch(`focus-${button.id}`, '');
    button.onclick = () => dispatch(button.id, '');
  }
  panel.hidden = false;
  queueMicrotask(sync);
}

export function display(message, description, pending) {
  if (status.textContent !== message) status.textContent = message;
  if (details.textContent !== description) details.textContent = description;
  decisions.hidden = !pending;
}

// Read current authority before exposing a decision. Resume from that snapshot
// and reconcile again at an approval or terminal boundary, even after refresh.
function sync() {
  stream?.abort();
  stream = new AbortController();
  const { signal } = stream;
  if (!validId(job)) return dispatch('unavailable', '');
  return recover(signal, async () => {
    const body = await read(`jobs/${job}/state`, signal);
    if (signal.aborted) return;
    const cursor = dispatch('state', body);
    if (!cursor) return;
    let last = BigInt(cursor);
    const response = await openStream(`jobs/${job}/events`, cursor, signal);
    if (signal.aborted) return;
    dispatch('connected', '');
    for await (const { id, data } of frames(response)) {
      if (signal.aborted) return;
      if (BigInt(id) !== last + 1n) throw new Error('Gap');
      last++;
      const action = dispatch('event', data);
      if (action === 'sync') {
        queueMicrotask(() => { if (!signal.aborted) sync(); });
        return;
      }
      if (!action) throw new Error('Invalid event');
    }
  }, dispatch);
}

export async function submit(call, decision) {
  stream.abort();
  if (!validId(job) || !validId(call)) return dispatch('unavailable', '');
  try {
    const response = await request(`jobs/${job}/approvals/${call}`, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ decision }),
      signal: AbortSignal.timeout(10000),
    });
    await response.body?.cancel();
  } catch {
    // A lost response may follow a committed decision. Only the read can be retried.
  }
  await sync();
}
