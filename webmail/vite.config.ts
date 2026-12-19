/// <reference types="vitest/config" />
import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

// Served by exmail at /mail/ (crates/ex-webmail). `/mail/assets/` is reserved for the owner's files
// (`[webmail] assets_dir`), so the bundle's own files go to `/mail/static/`.
export default defineConfig({
  base: '/mail/',
  plugins: [react()],
  build: {
    assetsDir: 'static',
    // The CSP allows scripts from this origin only: never inline anything into index.html.
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
    chunkSizeWarningLimit: 2048,
  },
  server: {
    // `npm run dev`: forward the API to a running exmail (EXMAIL_URL, default https://127.0.0.1:18443).
    proxy: {
      '/mail/api': { target: process.env.EXMAIL_URL ?? 'https://127.0.0.1:18443', secure: false, changeOrigin: false },
    },
  },
  test: {
    include: ['src/**/*.test.ts', 'src/**/*.test.tsx'],
    environment: 'node',
  },
});
