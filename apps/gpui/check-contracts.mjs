// P0 compile/decode experiment for the response shapes in the GPUI proposal.
// Check in the UI subset and compile additional shapes in a temporary crate.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { createFakeJob, withApi } from './fixture.mjs';

const { components: { schemas } } = JSON.parse(readFileSync('apps/api/openapi.json', 'utf8'));
const reachable = new Set(['StreamEvent', 'JobStateResponse', 'ProductWorkspacesResponse',
  'ProductSessionsResponse', 'ProductEvent', 'ApiErrorResponse', 'ProductPreviewSession',
  'ProductTranscriptResponse', 'ProductMessagesResponse', 'ProductAttachmentUploadResponse']);
const refName = node => node.$ref.split('/').at(-1);
const resolve = node => node.$ref ? schemas[refName(node)] : node;

function flatten(node) {
  if (!node.allOf) return node;
  const properties = {};
  const required = [];
  for (const part of node.allOf.map(resolve)) {
    for (const [key, field] of Object.entries(part.properties)) {
      assert(!Object.hasOwn(properties, key), `duplicate allOf field ${key}`);
      properties[key] = field;
    }
    required.push(...(part.required ?? []));
  }
  return { type: 'object', properties, required };
}

function rustType(node) {
  if (node.$ref) {
    const name = refName(node);
    reachable.add(name);
    return name === 'StreamEvent' ? 'Box<StreamEvent>' : name;
  }
  if (node.oneOf || Array.isArray(node.type)) {
    const options = node.oneOf ?? node.type.map(type => ({ ...node, type }));
    const values = options.filter(option => option.type !== 'null');
    assert.equal(values.length, 1);
    const value = rustType(values[0]);
    return options.length === 1 ? value : `Option<${value}>`;
  }
  if (node.type === 'object' && node.additionalProperties) {
    return `std::collections::BTreeMap<String, ${rustType(node.additionalProperties)}>`;
  }
  if (node.type === 'array') return `Vec<${rustType(node.items)}>`;
  if (node.type === 'integer') return node.minimum === 0 ? 'u64' : 'i64';
  if (node.type === 'number') return 'f64';
  if (node.type === 'boolean') return 'bool';
  if (node.type === 'string') return 'String';
  assert.deepEqual(node, {});
  return 'serde_json::Value';
}

function fields(node, tag) {
  const definitions = [];
  for (const [key, property] of Object.entries(node.properties)) {
    if (key === tag) continue;
    const type = rustType(property);
    const required = node.required?.includes(key);
    const attribute = required ? '#[serde(deserialize_with="Deserialize::deserialize")]'
      : '#[serde(default, deserialize_with="present")]';
    definitions.push(`${attribute} ${tag ? '' : 'pub '}r#${key}: ${required ? type : `Option<${type}>`},`);
  }
  return definitions.join('\n');
}

function variant(value) {
  assert.match(value, /^[a-z][a-z0-9_.]*$/);
  const name = value.split(/[_.]/).map(word => word[0].toUpperCase() + word.slice(1)).join('');
  return `#[serde(rename="${value}")] ${name}`;
}

function declaration(name, node) {
  const derive = '#[derive(Deserialize)]';
  if (node.enum) return `${derive} pub enum ${name} { ${node.enum.map(variant).join(',')} }`;
  if (node.properties) return `${derive} pub struct ${name} { ${fields(node)} }`;
  if (!node.oneOf) return `pub type ${name} = ${rustType(node)};`;
  if (name === 'StopReason') {
    const variants = node.oneOf.map(option => {
      if (option.enum) return variant(option.enum[0]);
      assert.deepEqual(option.required, ['other']);
      return `${variant('other')}(${rustType(option.properties.other)})`;
    });
    return `${derive} pub enum ${name} { ${variants.join(',')} }`;
  }
  const options = node.oneOf.map(flatten);
  const tag = Object.keys(options[0].properties).find(key => options.every(option =>
    option.required.includes(key) && option.properties[key]?.enum?.length === 1));
  assert(tag, `missing discriminator in ${name}`);
  const variants = options.map(option => `${variant(option.properties[tag].enum[0])} { ${fields(option, tag)} }`);
  return `${derive} #[serde(tag="${tag}")] pub enum ${name} { ${variants.join(',')} }`;
}

// Minimal synthetic payloads exercise every top-level alternative, including flattened plans.
function sample(node) {
  const schema = flatten(resolve(node));
  if (schema.oneOf) return sample(schema.oneOf[0]);
  if (schema.enum) return schema.enum[0];
  if (schema.properties) return Object.fromEntries((schema.required ?? []).map(key =>
    [key, sample(schema.properties[key])]));
  if (Array.isArray(schema.type)) return null;
  return { array: [], boolean: false, integer: 0, number: 0, string: 'fixture' }[schema.type] ?? null;
}

const declarations = [];
// Iterating the set visits newly discovered dependencies once, including recursive references.
for (const name of reachable) declarations.push(declaration(name, schemas[name]));
const generated = () => `//! Generated from apps/api/openapi.json by apps/gpui/check-contracts.mjs --write.
use serde::{Deserialize, Deserializer};
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
${declarations.join('\n')}
`;
const source = 'apps/gpui/src/generated.rs';
const formatted = execFileSync('rustfmt', ['--edition', '2024', '--emit', 'stdout'], {
  input: generated(), encoding: 'utf8',
});
if (process.argv.includes('--write')) writeFileSync(source, formatted);
if (readFileSync(source, 'utf8') !== formatted) {
  throw new Error('GPUI types drifted. Run node apps/gpui/check-contracts.mjs --write');
}
console.log(`PASS ${reachable.size} checked-in types match OpenAPI`);
if (process.argv.includes('--write') || process.argv.includes('--check')) process.exit(0);
const checkedTypes = new Set(reachable);
for (const name of ['ProductReviewFindingsResponse', 'SubtaskDetail']) {
  reachable.add(name);
}
for (const name of reachable) {
  if (!checkedTypes.has(name)) declarations.push(declaration(name, schemas[name]));
}
const events = schemas.StreamEvent.oneOf.map(sample);
assert.equal(new Set(events.map(event => event.type)).size, events.length);
const detail = sample(schemas.SubtaskDetail);
detail.attempts.push(sample(schemas.SubtaskAttempt));
const output = 'target/gpui-contracts';
mkdirSync(`${output}/src`, { recursive: true });
copyFileSync('apps/gpui/Cargo.lock', `${output}/Cargo.lock`);
writeFileSync(`${output}/Cargo.toml`, `[workspace]
[package]
name = "gpui-contract-probe"
version = "0.1.0"
edition = "2024"
publish = false
[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
`);
writeFileSync(`${output}/src/lib.rs`, `${generated()}#[test]
fn events() {
    let events: Vec<StreamEvent> = serde_json::from_str(r#"${JSON.stringify(events)}"#).unwrap();
    assert_eq!(events.len(), ${events.length});
    assert!(serde_json::from_str::<StreamEvent>(r#"{"type":"llm_chunk"}"#).is_err());
    assert!(serde_json::from_str::<StreamEvent>(r#"{"type":"unknown"}"#).is_err());
}
#[test]
fn responses() {
    let page = |s: &str| serde_json::from_str::<ProductSessionsResponse>(s).unwrap().next_cursor;
    assert_eq!(page(r#"{"sessions":[]}"#), None);
    assert_eq!(page(r#"{"sessions":[],"next_cursor":null}"#), Some(None));
    assert_eq!(page(r#"{"sessions":[],"next_cursor":"next"}"#), Some(Some("next".into())));
    let review: ProductReviewFindingsResponse = serde_json::from_str(r#"{"findings":[],"next_cursor":10}"#).unwrap();
    assert_eq!(review.next_cursor, Some(Some(10)));
    let error: ApiErrorResponse = serde_json::from_str(r#"{"code":"test","error":"example"}"#).unwrap();
    assert_eq!(error.code, "test");
    let detail: SubtaskDetail = serde_json::from_str(r#"${JSON.stringify(detail)}"#).unwrap();
    assert_eq!(detail.attempts.len(), 1);
    assert!(serde_json::from_str::<SubtaskStatus>(r#""unknown""#).is_err());
}
`);
const args = ['--manifest-path', `${output}/Cargo.toml`, '--target-dir', `${output}/target`, '--offline'];
writeFileSync(`${output}/src/main.rs`, `//! Decode Axum's single-line JSON data fields without recording the stream.
use gpui_contract_probe::StreamEvent;

fn main() {
    let mut count = 0;
    let mut completed = false;
    for line in std::io::stdin().lines() {
        let line = line.expect("fixture stream is readable");
        let Some(data) = line.strip_prefix("data:") else { continue };
        let Ok(event) = serde_json::from_str::<StreamEvent>(data) else {
            panic!("incompatible event at index {count}");
        };
        if count == 0 { assert!(matches!(event, StreamEvent::RunStarted { .. })); }
        completed |= matches!(event, StreamEvent::RunCompleted { .. });
        count += 1;
    }
    assert!(completed);
    println!("PASS {count} Fake job events");
}
`);
execFileSync('cargo', ['fmt', '--manifest-path', `${output}/Cargo.toml`], { stdio: 'inherit' });
execFileSync('cargo', ['test', '--lib', ...args], { stdio: 'inherit' });
execFileSync('cargo', ['check', '--lib', '--locked', '--target', 'wasm32-unknown-unknown', ...args], { stdio: 'inherit' });
console.log(`PASS ${reachable.size} generated types, ${events.length} StreamEvent variants`);
execFileSync('cargo', ['build', '--locked', ...args], { stdio: 'inherit' });
await withApi('target/gpui-web', async (url, root) => {
  const token = readFileSync(join(root, 'data/api-token'), 'utf8').trim();
  const job = await createFakeJob(url, token);
  const response = await fetch(`${url}/api/jobs/${job}/events`, {
    headers: { authorization: `Bearer ${token}`, accept: 'text/event-stream' },
    redirect: 'error', signal: AbortSignal.timeout(15000),
  });
  assert(response.ok);
  execFileSync(`${output}/target/debug/gpui-contract-probe`, [], {
    input: await response.text(), stdio: ['pipe', 'inherit', 'inherit'],
  });
});
