import { defineConfig } from 'astro/config';

export default defineConfig({
  site: 'https://clipvaz.github.io',
  base: '/clipvaz-win',
  compressHTML: true,
  build: {
    inlineStylesheets: 'always',
  },
});
