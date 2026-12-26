import { request, frames, openStream, validId } from './client.js';
import {
  browserAuthenticationAvailable,
  browserSessionBinding,
  clearBrowserSessionBinding,
  createBrowserSessionBinding,
  saveBrowserSessionBinding,
} from './browser-auth.js';

const login = document.querySelector('#login');
const stream = document.querySelector('#stream');
const status = document.querySelector('output');
const logout = document.querySelector('#logout');
let active;

function showLogin(message) {
  stream.hidden = true;
  login.hidden = false;
  status.textContent = message;
}

async function checkSession() {
  if (!browserSessionBinding()) return showLogin('请输入本机 API 令牌。');
  const response = await request('product/preferences');
  if (response.status === 401) {
    clearBrowserSessionBinding();
    return showLogin('请重新连接。');
  }
  if (!response.ok) throw new Error('REST');
  login.hidden = true;
  stream.hidden = false;
  status.textContent = 'REST 已连接';
}

login.onsubmit = async event => {
  event.preventDefault();
  const field = login.querySelector('input');
  const binding = createBrowserSessionBinding();
  const pending = request('auth/session', {
    method: 'POST', binding, headers: { Authorization: `Bearer ${field.value.trim()}` },
  });
  field.value = '';
  login.hidden = true;
  status.textContent = '正在连接…';
  try {
    if ((await pending).status !== 204) return showLogin('登录失败。');
    saveBrowserSessionBinding(binding);
    await checkSession();
  } catch {
    showLogin('连接失败，请重试。');
  }
};

async function firstCursor(job, after, signal) {
  const stream = frames(await openStream(`jobs/${job}/events`, after, signal));
  try {
    return (await stream.next()).value.id;
  } finally {
    await stream.return();
  }
}

document.querySelector('#open-job').onclick = () => {
  if (!stream.reportValidity()) return;
  location.href = `/?job=${encodeURIComponent(stream.querySelector('input').value)}`;
};

stream.onsubmit = async event => {
  event.preventDefault();
  const job = stream.querySelector('input').value;
  if (active || !validId(job)) return;
  active = new AbortController();
  const signal = AbortSignal.any([active.signal, AbortSignal.timeout(15000)]);
  stream.querySelector('button').disabled = true;
  status.textContent = '正在验证事件续传…';
  try {
    const first = await firstCursor(job, undefined, signal);
    const next = await firstCursor(job, first, signal);
    if (BigInt(next) !== BigInt(first) + 1n) throw new Error('Sequence gap');
    status.textContent = `SSE 续传成功 · ${first} → ${next}`;
  } catch {
    if (!active.signal.aborted) status.textContent = '续传失败，请检查连接和任务历史。';
  } finally {
    stream.querySelector('button').disabled = false;
    active = undefined;
  }
};

logout.onclick = async () => {
  active?.abort();
  logout.disabled = true;
  stream.hidden = true;
  status.textContent = '正在退出…';
  try {
    const response = await request('auth/session', { method: 'DELETE' });
    if (!response.ok && response.status !== 401) throw new Error('Revoke');
    clearBrowserSessionBinding();
    stream.reset();
    showLogin('已退出登录');
  } catch {
    stream.hidden = false;
    status.textContent = '退出失败，请重试。';
  } finally {
    logout.disabled = false;
  }
};

if (browserAuthenticationAvailable()) {
  checkSession().catch(() => showLogin('连接失败，请重试。'));
} else {
  status.textContent = '请通过本机地址或 HTTPS 打开。';
}
