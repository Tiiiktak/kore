import path from 'node:path'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import { viteSingleFile } from 'vite-plugin-singlefile'
import { defineConfig } from 'vite'

const DAEMON = process.env.KORE_DAEMON_URL || 'http://127.0.0.1:8198'

export default defineConfig({
  plugins: [react(), tailwindcss(), viteSingleFile()],
  resolve: {
    alias: {
      '@': path.resolve(import.meta.dirname, './src'),
    },
  },
  server: {
    host: true,
    port: 8291,
    strictPort: false,
    allowedHosts: true,
    proxy: {
      '/api': { target: DAEMON, changeOrigin: true },
      '/ws': { target: DAEMON, changeOrigin: true, ws: true },
      '/healthz': { target: DAEMON, changeOrigin: true },
      '/pair': { target: DAEMON, changeOrigin: true },
      '/s': { target: DAEMON, changeOrigin: true },
    },
  },
  build: {
    outDir: 'dist',
    assetsInlineLimit: 100_000_000,
    cssCodeSplit: false,
  },
})
