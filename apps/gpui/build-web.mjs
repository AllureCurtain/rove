// Run from the repository root. Only locked crates supply browser assets.
import { execFileSync } from 'node:child_process';
import { copyFileSync, cpSync, existsSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';
import { dirname, join } from 'node:path';

const target = 'wasm32-unknown-unknown';
const dist = 'target/gpui-web';
const args = ['--locked', '--manifest-path', 'apps/gpui/Cargo.toml'];
const { packages } = JSON.parse(execFileSync('cargo', ['metadata', ...args, '--filter-platform', target, '--format-version', '1'], { maxBuffer: 32 << 20 }));
const version = packages.find(pkg => pkg.name === 'wasm-bindgen').version;
const local = 'target/wasm-tools/bin/wasm-bindgen' + (process.platform === 'win32' ? '.exe' : '');
const bindgen = existsSync(local) ? local : 'wasm-bindgen';
if (execFileSync(bindgen, ['--version'], { encoding: 'utf8' }).trim() !== `wasm-bindgen ${version}`) {
  throw new Error(`Install wasm-bindgen-cli ${version} in target/wasm-tools`);
}
execFileSync('cargo', ['build', ...args, '--release', '--lib', '--target', target, '--target-dir', 'target/wasm'], { stdio: 'inherit' });
const cosmic = packages.find(({ name }) => name === 'cosmic-text');
const fonts = join(dirname(cosmic.manifest_path), 'fonts');
const out = mkdtempSync(`${dist}-`);
try {
  execFileSync(bindgen, ['--target', 'web', '--no-typescript', '--remove-name-section', '--out-dir', out,
    `target/wasm/${target}/release/rove_gpui_probe.wasm`], { stdio: 'inherit' });
  for (const file of ['Inter-Regular.ttf', 'Inter-LICENSE', 'FiraMono-Medium.ttf', 'FiraMono-LICENSE']) {
    copyFileSync(join(fonts, file), join(out, file));
  }
  const auth = readFileSync('apps/web/platform/browser-auth.ts', 'utf8');
  writeFileSync(join(out, 'browser-auth.js'), stripTypeScriptTypes(auth));
  cpSync('apps/gpui/web', out, { recursive: true });
  rmSync(dist, { recursive: true, force: true });
  renameSync(out, dist);
} finally {
  rmSync(out, { recursive: true, force: true });
}
