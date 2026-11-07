import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';

// The build is embedded in the cairn binary (src/ui.rs), so it emits fixed names:
// dist/index.html, dist/app.js, dist/app.css. No inline scripts: the page's CSP forbids them.
export default defineConfig({
  plugins: [react(), tailwindcss()],
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    modulePreload: false,
    cssCodeSplit: false,
    rolldownOptions: {
      output: { entryFileNames: 'app.js', chunkFileNames: 'app-[name].js', assetFileNames: 'app.[ext]' },
    },
  },
  // `npm run dev` against a running `cairn ui`; reads work, writes need the page token.
  server: { proxy: { '/api': { target: 'http://127.0.0.1:7878', changeOrigin: true } } },
});
