import { test, expect } from './fixtures';

test.describe('Settings & Updater (E2E)', () => {
  test('1. General Settings, Advanced Toggle and Language Select', async ({ page }) => {
    await page.waitForLoadState('domcontentloaded');

    // Navigate to settings
    const settingsNav = page.locator('a[title="设置"], a[title="Settings"], a[href="/settings"]').first();
    await settingsNav.click({ timeout: 10000 });

    // Verify Settings page loaded (Common/General settings tab is selected by default)
    const generalTab = page.locator('[role="tab"]:has-text("常用设置"), [role="tab"]:has-text("General")').first();
    await expect(generalTab).toBeVisible({ timeout: 10000 });

    // Verify language select trigger is visible
    const langSelect = page.locator('button:has-text("English"), button:has-text("简体中文")').first();
    await expect(langSelect).toBeVisible({ timeout: 5000 });

    // Verify global memory slider is visible
    const memorySlider = page.locator('input[type="range"]').first();
    await expect(memorySlider).toBeVisible({ timeout: 5000 });

    // Verify collapsible advanced settings section toggles open and closed
    const advancedToggle = page.getByTestId('settings-advanced-toggle');
    await expect(advancedToggle).toBeVisible({ timeout: 5000 });
    await advancedToggle.click();
    await expect(page.getByTestId('settings-advanced-content')).toBeVisible({ timeout: 5000 });
    await expect(page.getByTestId('settings-instance-inheritance-toggle')).toBeVisible({ timeout: 5000 });
    await advancedToggle.click();
    await expect(page.getByTestId('settings-advanced-content')).not.toBeVisible({ timeout: 5000 });
  });

  test('2. About Tab & Check for Updates prompt with Mock Update Modal', async ({ page, mockBackend }) => {
    mockBackend.setUpdatePayload({
      version: '99.0.0',
      notes: '## E2E Mock Update\n- Simulated update verification',
    });

    try {
      // Navigate to settings if not already there
      const settingsNav = page.locator('a[title="设置"], a[title="Settings"], a[href="/settings"]').first();
      await settingsNav.click({ timeout: 10000 });

      // Switch to "关于" / "About" tab
      const aboutTab = page.locator('[role="tab"]:has-text("关于"), [role="tab"]:has-text("About")').first();
      await aboutTab.click({ timeout: 5000 });

      // Verify About view contents
      await expect(page.locator('h2:has-text("Dawnland Launcher")').first()).toBeVisible({ timeout: 10000 });
      await expect(page.getByTestId('about-update-channel')).toBeVisible({ timeout: 5000 });

      // Check for "Check for Updates" button
      const checkUpdateBtn = page.locator('button:has-text("检查更新"), button:has-text("Check for Updates")').first();
      await expect(checkUpdateBtn).toBeVisible({ timeout: 10000 });

      // Handle alert dialog if one is shown during update check
      page.once('dialog', async (dialog) => {
        await dialog.dismiss().catch(() => {});
      });

      await checkUpdateBtn.click();

      // Verify UpdaterModal pops up with mocked version and notes
      await expect(page.locator('.z-\\[100\\]').getByText('99.0.0').first()).toBeVisible({ timeout: 15000 });
      await expect(page.locator('.z-\\[100\\]').getByText('E2E Mock Update').first()).toBeVisible({ timeout: 5000 });

      // Dismiss update modal
      const dismissUpdateBtn = page.locator(
        '.z-\\[100\\] button:has-text("稍后再说"), .z-\\[100\\] button:has-text("Later"), .z-\\[100\\] button:has-text("Remind Me Later")',
      ).first();
      await dismissUpdateBtn.click({ force: true });
      await dismissUpdateBtn.waitFor({ state: 'hidden', timeout: 5000 });

      await expect(checkUpdateBtn).toBeEnabled({ timeout: 15000 });
    } finally {
      mockBackend.setUpdatePayload(null);
    }
  });
});
