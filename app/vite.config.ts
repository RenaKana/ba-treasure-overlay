import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// https://vitejs.dev/config/
export default defineConfig({
  plugins: [react()],
  // Never include old calculator assets left under public/ by earlier builds.
  publicDir: 'desktop-public',
  // Tauri watches Rust itself. Windows locks Cargo's build scripts while they run.
  server: { watch: { ignored: ['**/src-tauri/**', '**/target/**'] } },
})
