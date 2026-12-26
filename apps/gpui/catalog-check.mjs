import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

export async function verifyCatalog(page, url, root, token, backend) {
  const errors = [];
  page.on('pageerror', error => errors.push(error.name));
  const create = async (path, body) => {
    const response = await fetch(`${url}/api/product/${path}`, {
      method: 'POST', redirect: 'error',
      headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body: JSON.stringify(body),
    });
    assert.equal(response.status, 201);
    return response.json();
  };
  const folder = join(root, 'workspace');
  writeFileSync(join(folder, 'index.html'), '<!doctype html><meta charset="utf-8"><h1>分页检查</h1>');
  for (let i = 1; i <= 48; i++) {
    const project = join(root, `project-${i}`);
    mkdirSync(project);
    await create('workspaces', { root: project, kind: 'folder', display_name: `项目 ${i}` });
  }
  const workspace = await create('workspaces', { root: folder, kind: 'folder', display_name: 'Rove 示例' });
  const add = title => create('sessions', { workspace_id: workspace.id, title });
  await add('第一页边界');
  for (let i = 1; i <= 300; i++) await add(`检查第 ${i} 页`);
  const second = join(root, 'second');
  mkdirSync(second);
  await create('workspaces', { root: second, kind: 'folder', display_name: '空工作区' });
  const select = name => page.getByRole('button', { name }).evaluate(button => button.click());
  const count = n => page.waitForFunction(n => document.querySelectorAll('#catalog li').length === n, n);
  // Deliver one directory frame, then close the connection. The API will
  // reject the future sequence on reconnect and require a cursorless stream.
  const cursors = [];
  await page.route('**/api/product/events', async route => {
    cursors.push(route.request().headers()['last-event-id']);
    if (cursors.length > 1) return route.continue();
    const data = JSON.stringify({ v: 1, type: 'session.created', seq: 999999, created_at: '2026-12-15T00:00:00Z' });
    await route.fulfill({ contentType: 'text/event-stream', body: `id: 999999\nevent: session.created\ndata: ${data}\n\n` });
  });
  const expired = page.waitForResponse(res => res.url().endsWith('/api/product/events') && res.status() === 409);
  const live = page.waitForResponse(res => cursors.length >= 3 && res.url().endsWith('/api/product/events') && res.ok());
  await page.addInitScript(() => { window.roveMeasurements = {}; });
  await page.getByRole('link', { name: '查看工作区与会话' }).click();
  await expired;
  await live;
  assert.deepEqual(cursors, [undefined, '999999', undefined]);
  await select('Rove 示例');
  assert.equal(await page.locator('#catalog nav button').count(), 50);
  await count(301);
  await page.getByText('第一页边界', { exact: false }).waitFor({ state: 'attached' });
  await select('空工作区');
  await page.getByText('暂无会话').waitFor({ state: 'attached' });
  await count(0);
  await select('Rove 示例');
  await count(301);
  await add('复核越界请求');
  await count(302);
  await page.mouse.move(540, 440);
  await page.mouse.wheel(0, 960);
  await page.waitForFunction(() => window.roveMeasurements.first >= 10);
  await page.mouse.click(398, 80);
  await page.waitForFunction(() => document.activeElement.tagName === "TEXTAREA");
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const ime = await page.context().newCDPSession(page);
  await ime.send('Input.imeSetComposition', { text: 'di', selectionStart: 2, selectionEnd: 2 });
  await ime.send('Input.insertText', { text: '第一页边界' });
  await ime.detach();
  await count(1);
  await page.getByText('第一页边界', { exact: false }).waitFor({ state: 'attached' });
  for (let i = 0; i < 5; i++) await page.keyboard.press('Backspace');
  await count(302);
  await page.waitForFunction(() => window.roveMeasurements.first === 0);
  await page.screenshot({ path: `outputs/catalog-${backend}.png` });
  console.log('PASS product 409 reset, cursorless resubscribe, 50 workspaces, 302 sessions, switching, scrolling, search, live refresh');
  await select('预览 index.html');
  const frame = page.locator('dialog iframe');
  await frame.contentFrame().getByRole('heading', { name: '分页检查' }).waitFor();
  assert.equal(await frame.getAttribute('sandbox'), 'allow-scripts');
  const address = await frame.getAttribute('src');
  assert(new URL(address).origin !== url);
  const closed = page.waitForResponse(res => res.request().method() === 'DELETE' && res.status() === 204);
  await page.getByRole('button', { name: '关闭预览' }).click();
  await closed;
  assert.equal(await frame.count(), 0);
  assert.equal((await fetch(address, { redirect: 'error' })).status, 404);
  console.log('PASS isolated preview, close and revoke');
  await verifyChat(page, backend);
  assert.deepEqual(errors, []);
  await page.goto(`${url}/transport.html`);
  await page.getByText('REST 已连接').waitFor();
}

async function verifyChat(page, backend) {
  const status = text => page.locator('#conversation [role=status]').filter({ hasText: text }).waitFor({ state: 'attached' });
  const click = name => page.getByRole('button', { name }).evaluate(button => button.click());
  const rows = page.locator('#conversation [role=log] p');
  const editor = async () => {
    await page.mouse.click(445, 692);
    await page.waitForFunction(() => document.activeElement.getAttribute('aria-label') === '消息');
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  };
  let posts = 0;
  page.on('request', req => { if (req.method() === 'POST' && req.url().endsWith('/messages')) posts++; });
  await page.mouse.click(455, 133);
  await status('还没有消息');
  const title = await page.locator('#conversation h1').textContent();
  await editor();
  const ime = await page.context().newCDPSession(page);
  await ime.send('Input.imeSetComposition', { text: 'ni', selectionStart: 2, selectionEnd: 2 });
  await page.keyboard.press('Enter');
  assert.equal(posts, 0);
  await ime.send('Input.insertText', { text: '整理今天的笔记' });
  await ime.detach();
  await page.keyboard.press('Enter');
  await status('等待审批');
  assert.equal(posts, 1);
  await page.reload();
  await status('等待审批');
  assert.equal(await rows.first().textContent(), '整理今天的笔记');
  await page.screenshot({ path: `outputs/chat-plan-${backend}.png` });
  await click('按需询问并执行');
  await status('已完成');
  assert.deepEqual(await rows.allTextContents(), ['整理今天的笔记', 'fake response: 整理今天的笔记']);
  assert(await page.evaluate(() => window.roveMeasurements.chunks > 0));
  await editor();
  await page.keyboard.insertText('列出接下来要做的事');
  await page.locator('#chat-send:enabled').waitFor({ state: 'attached' });
  await click('发送');
  await status('等待审批');
  await click('按需询问并执行');
  await status('已完成');
  assert.equal(posts, 2);
  await page.reload();
  await status('已完成');
  assert.equal(await rows.count(), 4);
  assert.equal(await rows.last().textContent(), 'fake response: 列出接下来要做的事');
  await page.screenshot({ path: `outputs/chat-${backend}.png` });
  // Ask the real projector for a one-turn page to exercise its older cursor.
  const transcript = '**/api/product/sessions/*/transcript?*';
  await page.route(transcript, route => {
    const url = new URL(route.request().url());
    url.searchParams.set('limit_runs', '1');
    return route.continue({ url: url.href });
  });
  await page.reload();
  await status('已完成');
  assert.equal(await rows.count(), 2);
  await click('加载更早记录');
  await rows.nth(3).waitFor({ state: 'attached' });
  assert.equal(await rows.first().textContent(), '整理今天的笔记');
  await page.unroute(transcript);
  await editor();
  await page.keyboard.insertText('下次再发');
  await page.locator('#chat-send:enabled').waitFor({ state: 'attached' });
  await click('返回会话');
  await click('第一页边界');
  await status('还没有消息');
  assert.equal(await rows.count(), 0);
  await click('返回会话');
  await click(title);
  await status('已完成');
  assert.equal(await rows.count(), 4);
  await page.locator('#chat-send:enabled').waitFor({ state: 'attached' });
  console.log('PASS GPUI chat, IME, plan approval, live deltas, two turns, reload, older history, session and draft isolation');
  // A committed POST with a lost response must not trigger a second send.
  let committed = false;
  await page.route('**/api/product/sessions/*/messages', async route => {
    committed = (await route.fetch({ maxRetries: 0 })).ok();
    await route.abort('failed');
  }, { times: 1 });
  await page.route('**/api/jobs/*/events', route => route.fulfill({
    contentType: 'text/event-stream', body: ': interrupted\n\n',
  }), { times: 1 });
  await click('发送');
  await status('连接中断');
  await status('等待审批');
  assert(committed);
  assert.equal(await rows.last().textContent(), '下次再发');
  const stopped = page.waitForResponse(res => res.url().endsWith('/cancel') && res.ok());
  await click('停止');
  await stopped;
  await status(/计划未获批准|已停止/);
  assert.equal(posts, 3);
  await page.reload();
  await status(/计划未获批准|已停止/);
  assert.equal((await rows.allTextContents()).filter(text => text === '下次再发').length, 1);
  assert.equal(posts, 3);
  console.log('PASS lost message response, EOF recovery, stop, persisted terminal result, single submission');
  const body = await page.evaluate(async () => {
    const { request } = await import('./client.js');
    const id = new URLSearchParams(location.search).get('session');
    const response = await request(`product/sessions/${id}/transcript?event_contract=4&limit_runs=8`);
    return response.json();
  });
  await page.route(transcript, async route => {
    body.status = 'partial';
    body.partial_reasons = [{ code: 'runtime_state_unavailable' }];
    body.segments.at(-1).run_status = 'error';
    body.segments.at(-1).events.pop();
    await route.fulfill({ json: body });
  }, { times: 1 });
  await page.reload();
  await status('历史记录不完整　运行状态不可用');
  assert.equal(await rows.first().textContent(), '整理今天的笔记');
  assert(!await page.locator('#conversation [role=status]').textContent().then(s => s.includes('已完成')));
  console.log('PASS partial recovery reason and intact prior turns');
}
