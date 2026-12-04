import { defineConfig } from '@playwright/test';

/**
 * WS-6 browser checks: the four views in real Chromium against the mock backend.
 * Run with `npx playwright test -c tests/e2e/ws6`. The dev server uses its own port so it never
 * collides with `npm run dev` (1420); Playwright starts it and stops it again.
 */
export default defineConfig({
  testDir: '.',
  timeout: 60_000,
  workers: 1,
  reporter: 'list',
  outputDir: '../../../test-results/ws6',
  use: { baseURL: 'http://localhost:1432' },
  webServer: { command: 'npx vite --port 1432 --strictPort', url: 'http://localhost:1432', cwd: '../../..', reuseExistingServer: true, timeout: 90_000 },
});
