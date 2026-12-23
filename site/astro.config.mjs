// The OpenChef site, hosted on Vercel at the domain root (D-088). Moving it is a change
// of `site` and `base` here and nothing else: content links are relative and the landing
// page builds its links from `import.meta.env.BASE_URL`.
import starlight from '@astrojs/starlight';
import { defineConfig } from 'astro/config';
import starlightLinksValidator from 'starlight-links-validator';

export default defineConfig({
  site: 'https://openchef-agent.vercel.app',
  base: '/',
  trailingSlash: 'always',
  integrations: [
    starlight({
      title: 'OpenChef',
      description:
        'One lead agent for the Claude Code, Codex and Antigravity you already have: it works until the job is done, spends every token well and never stops.',
      logo: { src: './src/assets/logo.svg', replacesTitle: false },
      favicon: '/favicon.svg',
      head: [
        { tag: 'meta', attrs: { property: 'og:image', content: 'https://openchef-agent.vercel.app/landing/social.png' } },
        { tag: 'meta', attrs: { name: 'twitter:card', content: 'summary_large_image' } },
      ],
      social: [
        { icon: 'github', label: 'GitHub', href: 'https://github.com/ugurboz/openchef' },
      ],
      editLink: { baseUrl: 'https://github.com/ugurboz/openchef/edit/main/site/' },
      lastUpdated: true,
      customCss: ['./src/styles/tokens.css', './src/styles/custom.css'],
      defaultLocale: 'root',
      locales: {
        root: { label: 'English', lang: 'en' },
        tr: { label: 'Türkçe' },
        'zh-cn': { label: '简体中文', lang: 'zh-CN' },
        es: { label: 'Español' },
      },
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
