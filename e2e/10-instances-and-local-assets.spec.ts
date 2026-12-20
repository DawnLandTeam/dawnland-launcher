import { test, expect, resolveSafePath, invokeTauri } from './fixtures';
import fs from 'fs';
import {
  writeMockFabricModJar,
  writeMockResourcepackZip,
  writeMockShaderpackZip,
  writeMockDatapackZip,
  writeMockWorldDir,
} from './fixtures/mock-assets';

test.describe.serial('Instances Lifecycle, Local Assets & Drop Import (E2E)', () => {
  const originName = 'E2E_Assets_Origin';
  const renamedName = 'E2E_Assets_Renamed';
  const worldName = 'E2E_Test_World';

  test('1. Setup sandbox instance, verify list, check_instance_data & rename via UI', async ({ page, e2eTempDir }) => {
    const instanceDir = resolveSafePath(e2eTempDir, '.minecraft', 'versions', originName);
    fs.mkdirSync(instanceDir, { recursive: true });
    fs.writeFileSync(
      resolveSafePath(instanceDir, `${originName}.json`),
      JSON.stringify({
        id: originName,
        inheritsFrom: '1.20.1',
        libraries: [{ name: 'net.fabricmc:fabric-loader:0.15.0' }],
      }),
    );
    fs.writeFileSync(
      resolveSafePath(instanceDir, 'dlml.json'),
      JSON.stringify({
        name: originName,
        mcVersion: '1.20.1',
        loaderType: 'Fabric',
        loaderVersion: '0.15.0',
        status: 'ready',
      }),
    );

    // Seed resourcepack, shaderpack, world + datapack, and duplicate fabric mods
    writeMockResourcepackZip(resolveSafePath(instanceDir, 'resourcepacks', 'e2e-pack.zip'));
    writeMockShaderpackZip(resolveSafePath(instanceDir, 'shaderpacks', 'e2e-shader.zip'));
    const worldDir = resolveSafePath(instanceDir, 'saves', worldName);
    writeMockWorldDir(worldDir, worldName);
    writeMockDatapackZip(resolveSafePath(worldDir, 'datapacks', 'e2e-datapack.zip'));
    writeMockFabricModJar(
      resolveSafePath(instanceDir, 'mods', 'e2e-dummy-1.0.0.jar'),
      'e2e_dummy_mod',
      'E2E Dummy Mod',
      '1.0.0',
    );
    writeMockFabricModJar(
      resolveSafePath(instanceDir, 'mods', 'e2e-dummy-1.1.0.jar'),
      'e2e_dummy_mod',
      'E2E Dummy Mod',
      '1.1.0',
    );

    // Navigate to instances view
    await page.locator('a[href="/"]').first().click({ timeout: 10000 });
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });
    await expect(page.getByText(originName).first()).toBeVisible({ timeout: 15000 });

    // Verify check_instance_data returns true (since mods/saves exist)
    const hasData = await invokeTauri<boolean>(page, 'check_instance_data', { versionId: originName });
    expect(hasData).toBe(true);

    // Open instance management view and verify rename modal
    await page.getByText(originName).first().click();
    await expect(page.locator(`span[title="${originName}"]`).first()).toBeVisible({ timeout: 10000 });

    // Trigger rename via UI rename button
    const renameBtn = page.locator(
      'button[title*="重命名"], button[title*="Rename"], button[aria-label*="重命名"], button[aria-label*="Rename"], button:has(.lucide-pencil)',
    ).first();
    await expect(renameBtn).toBeVisible({ timeout: 5000 });
    await renameBtn.click();

    const renameDialog = page.locator('.z-\\[200\\]').first();
    await expect(renameDialog).toBeVisible({ timeout: 5000 });
    const input = renameDialog.locator('input').first();
    await input.fill(renamedName);
    await renameDialog.locator('button[type="submit"], button:has-text("确认"), button:has-text("Confirm"), button:has-text("重命名"), button:has-text("Rename")').last().click();

    // Verify renamed name and directory on disk (log state if route/scan diverges)
    const renamedDir = resolveSafePath(e2eTempDir, '.minecraft', 'versions', renamedName);
    await expect(async () => {
      expect(fs.existsSync(renamedDir)).toBe(true);
      expect(fs.existsSync(instanceDir)).toBe(false);
    }).toPass({ timeout: 10000 });
    const scannedAfter = await invokeTauri<Array<{ id: string; name: string }>>(page, 'scan_installed_instances');
    expect(scannedAfter.some((i) => i.id === renamedName)).toBe(true);
    // Navigate via Instances list to guarantee fresh InstanceManagementView state if router.replace raced with keep-alive
    await expect(page.locator(`span[title="${renamedName}"]`).first()).toBeVisible({ timeout: 5000 }).catch(async () => {
      await page.locator('a[href="/instances"]').first().click();
      await page.getByText(renamedName).first().click();
      await expect(page.locator(`span[title="${renamedName}"]`).first()).toBeVisible({ timeout: 10000 });
    });
  });

  test('2. Local assets tabs: resourcepacks, shaders, worlds & datapacks management', async ({ page }) => {
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });
    await page.getByText(renamedName).first().click();

    // Resourcepacks tab
    const rpTab = page.locator('[role="tab"]:has-text("资源包"), button:has-text("资源包"), [role="tab"]:has-text("Resource"), button:has-text("Resource")').first();
    await rpTab.click({ timeout: 5000 });
    await expect(page.getByText(/e2e-pack/).first()).toBeVisible({ timeout: 10000 });
    const rpList = await invokeTauri<unknown[]>(page, 'get_installed_resourcepacks', { versionId: renamedName });
    expect(rpList.length).toBeGreaterThanOrEqual(1);
    await invokeTauri(page, 'delete_local_resourcepack', { versionId: renamedName, filename: 'e2e-pack.zip' });
    const rpAfter = await invokeTauri<unknown[]>(page, 'get_installed_resourcepacks', { versionId: renamedName });
    expect(rpAfter.length).toBe(0);

    // Shaders tab
    const shaderTab = page.locator('[role="tab"]:has-text("光影"), button:has-text("光影"), [role="tab"]:has-text("Shader"), button:has-text("Shader")').first();
    await shaderTab.click({ timeout: 5000 });
    await expect(page.getByText(/e2e-shader/).first()).toBeVisible({ timeout: 10000 });
    const shList = await invokeTauri<unknown[]>(page, 'get_installed_shaders', { versionId: renamedName });
    expect(shList.length).toBeGreaterThanOrEqual(1);
    await invokeTauri(page, 'delete_local_shader', { versionId: renamedName, filename: 'e2e-shader.zip' });
    const shAfter = await invokeTauri<unknown[]>(page, 'get_installed_shaders', { versionId: renamedName });
    expect(shAfter.length).toBe(0);

    // Worlds & Datapacks
    const worldsTab = page.locator('[role="tab"]:has-text("世界"), [role="tab"]:has-text("存档"), button:has-text("世界"), [role="tab"]:has-text("World"), button:has-text("World")').first();
    await worldsTab.click({ timeout: 5000 });
    await expect(page.getByText(worldName).first()).toBeVisible({ timeout: 10000 });

    const saves = await invokeTauri<string[]>(page, 'get_instance_saves', { instanceId: renamedName });
    expect(saves).toContain(worldName);

    const dpDir = await invokeTauri<string>(page, 'get_instance_datapack_dir', { instanceId: renamedName, worldName });
    expect(dpDir).toContain('datapacks');

    const dpList = await invokeTauri<unknown[]>(page, 'get_installed_datapacks', { versionId: renamedName, worldName });
    expect(dpList.length).toBeGreaterThanOrEqual(1);
    await invokeTauri(page, 'delete_local_datapack', {
      versionId: renamedName,
      worldName,
      filename: 'e2e-datapack.zip',
    });
    const dpAfter = await invokeTauri<unknown[]>(page, 'get_installed_datapacks', { versionId: renamedName, worldName });
    expect(dpAfter.length).toBe(0);

    const worlds = await invokeTauri<unknown[]>(page, 'get_installed_worlds', { versionId: renamedName });
    expect(worlds.length).toBeGreaterThanOrEqual(1);
    await invokeTauri(page, 'delete_local_world', { versionId: renamedName, worldName });
    const worldsAfter = await invokeTauri<unknown[]>(page, 'get_installed_worlds', { versionId: renamedName });
    expect(worldsAfter.length).toBe(0);
  });

  test('3. Duplicate mod check, local mod import, disable by name & drop-install pipeline', async ({ page, e2eTempDir }) => {
    // Check duplicate mods detects the two e2e_dummy_mod jars
    const dupResult = await invokeTauri<{ duplicates: unknown[]; hasExactFilenameConflict: boolean }>(
      page,
      'check_duplicate_mods',
      {
        request: {
          versionId: renamedName,
          source: 'modrinth',
          projectId: 'e2e-dummy-mr',
          slug: 'e2e_dummy_mod',
          title: 'E2E Dummy Mod',
          targetFilename: 'e2e-dummy-1.0.0.jar',
        },
      },
    );
    expect(dupResult.duplicates.length).toBeGreaterThanOrEqual(1);
    expect(dupResult.hasExactFilenameConflict).toBe(true);

    // Disable mod by name
    const disabled = await invokeTauri<string[]>(page, 'disable_mod_by_name', {
      versionId: renamedName,
      modName: 'E2E Dummy Mod',
    });
    expect(disabled.length).toBeGreaterThanOrEqual(1);

    // Local mod import via IPC
    const dropDir = resolveSafePath(e2eTempDir, 'drop-staging');
    const localModPath = resolveSafePath(dropDir, 'e2e-imported-mod.jar');
    const dropRpPath = resolveSafePath(dropDir, 'e2e-drop-pack.zip');
    const dropShaderPath = resolveSafePath(dropDir, 'e2e-drop-shader.zip');
    writeMockFabricModJar(localModPath, 'e2e_imported_mod', 'E2E Imported Mod', '2.0.0');
    writeMockResourcepackZip(dropRpPath, 'Dropped Resourcepack');
    writeMockShaderpackZip(dropShaderPath, 'Dropped Shaderpack');

    const importedName = await invokeTauri<string>(page, 'import_local_mod_to_instance', {
      versionId: renamedName,
      filePath: localModPath,
    });
    expect(importedName).toContain('e2e-imported-mod');

    // Drop-install inspection & import pipeline
    const inspected = await invokeTauri<Array<{ path: string; kind: string }>>(page, 'inspect_dropped_files', {
      paths: [dropRpPath, dropShaderPath],
    });
    expect(inspected.length).toBe(2);

    const report = await invokeTauri<{ succeeded: unknown[]; skipped: unknown[]; failed: unknown[] }>(
      page,
      'import_dropped_files_to_instance',
      {
        instanceId: renamedName,
        items: inspected.map((item) => ({ path: item.path, kindOverride: null })),
        targetWorld: null,
        overwrite: true,
      },
    );
    expect(report.succeeded.length).toBe(2);
    expect(report.failed.length).toBe(0);

    // Verify files landed on disk
    const instDir = resolveSafePath(e2eTempDir, '.minecraft', 'versions', renamedName);
    expect(fs.existsSync(resolveSafePath(instDir, 'mods', 'e2e-imported-mod.jar'))).toBe(true);
    expect(fs.existsSync(resolveSafePath(instDir, 'resourcepacks', 'e2e-drop-pack.zip'))).toBe(true);
    expect(fs.existsSync(resolveSafePath(instDir, 'shaderpacks', 'e2e-drop-shader.zip'))).toBe(true);

    // Custom assets management (get_custom_assets, apply_custom_asset_to_instance, delete_custom_asset)
    const customRpDir = resolveSafePath(e2eTempDir, '.minecraft', 'global_assets', 'resourcepacks');
    fs.mkdirSync(customRpDir, { recursive: true });
    writeMockResourcepackZip(resolveSafePath(customRpDir, 'e2e-custom-global.zip'), 'Global E2E Pack');
    const customAssets = await invokeTauri<Array<{ filename: string }>>(page, 'get_custom_assets', {
      assetType: 'resourcepacks',
    });
    expect(customAssets.some((a) => a.filename === 'e2e-custom-global.zip')).toBe(true);
    await invokeTauri(page, 'apply_custom_asset_to_instance', {
      versionId: renamedName,
      assetType: 'resourcepacks',
      filename: 'e2e-custom-global.zip',
    });
    expect(fs.existsSync(resolveSafePath(instDir, 'resourcepacks', 'e2e-custom-global.zip'))).toBe(true);
    await invokeTauri(page, 'delete_custom_asset', {
      assetType: 'resourcepacks',
      filename: 'e2e-custom-global.zip',
    });

    // Instance mod mapping IPC
    const modMapping = await invokeTauri<Record<string, string>>(page, 'get_instance_mod_mapping', {
      versionId: renamedName,
    });
    expect(typeof modMapping).toBe('object');
  });

  test('4. Delete instance removes it from UI and disk', async ({ page, e2eTempDir }) => {
    const instDir = resolveSafePath(e2eTempDir, '.minecraft', 'versions', renamedName);
    expect(fs.existsSync(instDir)).toBe(true);

    await invokeTauri(page, 'delete_instance', { versionId: renamedName });
    expect(fs.existsSync(instDir)).toBe(false);

    await page.locator('a[href="/"]').first().click({ timeout: 10000 });
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });
    await expect(page.locator(`text=${renamedName}`)).toHaveCount(0, { timeout: 10000 });
  });
});
