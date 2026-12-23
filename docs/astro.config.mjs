// @ts-check
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

// The docs site: Starlight, the brand book v1.5 theme (src/styles/theme.css), and hand-authored SVG diagrams
// (src/components/diagrams) plus the SeqDiagram engine. Content is MDX.
export default defineConfig({
  site: 'https://calimero-network.github.io',
  // GitHub project Pages serve under /<repo>/. Change if a custom domain is used.
  base: '/core',
  // Deleted pages: old links land on the page that now covers the subject.
  redirects: {
    '/protocol/operations/': '/core/protocol/replication/',
    '/protocol/projection/': '/core/protocol/replication/',
    '/protocol/sync/': '/core/protocol/replication/',
    '/protocol/sync-internals/': '/core/protocol/replication/',
    '/protocol/receive-path/': '/core/protocol/replication/',
    '/protocol/divergence-recovery/': '/core/protocol/replication/',
    '/protocol/data-anatomy/': '/core/protocol/storage/',
    '/protocol/hlc/': '/core/protocol/storage/',
    '/protocol/crdt-internals/': '/core/protocol/storage/',
    '/protocol/capability-inheritance/': '/core/protocol/organizations/',
    '/protocol/governance-edge-cases/': '/core/protocol/organizations/',
    '/protocol/accounts/': '/core/protocol/identities/',
    '/protocol/delegated-authorship/': '/core/protocol/authorship/',
    '/protocol/direct-admission/': '/core/protocol/authorship/',
    '/protocol/tee-authorship/': '/core/protocol/authorship/',
    '/protocol/client-paths/': '/core/protocol/write-path/',
    '/cloud/operate/': '/core/operate/deployment/',
    '/cloud/coming-from-v1/': '/core/protocol/glossary/',
    '/build/delegated-execution-client/': '/core/protocol/write-path/',
    '/build/cargo-mero/': '/core/build/packaging-signing/',
    // SDK 0.12 pages, folded into the component SDK's reference.
    '/build/abi/': '/core/build/app-abi/',
    '/build/advanced-sdk/': '/core/build/sdk-macros/',
    '/build/state-modeling/': '/core/build/collections/',
    '/build/choosing-state/': '/core/build/collections/',
    '/build/storage-complexity/': '/core/build/collections/',
    '/build/permissioned-storage/': '/core/build/guides/access-control/',
    '/build/guides/securing-state/': '/core/build/guides/access-control/',
    '/build/guides/collections/': '/core/build/collections/',
    // Slugs that named a retired word.
    '/protocol/applications/': '/core/protocol/packages/',
    '/protocol/context-lifecycle/': '/core/protocol/instance-lifecycle/',
    '/build/guides/cross-context/': '/core/build/guides/cross-instance/',
  },
  integrations: [
    starlight({
      title: 'Calimero Core',
      description:
        'Build, operate, and understand Calimero, the confidential compute platform: WASM apps, each replicated by its own Raft log across attested TDX nodes.',
      logo: {
        light: './src/assets/logo-light.svg',
        dark: './src/assets/logo-dark.svg',
        alt: 'Calimero Core',
        replacesTitle: true,
      },
      favicon: '/favicon.svg',
      customCss: ['./src/styles/theme.css'],
      // Light by default with a light/dark toggle, never the system setting
      // (brand book v1.5); see the two components.
      components: {
        ThemeProvider: './src/components/ThemeProvider.astro',
        ThemeSelect: './src/components/ThemeSelect.astro',
      },
      // Code blocks in the brand's style: 8px corners, ruled, on the surface
      // token (theme-reactive via the gray vars theme.css maps).
      expressiveCode: {
        themes: ['github-dark', 'github-light'],
        styleOverrides: {
          borderRadius: '8px',
          borderColor: 'var(--sl-color-gray-6)',
          codeBackground: 'var(--sl-color-gray-7)',
          codeFontFamily: 'var(--sl-font-mono)',
          frames: {
            editorTabBarBackground: 'var(--sl-color-gray-6)',
            terminalTitlebarBackground: 'var(--sl-color-gray-6)',
          },
        },
      },
      lastUpdated: true,
      editLink: {
        baseUrl: 'https://github.com/calimero-network/core/edit/master/docs/',
      },
      head: [
        { tag: 'meta', attrs: { name: 'theme-color', content: '#F6F6F2' } },
      ],
      social: [
        {
          icon: 'github',
          label: 'GitHub',
          href: 'https://github.com/calimero-network/core',
        },
      ],
      // Explicit, grouped + sequenced navigation (not autogenerate): each track
      // separates "learn in order" from "look up", so the sidebar has a shape
      // instead of being one flat list. URLs are unchanged (grouping only).
      sidebar: [
        { label: 'Home', link: '/' },
        {
          label: 'Start here',
          items: ['using-the-docs', 'journeys', 'topics'],
        },
        {
          // Overview, quickstart and writing apps.
          label: 'Get started',
          items: ['cloud/overview', 'cloud/quickstart', 'cloud/apps', 'cloud/staging', 'cloud/deploy-from-ci', 'cloud/offer-your-app'],
        },
        {
          label: 'Build',
          items: [
            { label: 'Overview', slug: 'build' },
            {
              label: 'Get started',
              items: ['build/quickstart', 'build/tutorial', 'build/ship-v2'],
            },
            {
              label: 'How-to guides',
              items: [
                'build/guides',
                'build/guides/collaborative-text',
                'build/guides/events',
                'build/guides/live-views',
                'build/guides/presence',
                'build/guides/cross-instance',
                'build/guides/blobs',
                'build/guides/outbound',
                'build/guides/webhooks',
                'build/guides/connectors',
                'build/guides/timers-and-actions',
                'build/guides/compute-actions',
                'build/guides/files',
                'build/guides/access-control',
                'build/guides/typed-clients',
                'build/guides/calling-your-app',
                'build/guides/frontends',
                'build/guides/updates',
                'build/packaging-signing',
                'build/examples',
                'build/testing',
              ],
            },
            {
              label: 'Reference',
              items: [
                'build/sdk-macros',
                'build/host-functions',
                'build/collections',
                'build/app-abi',
                'build/error-handling',
              ],
            },
            {
              label: 'Deep dives',
              collapsed: true,
              items: [
                'build/migrations',
                'build/gotchas',
              ],
            },
          ],
        },
        {
          // The client SDKs (sdks/clients/*), each in its own group; their docs
          // were separate sites before they moved into core.
          label: 'Clients',
          items: [
            { label: 'Overview', slug: 'clients' },
            {
              label: 'mero-js (TypeScript)',
              collapsed: true,
              items: [
                { label: 'Overview', slug: 'clients/mero-js' },
                { label: 'Get started', items: ['clients/mero-js/get-started/quickstart', 'clients/mero-js/get-started/authentication'] },
                { label: 'Understand', items: ['clients/mero-js/understand/system-overview', 'clients/mero-js/understand/glossary'] },
                { label: 'Guides', items: ['clients/mero-js/guides/apps', 'clients/mero-js/guides/organizations', 'clients/mero-js/guides/user-approvals', 'clients/mero-js/guides/sealed-transport', 'clients/mero-js/guides/bundling-and-runtimes', 'clients/mero-js/guides/confidential-kv'] },
                { label: 'Reference', items: ['clients/mero-js/reference/client', 'clients/mero-js/reference/error-model', 'clients/mero-js/reference/migrating-from-v1'] },
              ],
            },
            {
              label: 'mero-py (Python)',
              collapsed: true,
              items: [
                { label: 'Overview', slug: 'clients/mero-py' },
                { label: 'Get started', items: ['clients/mero-py/get-started/installation', 'clients/mero-py/get-started/quickstart', 'clients/mero-py/get-started/concepts'] },
                { label: 'Reference', items: ['clients/mero-py/reference/client', 'clients/mero-py/reference/methods', 'clients/mero-py/reference/errors'] },
                { label: 'Guides', items: ['clients/mero-py/guides/migration', 'clients/mero-py/guides/updates-and-public-links', 'clients/mero-py/guides/confidential-kv'] },
              ],
            },
            {
              label: 'mero-swift (Swift)',
              collapsed: true,
              items: [
                { label: 'Overview', slug: 'clients/mero-swift' },
                { label: 'Get started', items: ['clients/mero-swift/get-started/quickstart', 'clients/mero-swift/get-started/authentication'] },
                { label: 'Guides', items: ['clients/mero-swift/guides/calls-and-events', 'clients/mero-swift/guides/app-session', 'clients/mero-swift/guides/consent', 'clients/mero-swift/guides/sealed-transport', 'clients/mero-swift/guides/tee-trust', 'clients/mero-swift/guides/agent-gate'] },
                { label: 'Reference', items: ['clients/mero-swift/reference/calimero-client', 'clients/mero-swift/reference/error-model'] },
              ],
            },
            {
              label: 'mero-kotlin (Kotlin)',
              collapsed: true,
              items: [
                { label: 'Overview', slug: 'clients/mero-kotlin' },
                { label: 'Get started', items: ['clients/mero-kotlin/get-started/quickstart', 'clients/mero-kotlin/get-started/authentication'] },
                { label: 'Understand', items: ['clients/mero-kotlin/understand/system-overview', 'clients/mero-kotlin/understand/glossary'] },
                { label: 'Guides', items: ['clients/mero-kotlin/guides/apps', 'clients/mero-kotlin/guides/organizations', 'clients/mero-kotlin/guides/user-approvals', 'clients/mero-kotlin/guides/app-session', 'clients/mero-kotlin/guides/sealed-transport', 'clients/mero-kotlin/guides/agent-gate'] },
                { label: 'Reference', items: ['clients/mero-kotlin/reference/client', 'clients/mero-kotlin/reference/error-model', 'clients/mero-kotlin/reference/migrating-from-0x'] },
              ],
            },
          ],
        },
        {
          label: 'Operate',
          items: [
            { label: 'Overview', slug: 'operate' },
            { label: 'Get started', items: ['operate/install'] },
            {
              label: 'Guides',
              items: [
                'operate/deployment',
                'operate/networking',
                'operate/security',
                'operate/observability',
                'operate/troubleshooting',
                'operate/runbooks',
                'operate/plain-http',
              ],
            },
            {
              label: 'Reference',
              items: [
                'operate/merod',
                'operate/meroctl',
                'operate/config',
                { label: 'Node API', slug: 'operate/admin-api' },
                { label: 'Node API (OpenAPI)', slug: 'operate/api-reference' },
                { label: 'Authentication', slug: 'operate/auth' },
                'operate/compatibility',
              ],
            },
          ],
        },
        {
          label: 'Protocol Reference',
          items: [
            // Ordered top-to-bottom by "what you most need to know first",
            // each part one level deeper than the last (see overview).
            { label: 'Overview', slug: 'protocol/overview' },
            {
              label: 'The model',
              items: ['protocol/concepts', 'protocol/system-group', 'protocol/replication'],
            },
            {
              label: 'The call path',
              items: ['protocol/execution', 'protocol/write-path', 'protocol/reads'],
            },
            {
              label: 'Trust',
              items: [
                'protocol/networking',
                'protocol/tee-attestation',
                'protocol/encryption',
                'protocol/key-rotation',
                'protocol/security-model',
                'protocol/secrets',
                'protocol/inbound',
              ],
            },
            {
              label: 'People & authority',
              items: [
                'protocol/identities',
                'protocol/sessions-and-authority',
                'protocol/authorship',
                'protocol/organizations',
                'protocol/governance',
                'protocol/consent-page',
                'protocol/operator',
              ],
            },
            {
              label: 'Apps',
              items: [
                'protocol/packages',
                'protocol/mpk-format',
                'protocol/instance-lifecycle',
                'protocol/upgrades',
                'protocol/xcall',
                'protocol/blobs',
                'protocol/compute-actions',
                'protocol/presence',
              ],
            },
            {
              label: 'Reference',
              collapsed: true,
              items: [
                'protocol/storage',
                'protocol/limits',
                'protocol/glossary',
              ],
            },
          ],
        },
        {
          label: 'Contribute',
          items: [
            { label: 'Overview', slug: 'contribute' },
            {
              label: 'Orientation',
              items: ['contribute/architecture', 'contribute/crate-guide'],
            },
            {
              label: 'Working on core',
              items: ['contribute/development', 'contribute/testing', 'contribute/docs', 'contribute/openapi'],
            },
          ],
        },
      ],
    }),
  ],
});
