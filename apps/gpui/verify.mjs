import assert from 'node:assert/strict';
import { existsSync, mkdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { chromium } from '../web/node_modules/@playwright/test/index.mjs';
import { scrollHistory } from './scroll.mjs';
import { verifyCatalog } from './catalog-check.mjs';
import { createFakeJob, withApi } from './fixture.mjs';

const chrome = process.argv.includes('--chrome');

async function verifyApprovals(page, url, root, token) {
  const errors = [];
  page.on('pageerror', error => errors.push(error.name));
  for (const decision of ['approve', 'reject', 'cancel']) {
    const path = decision === 'approve' ? 'gpui-approve.txt' : 'gpui-reject.txt';
    const target = join(root, 'workspace', path);
    const response = await fetch(`${url}/api/jobs`, {
      method: 'POST', redirect: 'error',
      headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body: JSON.stringify({
        model: 'fake-raw', approval: 'ask', max_steps: 1,
        message: JSON.stringify({ tool: 'write_file', args: { path, content: 'Rove GPUI' } }),
      }),
    });
    assert(response.ok);
    const { job_id: job } = await response.json();
    let posts = 0;
    let resumed = false;
    const observe = request => {
      const path = new URL(request.url()).pathname;
      if (request.method() === 'POST' && path.startsWith(`/api/jobs/${job}/approvals/`)) posts++;
      if (path === `/api/jobs/${job}/events` && Number(request.headers()['last-event-id']) > 0) resumed = true;
    };
    page.on('request', observe);
    await page.locator('#stream input').fill(job);
    await page.getByRole('button', { name: '查看 GPUI 审批样例' }).click();
    const status = page.locator('#result');
    await status.filter({ hasText: '等待审批' }).waitFor({ state: 'attached' });
    if (decision === 'cancel') {
      // Inject one truncated stream and a gap before returning to live Axum SSE.
      let attempts = 0;
      const route = `**/api/jobs/${job}/events`;
      await page.route(route, async request => {
        attempts++;
        if (attempts > 2) return request.continue();
        const seq = Number(request.request().headers()['last-event-id']) + 2;
        const body = attempts === 1 ? ': keep-alive\n\n' : `id: ${seq}\ndata: {"type":"llm_chunk","delta":"gap"}\n\n`;
        await request.fulfill({ contentType: 'text/event-stream', body });
      });
      await page.reload();
      await status.filter({ hasText: '连接已中断' }).waitFor({ state: 'attached' });
      assert.equal(await page.getByRole('button').count(), 0);
      await status.filter({ hasText: '等待审批' }).waitFor({ state: 'attached' });
      assert.equal(attempts, 3);
      await page.unroute(route);
    } else {
      await page.reload();
    }
    await status.filter({ hasText: '等待审批' }).waitFor({ state: 'attached' });
    assert((await page.locator('#details').textContent()).includes(path));
    assert(!existsSync(target));
    assert.equal(posts, 0);
    if (decision === 'cancel') {
      const cancelled = await fetch(`${url}/api/jobs/${job}/cancel`, {
        method: 'POST', redirect: 'error', headers: { authorization: `Bearer ${token}` },
      });
      assert(cancelled.ok);
      await status.filter({ hasText: '任务已取消' }).waitFor({ state: 'attached' });
      assert.equal(await page.getByRole('button').count(), 0);
      assert(!existsSync(target));
      assert.equal(posts, 0);
      assert(resumed);
      page.off('request', observe);
      await page.goto(`${url}/transport.html`);
      await page.getByText('REST 已连接').waitFor();
      continue;
    }
    if (decision === 'approve') {
      // Commit the actual request, then drop the response before it reaches JS.
      let committed = false;
      await page.route(`**/api/jobs/${job}/approvals/*`, async route => {
        committed = (await route.fetch({ maxRetries: 0 })).ok();
        await route.abort('failed');
      }, { times: 1 });
      await page.screenshot({ path: `outputs/approval-${chrome ? 'WebGPU' : 'WebGL2'}.png` });
      await page.getByRole('button', { name: '允许一次' }).evaluate(button => {
        button.click();
        button.click();
      });
      await status.filter({ hasText: '文件已写入，任务已完成' }).waitFor({ state: 'attached' });
      assert(committed);
    } else {
      await page.mouse.click(697, 460);
    }
    const result = decision === 'approve' ? '文件已写入，任务已完成' : '写入被拒绝，任务已结束';
    await status.filter({ hasText: result }).waitFor({ state: 'attached' });
    assert(resumed);
    await page.reload();
    await status.filter({ hasText: result }).waitFor({ state: 'attached' });
    assert.equal(await page.getByRole('button').count(), 0);
    assert.equal(posts, 1);
    if (decision === 'approve') assert.equal(readFileSync(target, 'utf8'), 'Rove GPUI');
    else assert(!existsSync(target));
    page.off('request', observe);
    await page.goto(`${url}/transport.html`);
    await page.getByText('REST 已连接').waitFor();
  }
  assert.deepEqual(errors, []);
  console.log('PASS GPUI approvals, EOF and gap recovery, reloads, lost POST response, single approval, pointer rejection, external cancellation, filesystem results');
}

async function verifyTransport(page, url, root, restart) {
  await page.goto(`${url}/transport.html`);
  const token = readFileSync(join(root, 'data/api-token'), 'utf8').trim();
  const input = page.locator('#login input');
  await input.fill(token);
  await page.getByRole('button', { name: '连接', exact: true }).click();
  await page.getByText('REST 已连接').waitFor();
  assert.equal(await input.inputValue(), '');
  assert((await page.context().cookies()).some(cookie => cookie.httpOnly && cookie.path === '/api'));
  const other = await page.context().newPage();
  await other.goto(`${url}/transport.html`);
  await other.locator('#login input').waitFor();
  assert.equal(await other.evaluate(async () => (await fetch('/api/product/preferences')).status), 401);
  await other.close();
  await page.reload();
  await page.getByText('REST 已连接').waitFor();
  const job = await createFakeJob(url, token);
  await page.locator('#stream input').fill(job);
  await page.getByText('验证事件续传').click();
  await page.getByText(/SSE 续传成功/).waitFor();
  await verifyApprovals(page, url, root, token);
  await verifyCatalog(page, url, root, token, chrome ? 'WebGPU' : 'WebGL2');
  const connect = async () => {
    await page.goto(`${url}/transport.html`);
    await input.fill(token);
    await page.getByRole('button', { name: '连接', exact: true }).click();
    await page.getByText('REST 已连接').waitFor();
  };
  const logout = async () => {
    await page.getByText('退出登录').click();
    await page.getByText('已退出登录').waitFor();
  };
  const cookieCount = async () => (await page.context().cookies()).filter(cookie => cookie.path === '/api').length;
  await logout();
  assert.equal(await cookieCount(), 0);
  console.log('PASS login, refresh, HttpOnly cookie, tab binding, authenticated REST, Job SSE resume, logout');
  await connect();
  for (const scenario of ['revoke', 'restart']) {
    await page.getByRole('link', { name: '查看工作区与会话' }).click();
    await page.getByRole('button', { name: 'Rove 示例' }).waitFor({ state: 'attached' });
    if (scenario === 'revoke') {
      const result = await page.evaluate(async () => {
        const { request } = await import('./client.js');
        return (await request('auth/session', { method: 'DELETE' })).status;
      });
      assert.equal(result, 204);
    } else {
      await restart();
    }
    await page.getByText(/登录已失效/).waitFor({ state: 'attached' });
    assert.equal(await page.locator('#catalog nav button, #catalog li').count(), 0);
    await connect();
    console.log(`PASS ${scenario}, stream closure, cleared directory and fresh login`);
  }
  // Each login has its own cookie. Restart invalidated the previous one server-side.
  const beforeLogout = await cookieCount();
  await logout();
  assert.equal(await cookieCount(), beforeLogout - 1);

  await page.addInitScript(() => {
    Object.defineProperty(window, 'sessionStorage', { get() { throw new DOMException('Storage disabled'); } });
  });
  await page.reload();
  await input.fill(token);
  await page.getByRole('button', { name: '连接', exact: true }).click();
  await page.getByText('REST 已连接').waitFor();
  await page.reload();
  await input.waitFor();
  console.log('PASS page-only login with sessionStorage disabled, login required on reload');
}

async function verifyUi(page, url) {
  const errors = [];
  let backend;
  page.on('pageerror', () => errors.push('browser error'));
  page.on('console', message => {
    const match = /initialized successfully with (\w+)/.exec(message.text());
    if (match) backend = match[1];
  });
  await page.addInitScript(() => { window.roveMeasurements = {}; });
  await page.goto(url);
  await page.waitForSelector('body[data-ready]');
  console.log('Backend', backend);
  assert.equal(backend, chrome ? 'BrowserWebGpu' : 'Gl');
  const session = await page.context().newCDPSession(page);
  await page.mouse.click(135, 765);
  await page.keyboard.type('Rove ');
  await session.send('Input.imeSetComposition', { text: 'zhong', selectionStart: 5, selectionEnd: 5 });
  await session.send('Input.insertText', { text: '中文草稿' });
  await page.mouse.click(1235, 28);
  await page.waitForFunction(() => window.roveMeasurements.rows > 800);
  const initial = await page.evaluate(() => window.roveMeasurements);
  assert.equal(initial.rows, initial.end);
  assert(initial.mixedDraft);
  await page.mouse.move(550, 450);
  await page.mouse.wheel(0, -700);
  await page.waitForFunction(() => {
    const { end, rows } = window.roveMeasurements;
    return end < rows - 10;
  });
  const reading = await page.evaluate(() => window.roveMeasurements);
  await page.waitForFunction(rows => window.roveMeasurements.rows > rows + 512, reading.rows);
  const updated = await page.evaluate(() => window.roveMeasurements);
  console.log('Reading positions', reading, updated);
  assert.equal(updated.end, reading.end);
  assert.equal(updated.chars, 9);
  assert(updated.mixedDraft);
  await page.setViewportSize({ width: 1280, height: 720 });
  await page.waitForFunction(rows => window.roveMeasurements.rows > rows + 128, updated.rows);
  assert.equal((await page.evaluate(() => window.roveMeasurements)).first, reading.first);
  await page.setViewportSize({ width: 1280, height: 800 });
  mkdirSync('outputs', { recursive: true });
  await page.screenshot({ path: `outputs/gpui-${backend}-reading.png` });
  await page.mouse.click(1160, 28);
  await page.waitForFunction(() => window.roveMeasurements.rows === window.roveMeasurements.end);
  await page.waitForFunction(() => window.roveMeasurements.rows === 20000, null, { timeout: 30000 });
  const last = await page.evaluate(() => window.roveMeasurements);
  assert.equal(last.end, 20000);
  assert(last.mixedDraft);
  await page.screenshot({ path: `outputs/gpui-${backend}-latest.png` });
  await page.mouse.click(1235, 28);
  await page.waitForFunction(() => window.roveMeasurements.rows < 20000 && window.roveMeasurements.rows > 160);
  await page.mouse.click(1235, 28);
  const paused = await page.evaluate(async () => {
    const next = () => new Promise(resolve => requestAnimationFrame(resolve));
    await next();
    await next();
    const rows = window.roveMeasurements.rows;
    for (let i = 0; i < 8; i++) await next();
    return { rows, after: window.roveMeasurements.rows };
  });
  assert.equal(paused.after, paused.rows);
  await page.mouse.click(1235, 28);
  await page.waitForFunction(rows => window.roveMeasurements.rows > rows && window.roveMeasurements.mixedDraft, paused.rows);
  console.log('PASS initial follow, IME commit, reading, resize, refollow, 20000 rows, restart, pause and resume');
  assert.deepEqual(errors, []);
}

async function verifyRich(page, url) {
  const errors = [];
  page.on('pageerror', error => errors.push(error.name));
  await page.goto(`${url}/?rich`);
  await page.waitForFunction(() => document.body.dataset.ready && window.roveMeasurements.tail);
  const state = () => page.evaluate(() => window.roveMeasurements);
  const initial = await state();
  assert.equal(initial.steps, 0);
  assert(initial.first > 0 && initial.first < 280);
  const gesture = await scrollHistory(page, true);
  console.log('PASS cross-turn scrolling', JSON.stringify(gesture));
  const session = await page.context().newCDPSession(page);
  const tree = async () => (await session.send('Accessibility.getFullAXTree')).nodes.filter(node => !node.ignored);
  const nodes = await tree();
  for (const [role, name] of [['region', '对话记录'], ['button', '回放'], ['button', '回到最新'], ['textbox', '输入草稿']]) {
    assert(nodes.some(node => node.role.value === role && node.name?.value === name), `Missing ${role} ${name}`);
  }
  assert(nodes.some(node => node.name?.value.includes('R01-1')));
  assert(nodes.some(node => node.name?.value.includes('R40-6')));
  const focus = () => page.evaluate(() => document.activeElement.id || document.activeElement.tagName);
  await page.keyboard.press('Shift+Tab');
  assert.equal(await focus(), 'playback');
  await page.keyboard.press('Shift+Tab');
  assert.equal(await focus(), 'latest');
  await page.keyboard.press('Enter');
  await page.waitForFunction(() => window.roveMeasurements.tail);
  await page.keyboard.press('Tab');
  assert.equal(await focus(), 'playback');
  await page.keyboard.press('Space');
  await page.getByRole('button', { name: '暂停' }).waitFor({ state: 'attached' });
  await page.keyboard.press('Tab');
  assert.equal(await focus(), 'TEXTAREA');
  await page.waitForFunction(() => window.roveMeasurements.parsed >= 4 && window.roveMeasurements.tail);
  await page.keyboard.type('Rove ');
  await session.send('Input.imeSetComposition', { text: 'zhong', selectionStart: 5, selectionEnd: 5 });
  await session.send('Input.insertText', { text: '中文草稿' });
  await page.waitForFunction(() => window.roveMeasurements.mixedDraft);
  await page.mouse.move(550, 450);
  await page.mouse.wheel(0, -900);
  await page.waitForFunction(() => !window.roveMeasurements.tail);
  const reading = await state();
  const assertAnchor = async () => {
    const current = await state();
    assert.equal(current.first, reading.first);
    assert.equal(current.offset, reading.offset);
    assert(current.mixedDraft && !current.tail);
  };
  await page.waitForFunction(n => window.roveMeasurements.steps >= n, reading.steps + 18);
  await assertAnchor();
  await page.setViewportSize({ width: 900, height: 720 });
  await page.waitForFunction(n => window.roveMeasurements.steps >= n, reading.steps + 32);
  await assertAnchor();
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.waitForFunction(n => window.roveMeasurements.steps >= n, reading.steps + 46);
  await assertAnchor();
  const after = await state();
  await page.mouse.click(1160, 28);
  await page.waitForFunction(() => window.roveMeasurements.tail && window.roveMeasurements.steps < 240);
  await page.waitForFunction(() => window.roveMeasurements.parsed === 60 && window.roveMeasurements.tail);
  const last = await state();
  assert(last.mixedDraft && last.steps === 240);
  await page.getByRole('status').filter({ hasText: '回放完成' }).waitFor({ state: 'attached' });
  const finished = await tree();
  assert(finished.some(node => node.name?.value.includes('live-060')));
  assert(finished.some(node => node.role.value === 'button' && node.name?.value === '重新回放'));
  await page.screenshot({ path: `outputs/rich-${chrome ? 'WebGPU' : 'WebGL2'}.png` });
  await page.mouse.click(1235, 28);
  await page.waitForFunction(() => window.roveMeasurements.parsed > 1 && window.roveMeasurements.parsed < 60);
  await page.mouse.click(1235, 28);
  const paused = await page.evaluate(async () => {
    const next = () => new Promise(resolve => requestAnimationFrame(resolve));
    await next();
    await next();
    const steps = window.roveMeasurements.steps;
    for (let i = 0; i < 8; i++) await next();
    return { steps, after: window.roveMeasurements.steps };
  });
  assert.equal(paused.steps, paused.after);
  assert.equal(await page.getByRole('region', { name: '对话记录' }).getByText(/live-060/).count(), 0);
  await page.getByRole('button', { name: '继续' }).waitFor({ state: 'attached' });
  console.log('PASS accessibility tree, history, Tab, Shift+Tab, Enter, Space, playback labels and reset');
  await page.mouse.click(1235, 28);
  await page.waitForFunction(n => window.roveMeasurements.steps > n && window.roveMeasurements.mixedDraft, paused.steps);
  assert.deepEqual(errors, []);
  console.log('PASS 40 turns, Markdown, IME, anchor, resize, refollow, restart, pause, resume', JSON.stringify({ reading, after, last }));
}

await withApi('target/gpui-web', async (url, root, restart) => {
  const browser = await chromium.launch(chrome
    ? { channel: 'chrome', args: ['--enable-gpu'] }
    : { args: ['--enable-unsafe-swiftshader'] });
  try {
    console.log('Browser', browser.version());
    const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
    const page = await context.newPage();
    page.setDefaultTimeout(15000);
    await verifyUi(page, url);
    await verifyRich(page, url);
    await verifyTransport(page, url, root, restart);
  } finally {
    await browser.close();
  }
  if (!chrome) {
    const disabled = await chromium.launch({ args: ['--disable-gpu', '--disable-software-rasterizer'] });
    try {
      const page = await disabled.newPage();
      await page.goto(url);
      await page.getByRole('status').filter({ hasText: 'GPUI 启动失败' }).waitFor({ timeout: 10000 });
      assert.equal(await page.locator('body[data-ready]').count(), 0);
      console.log('PASS startup error without a graphics adapter');
    } finally {
      await disabled.close();
    }
  }
});
