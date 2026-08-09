import { defineConfig, loadEnv } from 'vite'
import react from '@vitejs/plugin-react'

// https://vite.dev/config/
export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, process.cwd(), '')
  const gatewayUrl = env.VITE_REVUE_HUB_GATEWAY_URL ?? 'http://127.0.0.1:3000'

  return {
    base: '/admin/',
    plugins: [react()],
    server: {
      proxy: {
        '/admin/api': {
          target: gatewayUrl,
          changeOrigin: false,
        },
      },
    },
    test: {
      environment: 'jsdom',
      globals: true,
      setupFiles: './src/test/setup.ts',
    },
  }
})
