import { test, expect, resolveSafePath } from './fixtures';
import fs from 'fs';

test.describe.serial('Resources and Presets Workflow (E2E)', () => {
  const instanceName = 'E2E_NeoForge_Preset';
  const presetName = 'E2E_NeoForge_Preset_Mod';

  async function ensureModrinthSource(page: import('@playwright/test').Page) {
    const sourceBtn = page.locator('.w-36 button').first();
    await expect(sourceBtn).toBeVisible({ timeout: 10000 });
    const sourceText = (await sourceBtn.textContent()) ?? '';
    if (!sourceText.includes('Modrinth')) {
      await sourceBtn.click();
      await page.locator('[role="option"]:has-text("Modrinth"), div:text-is("Modrinth")').first().click();
      await page.waitForTimeout(300);
    }
  }

  test('1. Setup mock neoforge instance', async ({ page }, testInfo) => {
    const safeWorkerIndex = parseInt(String(testInfo.workerIndex), 10);
    const e2eTempDir = resolveSafePath(process.cwd(), 'e2e', '.temp', `worker-${safeWorkerIndex}`);
    const mockInstanceDir = resolveSafePath(e2eTempDir, '.minecraft', 'versions', instanceName);

    fs.mkdirSync(mockInstanceDir, { recursive: true });
    fs.writeFileSync(
      resolveSafePath(mockInstanceDir, `${instanceName}.json`),
      JSON.stringify({
        id: instanceName,
        inheritsFrom: '1.21.1',
        libraries: [{ name: 'net.neoforged:neoforge:21.1.0-beta' }],
      }),
    );
    fs.writeFileSync(
      resolveSafePath(mockInstanceDir, 'dlml.json'),
      JSON.stringify({
        name: instanceName,
        mcVersion: '1.21.1',
        loaderType: 'NeoForge',
        loaderVersion: '21.1.0-beta',
        status: 'ready',
      }),
    );

    await page.locator('a[href="/"]').first().click({ timeout: 10000 });
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });

    await expect(page.getByText(instanceName).first()).toBeVisible({ timeout: 15000 });
  });

  test('2. Download Resourcepack from Modrinth', async ({ page }) => {
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });
    await page.getByText(instanceName).first().click();

    await page.locator('[role="tab"], button').filter({ hasText: /资源包|Resource\s*Packs/i }).first().click();
    await expect(
      page.getByText(/该实例还没有安装任何资源包|No resource packs installed/i).first(),
    ).toBeVisible({ timeout: 10000 });
    await page.getByRole('button', { name: /下载更多|Download More/i }).first().click();

    await ensureModrinthSource(page);

    const searchBox = page.getByPlaceholder(/搜索|Search/i).first();
    await expect(searchBox).toBeVisible({ timeout: 10000 });
    await searchBox.fill('Bare Bones');
    await page.getByRole('button', { name: /搜索|Search/i }).first().click();
    await page.getByRole('heading', { name: /Bare Bones/i }).first().click({ timeout: 30000 });

    const installBtn = page.getByRole('button', { name: /安装到选中实例|Install to Instance|Install to Selected Instance/i }).first();
    await expect(installBtn).toBeVisible({ timeout: 60000 });
    await installBtn.click();

    await expect(page.getByRole('heading', { name: /完成|Completed/i }).first()).toBeVisible({ timeout: 180000 });
  });

  test('3. Add Mod to Preset from Modrinth', async ({ page }) => {
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });
    await page.getByText(instanceName).first().click();

    // Go to Mods and Download more
    await page.locator('[role="tab"], button').filter({ hasText: /^模组$|^Mods$/i }).first().click();
    await page.getByRole('button', { name: /下载更多模组|Download More Mods/i }).first().click();

    await ensureModrinthSource(page);

    const searchBox = page.getByPlaceholder(/搜索|Search/i).first();
    await expect(searchBox).toBeVisible({ timeout: 10000 });
    await searchBox.fill('JEI');
    await page.getByRole('button', { name: /搜索|Search/i }).first().click({ timeout: 15000 });
    await expect(page.getByText(/Just Enough Items/i).first()).toBeVisible({ timeout: 30000 });
    await page.getByText(/Just Enough Items/i).first().click({ timeout: 15000 });

    // Wait for dependency check to settle (JEI NeoForge now declares MezzConfig as dependency)
    const addToPresetBtn = page.getByRole('button', { name: /添加到预设|Add to Preset/i }).first();
    await expect(addToPresetBtn).toBeEnabled({ timeout: 60000 });
    await page.getByText(/所有依赖已满足或无前置依赖|Detected Dependencies|MezzConfig|All dependencies|No required dependencies/i).first().waitFor({ state: 'visible', timeout: 60000 }).catch(() => {});

    // Click Add to Preset
    await addToPresetBtn.click();
    const presetInput = page.locator('div[role="dialog"] input:not([type="checkbox"])').last();
    await expect(presetInput).toBeVisible({ timeout: 5000 });
    await presetInput.fill(presetName);
    await page.getByRole('button', { name: /确认|Confirm|添加|Add/i }).last().click({ timeout: 30000 });

    // Wait for success toast
    await expect(
      page.getByText(/已成功添加到预设|Added to preset|Successfully added/i).first(),
    ).toBeVisible({ timeout: 15000 });

    const closeBtn = page.locator('div[role="dialog"] button:has(.lucide-x), div[role="dialog"] button:has-text("Close")').first();
    if (await closeBtn.isVisible().catch(() => false)) {
      await closeBtn.click();
    }
  });

  test('4. Apply Preset to Instance via InstancePresetModal', async ({ page }) => {
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });
    await page.getByText(instanceName).first().click();

    await page.locator('[role="tab"], button').filter({ hasText: /^模组$|^Mods$/i }).first().click();
    await page.getByRole('button', { name: /应用预设|Apply Preset/i }).first().click();

    const presetDialog = page.locator('div[role="dialog"]').first();
    await expect(presetDialog).toBeVisible({ timeout: 10000 });
    await expect(presetDialog.getByText(presetName).first()).toBeVisible({ timeout: 15000 });

    await presetDialog.getByTestId('preset-apply-btn').first().click();

    // Confirmation dialog should pop up
    const startBtn = page.getByRole('button', { name: /开始下载|Start Download/i }).first();
    await expect(startBtn).toBeVisible({ timeout: 120000 });
    await startBtn.click();

    await expect(page.getByRole('heading', { name: /完成|Completed/i }).first()).toBeVisible({ timeout: 120000 });

    // Close open dialogs left over from applying preset
    for (let i = 0; i < 2; i++) {
      const closeBtn = page.locator('div[role="dialog"] button:has(.lucide-x), div[role="dialog"] button:has-text("Close")').last();
      if (await closeBtn.isVisible({ timeout: 1000 }).catch(() => false)) {
        await closeBtn.click();
        await page.waitForTimeout(200);
      }
    }
  });

  test('5. Verify Installation', async ({ page }) => {
    const closeBtn = page.locator('div[role="dialog"] button:has(.lucide-x), div[role="dialog"] button:has-text("Close")').last();
    if (await closeBtn.isVisible({ timeout: 1000 }).catch(() => false)) {
      await closeBtn.click();
      await page.waitForTimeout(200);
    }
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });
    await page.getByText(instanceName).first().click();

    await page.locator('[role="tab"], button').filter({ hasText: /^模组$|^Mods$/i }).first().click();
    await expect(page.getByText(/Just Enough Items|JEI/i).first()).toBeVisible({ timeout: 15000 });

    await page.locator('[role="tab"], button').filter({ hasText: /资源包|Resource\s*Packs/i }).first().click();
    await expect(page.getByText(/Bare Bones|宣传片材质/i).first()).toBeVisible({ timeout: 15000 });
  });

  test('6. Graphically Edit Preset', async ({ page }) => {
    await page.locator('a[href="/instances"]').first().click({ timeout: 10000 });
    await page.getByText(instanceName).first().click();

    await page.locator('[role="tab"], button').filter({ hasText: /^模组$|^Mods$/i }).first().click();
    await page.getByRole('button', { name: /应用预设|Apply Preset/i }).first().click();

    const presetDialog = page.locator('div[role="dialog"]').first();
    await expect(presetDialog).toBeVisible({ timeout: 10000 });
    await expect(presetDialog.getByText(presetName).first()).toBeVisible({ timeout: 15000 });

    // Click Edit button
    await presetDialog.locator('button[title*="编辑预设"], button[title*="Edit Preset"]').first().click();

    // Wait for Editor Dialog (scope assertions inside editor dialog so background Mods tab doesn't interfere)
    const editorDialog = page.locator('div[role="dialog"]', { hasText: /编辑预设|Edit Preset/i }).last();
    await expect(editorDialog).toBeVisible({ timeout: 10000 });
    await expect(editorDialog.getByText(/Just Enough Items|JEI/i).first()).toBeVisible({ timeout: 10000 });

    // Click Remove button
    await editorDialog.getByRole('button', { name: /移除|Remove/i }).first().click();
    await expect(editorDialog.getByText(/Just Enough Items|JEI 物品管理器/i)).toHaveCount(0, { timeout: 5000 });

    // Close dialog
    await editorDialog.getByRole('button', { name: /取消|Cancel/i }).last().click();

    // Re-open to verify persistence
    await presetDialog.locator('button[title*="编辑预设"], button[title*="Edit Preset"]').first().click();
    const reopenedEditor = page.locator('div[role="dialog"]', { hasText: /编辑预设|Edit Preset/i }).last();
    await expect(reopenedEditor).toBeVisible({ timeout: 10000 });
    await expect(reopenedEditor.getByText(/该预设目前为空|This preset is currently empty/i).first()).toBeVisible({ timeout: 10000 });

    await reopenedEditor.getByRole('button', { name: /取消|Cancel/i }).last().click();

    // Close the outer InstancePresetModal cleanly for subsequent suites
    const closePresetModal = presetDialog.locator('button:has(.lucide-x), button:has-text("Close")').first();
    if (await closePresetModal.isVisible({ timeout: 2000 }).catch(() => false)) {
      await closePresetModal.click();
    }
  });
});
