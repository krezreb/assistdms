import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

export default defineConfig({
  plugins: [vue()],
  // `cargo run -- serve` listens on 127.0.0.1:8080 by default.
  server: { proxy: { '/api': 'http://127.0.0.1:8080' } },
})
