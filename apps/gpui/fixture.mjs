// Run with the existing Web Playwright dependency. Never record credentials or traces.
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

async function sparePort() {
  const server = createServer().listen(0, '127.0.0.1');
  await once(server, 'listening');
  const { port } = server.address();
  server.close();
  await once(server, 'close');
  return port;
}

export async function createFakeJob(url, token) {
  const response = await fetch(`${url}/api/jobs`, {
    method: 'POST', redirect: 'error',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
    body: JSON.stringify({ model: 'fake', message: 'Reply with hello.' }),
  });
  if (!response.ok) throw new Error(`Fake job creation failed (${response.status})`);
  return (await response.json()).job_id;
}

export async function withApi(dist, test) {
  const address = `127.0.0.1:${await sparePort()}`;
  const url = `http://${address}`;
  const root = mkdtempSync(join(tmpdir(), 'rove-gpui-'));
  const workspace = join(root, 'workspace');
  mkdirSync(workspace);
  const launch = () => spawn(resolve('target/debug/rove-api'), [
    '--addr', address, '-C', workspace, '--web-dist', resolve(dist),
  ], {
    cwd: workspace, stdio: 'ignore',
    env: {
      PATH: process.env.PATH, ROVE_MODEL: 'fake', ROVE_PROVIDER: 'fake',
      ROVE_DATA_ROOT: join(root, 'data'), ROVE_CONFIG_ROOT: join(root, 'config'),
      ROVE_PROJECT_TRUST_STORE: join(root, 'trust.sqlite'),
    },
  });
  let api;
  let closed;
  async function start() {
    api = launch();
    closed = new Promise(resolve => api.once('close', resolve));
    await once(api, 'spawn');
    for (let i = 0; i < 100; i++) {
      if (api.exitCode !== null) throw new Error('API exited before startup');
      if (await fetch(`${url}/health`).then(res => res.ok, () => false)) return;
      await delay(100);
    }
    throw new Error('API startup timed out');
  }
  async function restart() {
    api.kill();
    await closed;
    await start();
  }
  try {
    await start();
    return await test(url, root, restart);
  } finally {
    api?.kill();
    await closed;
    rmSync(root, { recursive: true, force: true });
  }
}
