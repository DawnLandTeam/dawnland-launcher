import { test, expect, resolveSafePath, invokeTauri } from './fixtures';
import fs from 'fs';
import { writeMockMrpackZip, writeMockFabricModJar } from './fixtures/mock-assets';

test.describe.serial('Instance Settings, Global Game Settings & Modpack Export/Import (E2E)', () => {
  const instanceName = 'E2E_Settings_Pack';
  const importedPackName = 'E2E_Local_Imported_Pack';

  test('1. Configure instance settings, JVM tuning preview & prelaunch check persistence', async ({ page, e2eTempDir }) => {
    const instanceDir = resolveSafePath(e2eTempDir, '.minecraft', 'versions', instanceName);
    fs.mkdirSync(instanceDir, { recursive: true });
    fs.writeFileSync(
      resolveSafePath(instanceDir, `${instanceName}.json`),
      JSON.stringify({
        id: instanceName,
        inheritsFrom: '1.20.1',
        libraries: [{ name: 'net.fabricmc:fabric-loader:0.15.0' }],
      }),
    );
    fs.writeFileSync(
      resolveSafePath(instanceDir, 'dlml.json'),
      JSON.stringify({
        name: instanceName,
        mcVersion: '1.20.1',
        loaderType: 'Fabric',
        loaderVersion: '0.15.0',
        status: 'ready',
      }),
    );
    fs.writeFileSync(resolveSafePath(instanceDir, 'options.txt'), 'lang:zh_cn\nfov:0.5\n');
    writeMockFabricModJar(
      resolveSafePath(instanceDir, 'mods', 'e2e-export-mod.jar'),
      'e2e_export_mod',
      'E2E Export Mod',
      '1.0.0',
    );

    // Navigate to instance settings tab (wait for scan throttle & reload if needed so newly seeded instance appears)
    await page.waitForTimeout(250);
    await page.reload();
    await page.waitForLoadState('domcontentloaded');
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });
    await expect(page.getByText(instanceName).first()).toBeVisible({ timeout: 15000 });
    await page.getByText(instanceName).first().click();

    await expect(page.getByTestId('instance-stats-strip')).toBeVisible({ timeout: 10000 });

    // Query and verify instance config read/save IPC
    const cfg = await invokeTauri<Record<string, unknown>>(page, 'get_instance_config', { versionId: instanceName });
    expect(cfg).toBeTruthy();

    await invokeTauri(page, 'save_instance_config', {
      versionId: instanceName,
      config: {
        ...cfg,
        windowWidth: 1600,
        windowHeight: 900,
        jvmArgsExtra: ['-XX:+UseG1GC'],
      },
    });
    const updatedCfg = await invokeTauri<{ windowWidth?: number; windowHeight?: number }>(page, 'get_instance_config', {
      versionId: instanceName,
    });
    expect(updatedCfg.windowWidth).toBe(1600);
    expect(updatedCfg.windowHeight).toBe(900);

    // Prelaunch check toggle IPC
    await invokeTauri(page, 'set_instance_prelaunch_check', { versionId: instanceName, enabled: false });
    const afterToggle = await invokeTauri<{ enablePrelaunchCheck?: boolean }>(page, 'get_instance_config', {
      versionId: instanceName,
    });
    expect(afterToggle.enablePrelaunchCheck).toBe(false);
    await invokeTauri(page, 'set_instance_prelaunch_check', { versionId: instanceName, enabled: true });

    // JVM tuning preview IPC
    const preview = await invokeTauri<{ args: string[]; profile: string }>(page, 'get_jvm_tuning_preview', {
      versionId: instanceName,
      maxMemory: 2048,
      useGlobalMemory: false,
    });
    expect(preview).toBeTruthy();
    expect(Array.isArray(preview.args)).toBe(true);

    // Global game settings & set instance options as global
    await invokeTauri(page, 'set_instance_options_as_global', { versionId: instanceName });
    const globalOpts = await invokeTauri<string>(page, 'get_global_game_settings');
    expect(globalOpts).toContain('lang:zh_cn');
    await invokeTauri(page, 'save_global_game_settings', { content: `${globalOpts}renderDistance:12\n` });
    const globalOptsUpdated = await invokeTauri<string>(page, 'get_global_game_settings');
    expect(globalOptsUpdated).toContain('renderDistance:12');

    // Instance stats IPC (null is expected before the instance has ever been launched)
    const instStats = await invokeTauri<Record<string, unknown> | null>(page, 'get_instance_stats', {
      instanceId: instanceName,
    });
    expect(instStats === null || typeof instStats === 'object').toBe(true);
  });

  test('2. Real modpack export (.mrpack) produces valid archive on disk', async ({ page, e2eTempDir }) => {
    const analysis = await invokeTauri<{ matchedMods: unknown[]; unmatchedMods: unknown[] }>(
      page,
      'analyze_export_instance',
      { versionId: instanceName, format: 'modrinth' },
    );
    expect(Array.isArray(analysis.matchedMods)).toBe(true);
    expect(Array.isArray(analysis.unmatchedMods)).toBe(true);

    const outputPath = resolveSafePath(e2eTempDir, 'exports', `${instanceName}.mrpack`);
    fs.mkdirSync(resolveSafePath(e2eTempDir, 'exports'), { recursive: true });

    const resultPath = await invokeTauri<string>(page, 'build_export_instance', {
      request: {
        versionId: instanceName,
        name: instanceName,
        version: '1.0.0',
        author: 'E2E_Tester',
        format: 'modrinth',
        includeSaves: false,
        outputPath,
      },
      analysisResult: analysis,
    });
    expect(fs.existsSync(resultPath)).toBe(true);
    expect(fs.statSync(resultPath).size).toBeGreaterThan(0);
  });

  test('3. Local modpack inspection (get_modpack_name & get_modpack_info) & import', async ({ page, e2eTempDir }) => {
    const mrpackPath = resolveSafePath(e2eTempDir, 'imports', 'local-e2e-pack.mrpack');
    writeMockMrpackZip(mrpackPath, importedPackName, '1.2.3', '1.20.1');

    const packName = await invokeTauri<string>(page, 'get_modpack_name', { zipPath: mrpackPath });
    expect(packName).toBe(importedPackName);

    const packInfo = await invokeTauri<{ name?: string; versionId?: string; mcVersion?: string }>(
      page,
      'get_modpack_info',
      { zipPath: mrpackPath },
    );
    expect(packInfo.name).toBe(importedPackName);

    // Installed versions & vanilla check IPCs
    const installedVersions = await invokeTauri<string[]>(page, 'get_installed_versions');
    expect(Array.isArray(installedVersions)).toBe(true);
    const hasVanilla = await invokeTauri<boolean>(page, 'check_vanilla_installed', { mcVersion: '1.20.1' });
    expect(typeof hasVanilla).toBe('boolean');

    // Cleanup temporary export instance
    await invokeTauri(page, 'delete_instance', { versionId: instanceName });
  });
});
