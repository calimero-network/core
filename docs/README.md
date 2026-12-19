# Calimero Docs

The Calimero Core documentation site, built with [Astro Starlight](https://starlight.astro.build/)
and published to <https://calimero-network.github.io/core/>.

- **Astro Starlight** shell — sidebar, built-in search, dark/light, responsive.
- The **Calimero theme** (brand book v1.5: light by default, a dark toggle) ported into Starlight tokens (`src/styles/theme.css`), with Power Grotesk for h1 and h2 (`public/fonts/powerGrotesk/`).
- **MDX authoring** — content as Markdown, diffs cleanly in PRs.
- A **bespoke animated-SVG diagram engine** mounted as an Astro island
  (`src/components/SeqDiagram.astro`) for sequences, and hand-authored structural
  diagrams in `src/components/diagrams/` wrapped in `Figure`; both follow the
  light and dark themes through the palette in `src/styles/theme.css`.

## Run it

```sh
cd docs
npm install
npm run dev      # http://localhost:4321/core/
npm run build    # static output in dist/
npm run check    # astro build + internal link check (what CI runs)
```

`dev`, `start` and `build` first run `npm run generate` (needs `python3`), which writes
`src/generated/upgrade-matrix.md` (gitignored) from `crates/node/tests/fault/upgrade_cases/`:
the coverage matrix on Contribute > Testing. Edit the cases, never that file.

## Layout

Pages live in `src/content/docs/`, split by audience track — **Cloud** (overview,
quickstart and writing apps), **Build**, **Clients** (the client SDKs under `sdks/clients/`),
**Operate**, **Protocol Reference**, and **Contribute**. The sidebar is listed by hand in `astro.config.mjs`. See
`src/content/docs/contribute/docs.mdx` for the authoring guide.
