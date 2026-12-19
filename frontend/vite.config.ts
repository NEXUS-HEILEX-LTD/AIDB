import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// https://vite.dev/config/
export default defineConfig({
  plugins: [react()],
  server: {
    // src/api/client.ts calls /api on the page's origin; forward it to a local `aidb start`
    // (127.0.0.1:8080 by default). `vite preview` inherits this proxy.
    proxy: {
      '/api': 'http://127.0.0.1:8080',
    },
  },
})
