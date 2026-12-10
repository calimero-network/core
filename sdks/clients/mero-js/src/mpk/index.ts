// `@calimero-network/mero-js/mpk`: the node's own `.mpk` package check, compiled from
// crates/bundle (see crates/bundle-wasm), so a registry refuses at upload exactly what a node
// refuses. Its own entry, so the main bundles carry none of the wasm.

export type MpkVerdict = { ok: true } | { ok: false; reason: string };

interface Verifier {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  verify(runtimeLen: number): number;
  out_ptr(): number;
  out_len(): number;
}

let verifier: Promise<Verifier> | undefined;

function load(): Promise<Verifier> {
  verifier ??= import('./verify.wasm')
    .then(({ default: bytes }) => WebAssembly.instantiate(bytes, {}))
    .then(({ instance }) => instance.exports as unknown as Verifier)
    .catch((error) => {
      verifier = undefined;
      throw error;
    });
  return verifier;
}

/** Checks `mpk` as a node running `runtime` (a full semver, e.g. `1.0.0-rc.44`) would; `reason` is the node's text. */
export async function verifyPackage(mpk: Uint8Array, runtime: string): Promise<MpkVerdict> {
  const wasm = await load();
  const version = new TextEncoder().encode(runtime);
  const at = wasm.alloc(version.length + mpk.length);
  const memory = new Uint8Array(wasm.memory.buffer);
  memory.set(version, at);
  memory.set(mpk, at + version.length);
  if (wasm.verify(version.length) === 0) return { ok: true };
  const reason = new Uint8Array(wasm.memory.buffer, wasm.out_ptr(), wasm.out_len());
  return { ok: false, reason: new TextDecoder().decode(reason) };
}
