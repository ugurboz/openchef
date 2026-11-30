// The OpenChef site. Served from GitHub Pages at /openchef until the project has its own
// domain (D-042): moving it is a change of `site` and `base` here and nothing else,
// because every link in the content is relative.
import starlight from '@astrojs/starlight';
import { defineConfig } from 'astro/config';
import starlightLinksValidator from 'starlight-links-validator';

export default defineConfig({
  site: 'https://ugurboz.github.io',
  base: '/openchef',
  trailingSlash: 'always',
  integrations: [
    starlight({
      title: 'OpenChef',
      description:
        'A local orchestrator for AI coding agents: plan, verify and review across Claude Code, Codex and Antigravity.',
      logo: { src: './src/assets/logo.svg', replacesTitle: false },
      favicon: '/favicon.svg',
      social: [
        { icon: 'github', label: 'GitHub', href: 'https://github.com/ugurboz/openchef' },
      ],
      editLink: { baseUrl: 'https://github.com/ugurboz/openchef/edit/main/site/' },
      lastUpdated: true,
      customCss: ['./src/styles/custom.css'],
      plugins: [starlightLinksValidator({ errorOnRelativeLinks: false })],
      sidebar: [
        {
          label: 'Start here',
          items: [
            { label: 'Install', slug: 'start/install' },
            { label: 'Quickstart', slug: 'start/quickstart' },
          ],
        },
        {
          label: 'Concepts',
          items: [
            { label: 'How OpenChef works', slug: 'concepts/how-it-works' },
            { label: 'Pools, agents and routing', slug: 'concepts/routing' },
            { label: 'Worktrees and modes', slug: 'concepts/workspaces' },
            { label: 'Review and debate', slug: 'concepts/review' },
            { label: 'Quota', slug: 'concepts/quota' },
          ],
        },
        {
          label: 'Guides',
          items: [
            { label: 'Configuration', slug: 'guides/configuration' },
            { label: 'Permissions', slug: 'guides/permissions' },
            { label: 'Sandbox', slug: 'guides/sandbox' },
          ],
        },
        {
          label: 'Reference',
          items: [
            { label: 'CLI', slug: 'reference/cli' },
            { label: 'Security model', slug: 'reference/security' },
          ],
        },
      ],
    }),
  ],
});
