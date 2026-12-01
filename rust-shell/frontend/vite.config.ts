import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import { fileURLToPath } from 'node:url';

const cacheDir = fileURLToPath(new URL('../target/vite', import.meta.url));

export default defineConfig({
  // npm ci replaces node_modules. Keep the live dev server's optimized modules
  // outside that tree so packaging/test installs cannot invalidate its URLs.
  cacheDir,
  plugins: [svelte()],
  build: { assetsDir: '_sandstorm/viewer/assets', rollupOptions: { input: { shell: 'index.html', standalone: 'standalone.html' } } },
  server: {
    host: '127.0.0.1',
    port: Number(process.env.RUST_SHELL_DEV_PORT || 5173),
    strictPort: true,
    hmr: { path: '/__vite_hmr' },
    fs: { strict: true, allow: [fileURLToPath(new URL('.', import.meta.url)), cacheDir] },
  },
});
