import { defineConfig, devices, type ReporterDescription } from '@playwright/test';

const reporters: ReporterDescription[] = [
  ['html', { open: 'never', outputFolder: 'playwright-report' }],
  ['json', { outputFile: 'test-results/e2e-results.json' }],
  ['junit', { outputFile: 'test-results/e2e-junit.xml' }],
];

if (process.env.CI) {
  reporters.push(['list'], ['github']);
}

export default defineConfig({
  testDir: './e2e',
  timeout: 15 * 60 * 1000, // 15 minutes for slow CI runners doing long downloads
  fullyParallel: false,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 2 : 0,
  workers: 1, // Must be 1 because Tauri single-instance plugin prevents multiple instances
  reporter: reporters,
  use: {
    actionTimeout: 30_000,
    screenshot: 'only-on-failure',
    trace: 'on-first-retry',
  },
  projects: [
    {
      name: 'chromium',
      use: { ...devices['Desktop Chrome'] },
    },
  ],
});
