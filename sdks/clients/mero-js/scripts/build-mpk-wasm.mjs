// Builds crates/bundle-wasm for wasm32-unknown-unknown into src/mpk/verify.wasm, which
// `pnpm build` embeds in the `./mpk` entry. Needs a Rust toolchain with that target.
import { spawnSync } from 'node:child_process';
import { copyFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../../../', import.meta.url));
const out = fileURLToPath(new URL('../src/mpk/verify.wasm', import.meta.url));

// A wasm module has nothing to unwind to, and abort drops the unwinding code.
const build = spawnSync(
  'cargo',
  ['build', '--release', '--locked', '--target', 'wasm32-unknown-unknown', '-p', 'calimero-bundle-wasm', '--message-format=json-render-diagnostics'],
  { cwd: root, env: { ...process.env, CARGO_PROFILE_RELEASE_PANIC: 'abort' }, stdio: ['inherit', 'pipe', 'inherit'], encoding: 'utf8', maxBuffer: 1 << 28 },
);
if (build.status !== 0) {
  console.error('cargo build of calimero-bundle-wasm failed (needs the wasm32-unknown-unknown target: rustup target add wasm32-unknown-unknown)');
  process.exit(build.status ?? 1);
}
const wasm = build.stdout
  .split('\n')
  .filter((line) => line.startsWith('{'))
  .map((line) => JSON.parse(line))
  .filter((msg) => msg.reason === 'compiler-artifact' && msg.target.name === 'calimero_bundle_wasm')
  .flatMap((msg) => msg.filenames)
  .find((file) => file.endsWith('.wasm'));
if (!wasm) {
  console.error('cargo built no .wasm for calimero-bundle-wasm');
  process.exit(1);
}
copyFileSync(wasm, out);
console.log(`mpk wasm: ${out}`);
