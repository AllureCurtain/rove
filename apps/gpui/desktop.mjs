// macOS Tauri baseline. Instrument a temporary copy of the production bundle.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { join, resolve } from 'node:path';
import { chromium } from '../web/node_modules/@playwright/test/index.mjs';
import { withApi } from './fixture.mjs';
import { restoreReact } from './react-fixture.mjs';

const rich = process.argv.includes('--rich');

async function snapshot(url) {
  const browser = await chromium.launch({ channel: 'chrome' });
  try {
    const page = await browser.newPage();
    const path = await restoreReact(page, rich);
    const replies = {};
    const pending = [];
    page.on('response', response => {
      const { pathname } = new URL(response.url());
      if (pathname.startsWith('/api/product/') && response.ok() && response.request().method() === 'GET') {
        pending.push(response.json().then(body => { replies[pathname.slice(4)] = body; }));
      }
    });
    await page.goto(url + path);
    const marker = rich ? 'R40-6' : 'restored answer line 160';
    await page.getByTestId('conversation-log').getByText(marker).first().waitFor();
    await Promise.all(pending);
    return { replies, path, marker };
  } finally {
    await browser.close();
  }
}

function probe({ replies, path, marker }, receiver) {
  const post = window.fetch.bind(window);
  const send = data => post(receiver, { method: 'POST', mode: 'no-cors', body: JSON.stringify(data) });
  history.replaceState(null, '', path);
  window.fetch = async (input) => {
    const url = new URL(input instanceof Request ? input.url : input, location.href);
    const body = replies[url.pathname.replace(/^\/api\//, '/')];
    return body ? Response.json(body) : new Response(null, { status: 404 });
  };
  async function run() {
    const next = () => new Promise(resolve => requestAnimationFrame(resolve));
    while (performance.now() < 10000) {
      await next();
      const log = document.querySelector('[data-testid="conversation-log"]');
      const input = document.querySelector('.chat-composer__row textarea:enabled');
      if (!input || !log?.textContent.includes(marker)) continue;
      const ready = Math.round(performance.now());
      input.focus();
      const times = [];
      for (let i = 0; i < 120; i++) {
        const start = performance.now();
        document.execCommand('insertText', false, 'a');
        await next();
        times.push(performance.now() - start);
      }
      times.sort((a, b) => a - b);
      send([ready, innerWidth, innerHeight, devicePixelRatio, input.value.length, times[59], times[113]]);
      return;
    }
    send([]);
  }
  run().catch(() => send([]));
}

const fixture = await withApi('apps/web/web-dist', snapshot);
const temp = mkdtempSync(join('/private/tmp', 'rove-tauri-baseline-'));
const dist = join(temp, 'dist');
const server = createServer();
server.listen(0, '127.0.0.1');
await once(server, 'listening');
try {
  const receiver = `http://127.0.0.1:${server.address().port}/metrics`;
  cpSync('apps/web/desktop-dist', dist, { recursive: true });
  const index = join(dist, 'index.html');
  writeFileSync(join(dist, 'probe.js'), `(${probe})(${JSON.stringify(fixture)}, '${receiver}');`);
  writeFileSync(index, readFileSync(index, 'utf8').replace('<head>', '<head><script src="/probe.js"></script>'));
  const target = resolve('target/gpui-tauri');
  execFileSync('cargo', ['build', '--release', '--locked', '--target-dir', target,
    '-p', 'rove-desktop', '--features', 'tauri/custom-protocol'], {
    env: { ...process.env, TAURI_CONFIG: JSON.stringify({ build: { frontendDist: dist } }) }, stdio: 'inherit',
  });
  for (let i = 0; i < 3; i++) {
    const root = join(temp, String(i));
    mkdirSync(join(root, 'config'), { recursive: true });
    // Account for the macOS title bar. Report the actual WebKit viewport below.
    writeFileSync(join(root, 'config/window-state.json'), JSON.stringify({ width: 1280, height: 832, x: 40, y: 40 }));
    const result = once(server, 'request', { signal: AbortSignal.timeout(20000) });
    const start = performance.now();
    const workspace = join(root, 'workspace');
    mkdirSync(workspace);
    const app = spawn(join(target, 'release/rove-desktop'), [], {
      cwd: workspace, stdio: 'ignore', env: {
        PATH: process.env.PATH, HOME: process.env.HOME, TMPDIR: '/private/tmp', ROVE_MODEL: 'fake', ROVE_PROVIDER: 'fake',
        ROVE_DESKTOP_ROOT: root, ROVE_CONFIG_ROOT: join(root, 'config'), ROVE_PROJECT_TRUST_STORE: join(root, 'trust.sqlite'),
      },
    });
    const closed = once(app, 'close');
    try {
      const [request, response] = await Promise.race([
        result, closed.then(() => { throw new Error('Desktop exited before measurement'); }),
      ]);
      const totalMs = Math.round(performance.now() - start);
      let body = '';
      assert.equal(request.url, '/metrics');
      assert.equal(request.method, 'POST');
      for await (const chunk of request) {
        assert(body.length + chunk.length < 512);
        body += chunk;
      }
      response.writeHead(204).end();
      const numbers = JSON.parse(body);
      assert(Array.isArray(numbers) && numbers.every(Number.isFinite) && numbers.length === 7);
      const [readyMs, width, height, scale, chars, p50, p95] = numbers;
      assert.equal(chars, 120);
      console.log(JSON.stringify({ fixture: rich ? 'rich' : 'lines', readyMs, totalMs, width, height, scale, chars, p50, p95 }));
    } finally {
      app.kill();
      await closed;
    }
  }
} finally {
  server.close();
  rmSync(temp, { recursive: true, force: true });
}
