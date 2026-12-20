import { test, expect, resolveSafePath, invokeTauri } from './fixtures';
import fs from 'fs';
import { writeMockPng } from './fixtures/mock-assets';

test.describe.serial('Screenshots Management & Appearance Background (E2E)', () => {
  const instA = 'E2E_Shot_Alpha';
  const instB = 'E2E_Shot_Beta';
  const shotA1 = '2026-12-01_10.00.00.png';
  const shotB1 = '2026-12-02_11.30.00.png';
  const renamedStem = 'e2e_renamed_shot';
  const renamedFile = `${renamedStem}.png`;

  test('1. Seed screenshots across two instances and browse in ScreenshotsView', async ({ page, e2eTempDir }) => {
    for (const [id, shotName, color] of [
      [instA, shotA1, [40, 180, 120] as [number, number, number]],
      [instB, shotB1, [80, 120, 220] as [number, number, number]],
    ] as const) {
      const instDir = resolveSafePath(e2eTempDir, '.minecraft', 'versions', id);
      fs.mkdirSync(instDir, { recursive: true });
      fs.writeFileSync(
        resolveSafePath(instDir, `${id}.json`),
        JSON.stringify({ id, inheritsFrom: '1.20.1', libraries: [] }),
      );
      fs.writeFileSync(
        resolveSafePath(instDir, 'dlml.json'),
        JSON.stringify({ name: id, mcVersion: '1.20.1', loaderType: 'Vanilla', status: 'ready' }),
      );
      writeMockPng(resolveSafePath(instDir, 'screenshots', shotName), 32, 32, color);
    }

    // Open Screenshots center
    await page.locator('a[href="/"]').first().click({ timeout: 10000 });
    await page.locator('a[href="/screenshots"]').first().click({ timeout: 10000 });

    await expect(page.getByTestId('screenshots-refresh-btn')).toBeVisible({ timeout: 10000 });
    await page.getByTestId('screenshots-refresh-btn').click();

    await expect(page.getByText(shotA1).first()).toBeVisible({ timeout: 15000 });
    await expect(page.getByText(shotB1).first()).toBeVisible({ timeout: 15000 });

    // Verify list & thumbnail IPCs
    const items = await invokeTauri<Array<{ instanceId: string; filename: string }>>(page, 'list_screenshots', {
      instanceId: null,
    });
    expect(items.length).toBeGreaterThanOrEqual(2);

    const thumbPath = await invokeTauri<string>(page, 'get_screenshot_thumbnail', {
      instanceId: instA,
      filename: shotA1,
    });
    expect(thumbPath).toBeTruthy();
    expect(fs.existsSync(thumbPath)).toBe(true);
  });

  test('2. Favorite toggle, Lightbox preview, rename, copy & filter', async ({ page, e2eTempDir }) => {
    // Toggle favorite via IPC & verify filter button
    await invokeTauri(page, 'set_screenshot_favorite', {
      instanceId: instA,
      filename: shotA1,
      favorite: true,
    });
    await page.getByTestId('screenshots-refresh-btn').click();
    await page.getByTestId('screenshots-favorites-filter').click();
    await expect(page.getByText(shotA1).first()).toBeVisible({ timeout: 10000 });
    await expect(page.getByText(shotB1)).toHaveCount(0, { timeout: 5000 });

    // Unfilter favorites
    await page.getByTestId('screenshots-favorites-filter').click();
    await expect(page.getByText(shotB1).first()).toBeVisible({ timeout: 10000 });

    // Open Lightbox on shotA1 and navigate with Escape to close
    await page.getByText(shotA1).first().click();
    await page.waitForTimeout(300);
    await page.keyboard.press('ArrowRight');
    await page.waitForTimeout(200);
    await page.keyboard.press('Escape');

    // Rename screenshot & verify on disk
    await invokeTauri(page, 'rename_screenshot', {
      instanceId: instA,
      oldFilename: shotA1,
      newStem: renamedStem,
    });
    const renamedPath = resolveSafePath(e2eTempDir, '.minecraft', 'versions', instA, 'screenshots', renamedFile);
    expect(fs.existsSync(renamedPath)).toBe(true);

    // Copy screenshot to clipboard
    await invokeTauri(page, 'copy_screenshot_to_clipboard', {
      instanceId: instA,
      filename: renamedFile,
    });

    await page.getByTestId('screenshots-refresh-btn').click();
    await expect(page.getByText(renamedFile).first()).toBeVisible({ timeout: 10000 });
  });

  test('3. Set screenshot as launcher background, tune style in Appearance & reset (isolated appDataDir)', async ({ page, appDataDir }) => {
    const bgState = await invokeTauri<{ mode: string; imageFile: string | null }>(page, 'set_screenshot_as_background', {
      instanceId: instA,
      filename: renamedFile,
    });
    expect(bgState.mode).toBe('custom');
    expect(bgState.imageFile).toBeTruthy();

    // Ensure background file landed inside E2E isolated appDataDir, NOT host %APPDATA%
    const bgConfigPath = resolveSafePath(appDataDir, 'background.json');
    expect(fs.existsSync(bgConfigPath)).toBe(true);

    // Navigate to Settings -> Appearance
    await page.locator('a[href="/settings"]').first().click({ timeout: 10000 });
    const appearanceTab = page.locator('[role="tab"]:has-text("外观"), [role="tab"]:has-text("Appearance")').first();
    await appearanceTab.click({ timeout: 5000 });

    const loadedBg = await invokeTauri<{ mode: string; blurPx: number }>(page, 'get_launcher_background');
    expect(loadedBg.mode).toBe('custom');

    // Update blur & opacity style
    const styledBg = await invokeTauri<{ blurPx: number; overlayOpacity: number | null; fit: string }>(
      page,
      'update_launcher_background_style',
      { blurPx: 12, overlayOpacity: 40, fit: 'contain' },
    );
    expect(styledBg.blurPx).toBe(12);
    expect(styledBg.overlayOpacity).toBe(40);
    expect(styledBg.fit).toBe('contain');

    // Reset background to default
    const resetBg = await invokeTauri<{ mode: string; imageFile: string | null }>(
      page,
      'reset_launcher_background',
      { resetStyle: true },
    );
    expect(resetBg.mode).toBe('default');
    expect(resetBg.imageFile).toBeNull();
  });

  test('4. Instance screenshots tab & delete cleanup', async ({ page, e2eTempDir }) => {
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });
    await page.getByText(instA).first().click();

    const shotTab = page.locator('[role="tab"]:has-text("截图"), button:has-text("截图"), [role="tab"]:has-text("Screenshot"), button:has-text("Screenshot")').first();
    await shotTab.click({ timeout: 5000 });
    await expect(page.getByText(renamedFile).first()).toBeVisible({ timeout: 10000 });

    // Delete screenshots via IPC & verify disk removal
    await invokeTauri(page, 'delete_screenshots', {
      items: [
        { instanceId: instA, filename: renamedFile },
        { instanceId: instB, filename: shotB1 },
      ],
    });
    expect(fs.existsSync(resolveSafePath(e2eTempDir, '.minecraft', 'versions', instA, 'screenshots', renamedFile))).toBe(false);
    expect(fs.existsSync(resolveSafePath(e2eTempDir, '.minecraft', 'versions', instB, 'screenshots', shotB1))).toBe(false);

    // Cleanup temporary instances
    await invokeTauri(page, 'delete_instance', { versionId: instA });
    await invokeTauri(page, 'delete_instance', { versionId: instB });
  });
});
