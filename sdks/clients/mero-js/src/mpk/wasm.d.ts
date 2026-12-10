// esbuild's `binary` loader turns the built module into a Uint8Array (see `pnpm build`).
declare module '*.wasm' {
  const bytes: Uint8Array;
  export default bytes;
}
