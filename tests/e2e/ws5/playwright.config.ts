import { defineConfig } from '@playwright/test';

/**
 * WS-5 browser checks against the mock backend. Run from the repo root:
 *   npx playwright test -c tests/e2e/ws5
 * Starts its own dev server on port 1431 (1420 belongs to `tauri dev`).
 */
export default defineConfig({
  testDir: '.',
  outputDir: '../../../test-results/ws5',
  fullyParallel: true,
  reporter: [['list']],
  use: { baseURL: 'http://localhost:1431', browserName: 'chromium' },
  webServer: {
    command: 'npx vite --port 1431 --strictPort',
    url: 'http://localhost:1431',
    cwd: '../../..',
    reuseExistingServer: true,
    timeout: 60_000,
  },
});
