import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import solidPlugin from 'vite-plugin-solid';

const fromHere = (relativePath: string): string =>
  fileURLToPath(new URL(relativePath, import.meta.url));

export default defineConfig({
  base: './',
  plugins: [solidPlugin()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
  },
  resolve: {
    alias: {
      '@jellyx/ui': fromHere('../../jellyx-smarttv/packages/ui/src/index.ts'),
      '@jellyx/core': fromHere('../../jellyx-smarttv/packages/core/src/index.ts'),
      '@jellyx/jellyfin': fromHere('../../jellyx-smarttv/packages/jellyfin/src/index.ts'),
      '@jellyx/platform': fromHere('../../jellyx-smarttv/packages/platform/src/index.ts'),
    },
  },
  build: {
    target: 'es2020',
    outDir: 'dist',
    emptyOutDir: true,
    sourcemap: false,
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (id.includes('node_modules/solid-js')) {
            return 'vendor-solid';
          }
          if (id.includes('node_modules/@tauri-apps')) {
            return 'vendor-tauri';
          }
          return undefined;
        },
      },
    },
  },
});
