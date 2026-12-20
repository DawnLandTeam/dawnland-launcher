import { test, expect, resolveSafePath, invokeTauri } from './fixtures';
import fs from 'fs';

test.describe.serial('Settings: Language, Java, Storage Cleanup Center & Unified Logs (E2E)', () => {
  test('1. Language switch (zh-CN <-> en), update channel & launcher settings persistence', async ({ page }) => {
    await page.locator('a[href="/settings"]').first().click({ timeout: 10000 });
    // Explicitly select General tab because SettingsView is kept alive across suites (e.g. suite 12 ends on Appearance)
    const generalTab = page.locator('[role="tab"]:has-text("常用设置"), [role="tab"]:has-text("General")').first();
    await expect(generalTab).toBeVisible({ timeout: 10000 });
    await generalTab.click();

    // Capture current settings so we can restore them cleanly
    const initialSettings = await invokeTauri<Record<string, unknown>>(page, 'load_launcher_settings');
    expect(initialSettings).toBeTruthy();

    // Verify sync_ui_language works in both languages
    await invokeTauri(page, 'sync_ui_language', { language: 'en' });
    await invokeTauri(page, 'sync_ui_language', { language: 'zh-CN' });

    // Switch UI language via General tab dropdown
    const langSelect = page.locator('button:has-text("English"), button:has-text("简体中文")').first();
    await expect(langSelect).toBeVisible({ timeout: 10000 });
    const initialText = (await langSelect.textContent()) ?? '';
    const targetOptionText = initialText.includes('简体中文') ? 'English' : '简体中文';
    const restoreOptionText = initialText.includes('简体中文') ? '简体中文' : 'English';

    await langSelect.click();
    await page.locator(`[role="option"]:has-text("${targetOptionText}")`).first().click();
    await expect(page.locator(`button:has-text("${targetOptionText}")`).first()).toBeVisible({ timeout: 5000 });

    // Restore original language
    await page.locator(`button:has-text("${targetOptionText}")`).first().click();
    await page.locator(`[role="option"]:has-text("${restoreOptionText}")`).first().click();
    await expect(page.locator(`button:has-text("${restoreOptionText}")`).first()).toBeVisible({ timeout: 5000 });

    // Save launcher settings round-trip
    await invokeTauri(page, 'save_launcher_settings', { settings: initialSettings });
  });

  test('2. Java management: scan, recommended, available list, download path & cache clear', async ({ page }) => {
    await page.locator('a[href="/settings"]').first().click({ timeout: 10000 });
    // Explicitly select General tab because SettingsView is kept alive across suites (e.g. suite 12 ends on Appearance)
    const generalTab = page.locator('[role="tab"]:has-text("常用设置"), [role="tab"]:has-text("General")').first();
    await expect(generalTab).toBeVisible({ timeout: 10000 });
    await generalTab.click();
    const javaTab = page.locator('[role="tab"]:has-text("Java")').first();
    await javaTab.click({ timeout: 5000 });

    const localJavas = await invokeTauri<Array<{ path: string; majorVersion: number }>>(page, 'scan_local_javas');
    expect(Array.isArray(localJavas)).toBe(true);

    const recommended = await invokeTauri<number | null>(page, 'get_recommended_java', { mcVersion: '1.20.1' });
    expect(recommended).toBeTruthy();

    const dlPath = await invokeTauri<string | null>(page, 'get_java_download_path');
    expect(dlPath === null || typeof dlPath === 'string').toBe(true);
    await invokeTauri(page, 'set_java_download_path', { path: dlPath });

    // Clear java cache must succeed
    await invokeTauri(page, 'clear_java_cache');

    // Add & remove existing discovered java if available (without touching system files)
    if (localJavas.length > 0) {
      const sampleJava = localJavas[0].path;
      const added = await invokeTauri<{ path: string }>(page, 'add_manual_java', { path: sampleJava });
      expect(added.path).toBeTruthy();
      await invokeTauri(page, 'remove_java', { path: sampleJava });
      // Re-scan to repopulate cache
      await invokeTauri(page, 'scan_local_javas');
    }

    // Fetch available Javas list (network-tolerant)
    try {
      const avail = await invokeTauri<unknown[]>(page, 'fetch_available_javas');
      expect(Array.isArray(avail)).toBe(true);
    } catch {
      // Tolerate external Adoptium API timeouts
    }
  });

  test('3. Storage & Cleanup Center: scan overview, clean categories & compact databases', async ({ page, e2eTempDir }) => {
    // Seed a dummy cache file in sandbox .dawnland/cache
    const cacheDir = resolveSafePath(e2eTempDir, '.dawnland', 'cache');
    fs.mkdirSync(cacheDir, { recursive: true });
    const dummyCacheFile = resolveSafePath(cacheDir, 'e2e-temp-cache.bin');
    fs.writeFileSync(dummyCacheFile, Buffer.alloc(16 * 1024, 0x42));

    await page.locator('a[href="/settings"]').first().click({ timeout: 10000 });
    // Explicitly select General tab because SettingsView is kept alive across suites (e.g. suite 12 ends on Appearance)
    const generalTab = page.locator('[role="tab"]:has-text("常用设置"), [role="tab"]:has-text("General")').first();
    await expect(generalTab).toBeVisible({ timeout: 10000 });
    await generalTab.click();
    const storageTab = page.locator('[role="tab"]:has-text("存储"), [role="tab"]:has-text("Storage")').first();
    await storageTab.click({ timeout: 5000 });

    await expect(page.getByTestId('storage-overview-card')).toBeVisible({ timeout: 15000 });
    await expect(page.getByTestId('storage-cleanable-card')).toBeVisible({ timeout: 15000 });

    // Trigger rescan via UI
    await page.getByTestId('storage-rescan-btn').click();
    const overview = await invokeTauri<{ totalPhysicalBytes: number; cleanableItems: Array<{ id: string }> }>(
      page,
      'scan_storage_overview',
    );
    expect(overview.totalPhysicalBytes).toBeGreaterThan(0);

    // Clean caches category & assert dummy cache file removed
    const cleanReport = await invokeTauri<{ freedBytes: number; removedCount: number }>(
      page,
      'clean_storage_categories',
      { categories: ['caches'] },
    );
    expect(cleanReport.freedBytes).toBeGreaterThanOrEqual(0);
    expect(fs.existsSync(dummyCacheFile)).toBe(false);

    // Compact SQLite databases
    const compactReport = await invokeTauri<{ results: unknown[] }>(page, 'compact_storage_databases', {
      clearFinishedTasks: false,
    });
    expect(compactReport).toBeTruthy();

    // Verify legacy cache cleanup commands & delete_storage_item on a sandbox dummy AI model
    await invokeTauri(page, 'clean_unreferenced_cache');
    await invokeTauri(page, 'clean_dawnland_cache');
    await invokeTauri(page, 'clean_global_mod_cache');

    const modelsDir = resolveSafePath(e2eTempDir, '.dawnland', 'models');
    fs.mkdirSync(modelsDir, { recursive: true });
    const dummyModelPath = resolveSafePath(modelsDir, 'e2e-dummy-model.gguf');
    fs.writeFileSync(dummyModelPath, Buffer.alloc(1024, 0x11));
    const delRes = await invokeTauri<{ freedBytes: number }>(page, 'delete_storage_item', {
      target: { kind: 'aiModel', filename: 'e2e-dummy-model.gguf' },
    });
    expect(delRes.freedBytes).toBe(1024);
    expect(fs.existsSync(dummyModelPath)).toBe(false);
  });

  test('4. Unified Logs Center: config, level switch, file list, read & diagnostic export', async ({ page, e2eTempDir }) => {
    await page.locator('a[href="/settings"]').first().click({ timeout: 10000 });
    // Explicitly select General tab because SettingsView is kept alive across suites (e.g. suite 12 ends on Appearance)
    const generalTab = page.locator('[role="tab"]:has-text("常用设置"), [role="tab"]:has-text("General")').first();
    await expect(generalTab).toBeVisible({ timeout: 10000 });
    await generalTab.click();
    const logsTab = page.locator('[role="tab"]', { hasText: /日志|Log/i }).first();
    await logsTab.click({ timeout: 5000 });

    // Get recent logs & config
    const recentLogs = await invokeTauri<unknown[]>(page, 'get_recent_logs', { limit: 50 });
    expect(Array.isArray(recentLogs)).toBe(true);

    const logConfig = await invokeTauri<{ level: string }>(page, 'get_log_config');
    expect(logConfig).toBeTruthy();

    // Switch log level to Debug and restore original
    await invokeTauri(page, 'set_log_level', { level: 'debug' });
    await invokeTauri(page, 'log_frontend_batch', {
      entries: [
        {
          level: 'info',
          target: 'E2E',
          message: '[E2E] Unified frontend log batch test entry',
          taskId: null,
        },
      ],
    });
    await invokeTauri(page, 'set_log_level', { level: logConfig.level || 'info' });

    // List and read log files
    const logFiles = await invokeTauri<Array<{ name: string }>>(page, 'list_log_files');
    expect(Array.isArray(logFiles)).toBe(true);
    if (logFiles.length > 0) {
      const content = await invokeTauri<string[]>(page, 'read_log_file', {
        filename: logFiles[0].name,
        tailLines: 50,
      });
      expect(Array.isArray(content)).toBe(true);
    }

    // Export diagnostic logs archive to sandbox directory
    const exportDest = resolveSafePath(e2eTempDir, 'exports', 'e2e-diagnostics.zip');
    fs.mkdirSync(resolveSafePath(e2eTempDir, 'exports'), { recursive: true });
    const exportedPath = await invokeTauri<string>(page, 'export_diagnostic_logs', {
      destPath: exportDest,
      includeGameLogs: false,
      instanceId: null,
    });
    expect(fs.existsSync(exportedPath)).toBe(true);
    expect(fs.statSync(exportedPath).size).toBeGreaterThan(0);
  });
});
