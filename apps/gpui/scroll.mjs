import assert from 'node:assert/strict';

// A fixed-speed gesture keeps raster work independent of Playwright round trips.
// Verify movement as well as dispatch. A zero-overdraw list used to stop at 770 px.
export async function scrollHistory(page, gpui) {
  const distance = 1920;
  const speed = 960;
  const session = await page.context().newCDPSession(page);
  try {
    const startTop = await page.evaluate(() => {
      window.scrollInput = { events: 0, pixels: 0 };
      window.addEventListener('wheel', event => {
        window.scrollInput.events++;
        window.scrollInput.pixels -= event.deltaY;
      }, { capture: true, passive: true });
      return document.querySelector('[data-testid="conversation-log"]')?.scrollTop;
    });
    const start = performance.now();
    await session.send('Input.synthesizeScrollGesture', {
      x: 550, y: 450, yDistance: distance, speed, gestureSourceType: 'mouse', preventFling: true,
    });
    const gestureMs = Math.round(performance.now() - start);
    const position = await page.evaluate(async ({ gpui, startTop }) => {
      // The last wheel can still be queued for layout when CDP returns.
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      if (gpui) {
        const { distance, first } = window.roveMeasurements;
        return { traveled: Math.round(distance), first };
      }
      const log = document.querySelector('[data-testid="conversation-log"]');
      // React can expand virtualized history above the viewport while scrolling.
      return {
        traveled: Math.round(startTop - log.scrollTop),
        fromBottom: Math.round(log.scrollHeight - log.clientHeight - log.scrollTop),
      };
    }, { gpui, startTop });
    const { events, pixels } = await page.evaluate(() => window.scrollInput);
    assert.equal(Math.round(pixels), distance);
    assert(Math.abs(position.traveled - distance) <= 2, `Scrolled ${position.traveled} of ${distance} pixels`);
    // Each fixture turn contains one question and six Markdown blocks.
    if (gpui) assert(position.first < 39 * 7, `Did not leave turn 40 (row ${position.first})`);
    return { speed, gestureMs, events, pixels: Math.round(pixels), ...position };
  } finally {
    await session.detach();
  }
}
