// Production React and GPUI builds, driven through the same Chrome input path.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { restoreReact, richChunks } from './react-fixture.mjs';
import { chromium } from '../web/node_modules/@playwright/test/index.mjs';
import { scrollHistory } from './scroll.mjs';
import { withApi } from './fixture.mjs';

const rich = process.argv.includes('--rich');

function statistics(samples) {
  const sorted = samples.toSorted((a, b) => a - b);
  const percentile = p => Number(sorted[Math.ceil(p * sorted.length) - 1].toFixed(2));
  return { n: samples.length, p50: percentile(0.5), p95: percentile(0.95) };
}

// Chrome traces stay in memory. Keep only aggregate compositor stats for
// the single page under test. No payload, URL or trace file is exported.
async function startFrames(cdp) {
  const displayed = [];
  const states = {};
  function collect({ value }) {
    for (const event of value) {
      if (event.name === 'Display::FrameDisplayed' && event.ph === 'I') displayed.push(event.ts);
      if (event.name !== 'PipelineReporter' || event.ph !== 'b') continue;
      const state = event.args.frame_reporter?.state;
      if (state) states[state] = (states[state] ?? 0) + 1;
    }
  }
  cdp.on('Tracing.dataCollected', collect);
  await cdp.send('Tracing.start', {
    categories: 'cc,benchmark,viz,disabled-by-default-devtools.timeline.frame', transferMode: 'ReportEvents',
  });
  return async () => {
    const complete = new Promise(resolve => cdp.once('Tracing.tracingComplete', resolve));
    await cdp.send('Tracing.end');
    const { dataLossOccurred } = await complete;
    cdp.off('Tracing.dataCollected', collect);
    assert(!dataLossOccurred && displayed.length > 1 && states.STATE_PRESENTED_ALL > 0);
    displayed.sort((a, b) => a - b);
    const intervals = displayed.slice(1).map((time, i) => (time - displayed[i]) / 1000);
    return { states, intervalMs: statistics(intervals) };
  };
}

async function processes(cdp) {
  const { processInfo } = await cdp.send('SystemInfo.getProcessInfo');
  const cpu = Object.fromEntries(processInfo.map(p => [p.id, p.cpuTime]));
  const rss = execFileSync('ps', ['-o', 'rss=', '-p', Object.keys(cpu).join(',')], { encoding: 'utf8' });
  return { cpu, rssMiB: Math.round(rss.trim().split(/\s+/).reduce((a, b) => a + Number(b), 0) / 1024) };
}

// Drive the existing Web reducer with the same fixture as the probe.
function replayChunks(chunks) {
  const Original = window.EventSource;
  window.EventSource = class extends EventTarget {
    constructor(url, options) {
      super();
      if (!/\/api\/jobs\/[^/]+\/events$/.test(url)) return new Original(url, options);
      let batch = 0;
      this.timer = setInterval(() => {
        if (chunks) {
          const delta = chunks[batch++];
          window.roveMeasurements.onBatch(batch);
          this.dispatchEvent(new MessageEvent('llm_chunk', {
            data: JSON.stringify({ type: 'llm_chunk', delta }), lastEventId: String(batch + 1),
          }));
          if (batch === chunks.length) this.close();
          return;
        }
        const offset = 160 + 32 * batch;
        const lines = Array.from({ length: 32 }, (_, i) => `restored answer line ${offset + i + 1}`);
        const event = { type: 'llm_chunk', delta: lines.join('\n\n') + '\n\n' };
        batch++;
        window.roveMeasurements.onBatch(offset + 32);
        this.dispatchEvent(new MessageEvent(event.type, {
          data: JSON.stringify(event), lastEventId: String(batch + 1),
        }));
        if (batch === 60) this.close();
      }, 16);
    }
    close() { clearInterval(this.timer); }
  };
}

async function measureStream(page, gpui, cdp) {
  if (gpui) await page.mouse.click(1160, 28);
  else {
    await page.getByRole('button', { name: /回到最新|Return to latest/ }).click();
    await page.locator('.chat-composer__row textarea').fill('Replay');
  }
  await page.evaluate(({gpui, rich}) => {
    const metrics = window.roveMeasurements;
    const { emitted, projected, frames } = window.stream = { emitted: [], projected: [], frames: [] };
    // Attribute every batch to the first update containing it, including coalesced batches.
    metrics.onBatch = end => {
      const now = performance.now();
      const count = rich ? Math.floor(end / 4) : (end - 160) / 32;
      while (emitted.length < count) emitted.push(now);
    };
    metrics.onProjection = end => {
      const count = Math.min(rich ? end : Math.floor((end - 160) / 32), emitted.length);
      if (count <= projected.length) return;
      const now = performance.now();
      while (projected.length < count) projected.push(now);
      requestAnimationFrame(() => {
        const callback = performance.now();
        while (frames.length < count) frames.push(callback);
      });
    };
    if (gpui) return;
    const log = document.querySelector('[data-testid="conversation-log"]');
    const prefix = rich ? 'live-' : 'restored answer line ';
    const observer = new MutationObserver(() => {
      const text = log.textContent;
      const last = text.lastIndexOf(prefix);
      if (last >= 0) {
        const start = last + prefix.length;
        const digits = text.slice(start, rich ? start + 3 : undefined);
        metrics.onProjection(parseInt(digits, 10));
      }
      if (projected.length === 60) observer.disconnect();
    });
    observer.observe(log, { subtree: true, childList: true, characterData: true });
  }, { gpui, rich });
  const stopFrames = rich && await startFrames(cdp);
  if (gpui) await page.mouse.click(1235, 28);
  else await page.locator('.chat-composer__row textarea').press('Control+Enter');
  await page.waitForFunction(() => window.stream.frames.length >= 60);
  const compositor = rich ? await stopFrames() : undefined;
  if (rich) {
    if (gpui) await page.waitForFunction(() => window.roveMeasurements.tail && window.roveMeasurements.parsed === 60);
    else {
      const text = await page.getByTestId('conversation-log').textContent();
      for (let i = 1; i <= 60; i++) {
        const marker = `live-${String(i).padStart(3, '0')}`;
        assert(text.includes(marker), `Missing rendered marker ${marker}`);
      }
    }
  }
  const { emitted, projected, frames } = await page.evaluate(() => window.stream);
  for (const samples of [emitted, projected, frames]) assert.equal(samples.length, 60);
  const lags = times => statistics(times.map((time, i) => time - emitted[i]));
  return {
    compositor, projectionMs: lags(projected), nextCallbackMs: lags(frames), updates: new Set(projected).size,
    emissionMs: Math.round(emitted.at(-1) - emitted[0]), durationMs: Math.round(frames.at(-1) - emitted[0]),
  };
}

function instrument({gpui, rich}) {
  window.roveMeasurements = { limit: 160 + 60 * 32 };
  const timings = window.timings = { keydown: [], wheel: [] };
  for (const type of ['keydown', 'wheel']) {
    window.addEventListener(type, () => {
      const start = performance.now();
      requestAnimationFrame(() => timings[type].push(performance.now() - start));
    }, { capture: true, passive: true });
  }
  function ready() {
    const log = document.querySelector('[data-testid="conversation-log"]');
    const composer = document.querySelector('.chat-composer__row textarea:enabled');
    const restored = gpui ? document.body?.dataset.ready && (rich ? window.roveMeasurements.tail : window.roveMeasurements.end === 160)
      : composer && log?.textContent.includes(rich ? 'R40-6' : 'restored answer line 160');
    if (restored) timings.ready = performance.now();
    else requestAnimationFrame(ready);
  }
  requestAnimationFrame(ready);
}

async function measure(browser, url, gpui) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  const cdp = await browser.newBrowserCDPSession();
  page.setDefaultTimeout(20000);
  const path = gpui ? (rich ? '/?rich' : '/') : await restoreReact(page, rich);
  await page.addInitScript(instrument, { gpui, rich });
  if (!gpui) await page.addInitScript(replayChunks, rich ? richChunks() : null);
  await page.goto(url + path);
  await page.waitForFunction(() => window.timings.ready);
  const first = await page.evaluate(() => window.timings.ready);
  await page.reload();
  await page.waitForFunction(() => window.timings.ready);
  if (gpui) await page.mouse.click(135, 765);
  else await page.locator('.chat-composer__row textarea').focus();
  const before = await processes(cdp);
  const start = performance.now();
  for (let i = 0; i < 120; i++) {
    await page.keyboard.press('a');
    await page.waitForFunction(n => window.timings.keydown.length >= n, i + 1);
  }
  let scroll;
  if (rich) {
    const stopFrames = await startFrames(cdp);
    const gesture = await scrollHistory(page, gpui);
    scroll = { ...gesture, ...await stopFrames() };
  } else {
    await page.mouse.move(550, 450);
    for (let i = 0; i < 60; i++) await page.mouse.wheel(0, -32);
    await page.waitForFunction(() => window.timings.wheel.length === 60);
  }
  const elapsedMs = Math.round(performance.now() - start);
  const after = await processes(cdp);
  const cpuMs = Math.round(1000 * Object.entries(after.cpu).reduce((sum, [pid, time]) =>
    sum + time - (before.cpu[pid] ?? 0), 0));
  const data = await page.evaluate(({ gpui, rich }) => {
    const log = document.querySelector('[data-testid="conversation-log"]');
    const { chars, end } = window.roveMeasurements;
    return {
      ...window.timings,
      length: gpui ? chars : document.querySelector('.chat-composer__row textarea').value.length,
      scrolled: gpui ? (rich ? !window.roveMeasurements.tail : end < 150) : log.scrollHeight - log.clientHeight - log.scrollTop > 300,
    };
  }, { gpui, rich });
  assert.equal(data.length, 120);
  assert(data.scrolled);
  assert.equal(data.keydown.length, 120);
  if (rich) assert.equal(data.wheel.length, scroll.events);
  const result = {
    fixture: rich ? 'rich' : 'lines', ui: gpui ? 'GPUI' : 'React', browser: browser.version(), firstMs: Math.round(first),
    reloadMs: Math.round(data.ready), keyMs: statistics(data.keydown), wheelMs: statistics(data.wheel),
    elapsedMs, cpuMs, rssMiB: after.rssMiB, scroll, stream: await measureStream(page, gpui, cdp),
  };
  console.log(JSON.stringify(result));
}

for (const gpui of process.argv.includes('--gpui-first') ? [true, false] : [false, true]) {
  await withApi(gpui ? 'target/gpui-web' : 'apps/web/web-dist', async url => {
    const browser = await chromium.launch({ channel: 'chrome', args: ['--enable-gpu'] });
    try {
      await measure(browser, url, gpui);
    } finally {
      await browser.close();
    }
  });
}
