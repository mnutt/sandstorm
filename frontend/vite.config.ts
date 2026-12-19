import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import { brotliCompressSync, constants, gzipSync } from 'node:zlib';
import { createHash } from 'node:crypto';
import { fileURLToPath } from 'node:url';

const cacheDir = fileURLToPath(new URL('../target/vite', import.meta.url));
const assetsDir = '_sandstorm/viewer/assets';

export default defineConfig(({ mode }) => ({
  // npm ci replaces node_modules. Keep the live dev server's optimized modules
  // outside that tree so packaging/test installs cannot invalidate its URLs.
  cacheDir,
  plugins: [svelte(), {
    name: 'sandstorm-setup-route',
    configureServer(server) {
      server.middlewares.use((req, _res, next) => {
        const path = req.url?.split('?')[0];
        if (path === '/setup' || /^\/setup\/token\/[^/]+$/.test(path ?? '')) req.url = '/setup.html';
        next();
      });
    },
  }, {
    name: 'sandstorm-shell-build',
    apply: 'build',
    enforce: 'post',
    generateBundle: {
      order: 'post',
      handler(_, bundle) {
        // Both builds emit fingerprinted assets. Keep originals for identity requests.
        for (const [name, output] of Object.entries(bundle)) {
          if (!/\.(js|css|svg)$/.test(name)) continue;
          const data = output.type === 'chunk' ? output.code : output.source;
          const br = brotliCompressSync(data, { params: { [constants.BROTLI_PARAM_QUALITY]: 6 } });
          this.emitFile({ type: 'asset', fileName: name + '.br', source: br });
          this.emitFile({ type: 'asset', fileName: name + '.gz', source: gzipSync(data) });
        }

        const index = bundle['index.html'];
        if (index?.type !== 'asset' || typeof index.source !== 'string') return;
        // Vite's production HTML references content-hashed JS and stylesheet entries.
        // Include the chunk names so a changed lazy import also changes the ID.
        const id = createHash('sha256').update(index.source)
          .update(JSON.stringify(Object.keys(bundle).sort())).digest('hex');
        index.source = index.source.replace('</head>', `<meta name="sandstorm-ui-build" content="${id}">\n  </head>`);
        this.emitFile({ type: 'asset', fileName: 'shell-build-id.txt', source: id });
      },
    },
  }],
  // Build the viewer in a separate module graph so it can drop the main Shell RPC bindings.
  // Only the first pass cleans dist and copies public files.
  build: {
    assetsDir,
    emptyOutDir: mode !== 'standalone',
    copyPublicDir: mode !== 'standalone',
    rollupOptions: {
      input: mode === 'standalone' ? 'standalone.html' : { shell: 'index.html', setup: 'setup.html', grainInstall: 'src/grain-install.js' },
      output: {
        // The worker serves its own HTML and needs a stable module URL in dev and production.
        entryFileNames: chunk => chunk.name === 'grainInstall' ? 'src/grain-install.js' : assetsDir + '/[name]-[hash].js',
        // Rollup names the shared Svelte runtime after the shared stylesheet.
        chunkFileNames: chunk => `${assetsDir}/${chunk.name === 'styles' ? 'runtime' : '[name]'}-[hash].js`,
      },
    },
  },
  server: {
    host: '127.0.0.1',
    port: Number(process.env.RUST_SHELL_DEV_PORT || 5173),
    strictPort: true,
    hmr: { path: '/__vite_hmr' },
    fs: { strict: true, allow: [fileURLToPath(new URL('.', import.meta.url)), cacheDir] },
  },
}));
