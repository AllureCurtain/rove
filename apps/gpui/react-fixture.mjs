import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';

// The Web fixtures use bundler-style extensionless TypeScript imports.
const hooks = registerHooks({
  resolve(name, context, next) {
    if (name.startsWith('.') && context.parentURL?.endsWith('.ts')) return next(`${name}.ts`, context);
    return next(name, context);
  },
});
const mock = await import('../web/tests/e2e/product-api-mock.ts');
hooks.deregister();

const turn = readFileSync(new URL('./turn.md', import.meta.url), 'utf8');
const [question, ...blocks] = turn.trim().replaceAll('\r\n', '\n').split('\n\n');

export async function restoreReact(page, rich = false) {
  const workspace = mock.createMockWorkspace();
  const session = mock.createMockSession();
  const lines = Array.from({ length: 160 }, (_, i) => `restored answer line ${i + 1}`);
  const transcript = rich ? richHistory(workspace, session) : mock.completedTranscript(workspace, session, 'Restored question', lines.join('\n\n'));
  await mock.installMockProductApi(page, {
    workspaces: [workspace], sessions: [session], transcripts: { [session.id]: transcript },
    activeWorkspaceId: workspace.id, activeSessionId: session.id, mode: 'waiting_model',
  });
  return `/w/${workspace.id}/s/${session.id}`;
}

// Match rich.rs on Unicode scalar boundaries. The Web reducer receives each
// paragraph separator in the fourth delta, GPUI starts a separate TextView.
export function richChunks() {
  const chunks = [];
  for (let index = 0; index < 60; index++) {
    const id = `live-${String(index + 1).padStart(3, '0')}`;
    const chars = Array.from(blocks[index % blocks.length].replace('{{id}}', id));
    for (let part = 0; part < 4; part++) {
      const delta = chars.slice(chars.length * part / 4, chars.length * (part + 1) / 4).join('');
      chunks.push(part === 3 ? delta + '\n\n' : delta);
    }
  }
  return chunks;
}

function richHistory(workspace, session) {
  const transcript = mock.longCompletedTranscript(workspace, session, 40);
  for (const { binding, events } of transcript.segments) {
    const run = String(binding.ordinal);
    const reply = blocks.map((block, i) => block.replace('{{id}}', `R${run.padStart(2, '0')}-${i + 1}`)).join('\n\n');
    events[0].event.user_message = question.replace('{{run}}', run);
    events[1].event.delta = reply;
    events[2].event.full = reply;
    events[3].event.output = reply;
  }
  return transcript;
}
