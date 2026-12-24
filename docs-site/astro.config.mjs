// @ts-check
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

// https://astro.build/config
export default defineConfig({
  site: 'https://0bserver07.github.io',
  base: '/staxtrace',
  integrations: [
    starlight({
      title: 'staxtrace',
      favicon: '/favicon.ico',
      description: 'The local observability for your coding agents. Search, replay, and analyse every session, all offline. Starts with Claude Code.',
      social: [
        { icon: 'github', label: 'GitHub', href: 'https://github.com/0bserver07/staxtrace' },
      ],
      editLink: {
        baseUrl: 'https://github.com/0bserver07/staxtrace/edit/main/docs-site/',
      },
      sidebar: [
        {
          label: 'Getting started',
          items: [
            { label: 'Installation', link: '/installation/' },
          ],
        },
        {
          label: 'Reference',
          items: [
            { label: 'CLI', link: '/cli-reference/' },
            { label: 'HTTP API', link: '/api-reference/' },
          ],
        },
        {
          label: 'Guides',
          items: [
            { label: 'Development', link: '/dev-guide/' },
            { label: 'Tests', link: '/tests/' },
          ],
        },
        {
          label: 'Internals',
          items: [
            { label: 'The store', link: '/internals/store/' },
            { label: "Claude Code's logs", link: '/internals/logs/' },
            { label: 'Performance', link: '/internals/performance/' },
          ],
        },
      ],
    }),
  ],
});
