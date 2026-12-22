import { test, expect, resolveSafePath, invokeTauri } from './fixtures';
import fs from 'fs';
import { writeMockFabricModJar } from './fixtures/mock-assets';

test.describe.serial('Experimental Features: Translation Auto-Rename & AI Crash Diagnostics (E2E)', () => {
  const aiInstanceName = 'E2E_AI_Rename_Target';

  test('1. Experimental gating defaults off and hides embedded LLM controls', async ({ page }) => {
    await page.locator('a[href="/settings"]').first().click({ timeout: 10000 });
    const expTab = page.locator('[role="tab"]:has-text("实验"), [role="tab"]:has-text("Experimental")').first();
    await expTab.click({ timeout: 5000 });

    const llmToggle = page.getByTestId('exp-embedded-llm-toggle');
    const renameToggle = page.getByTestId('exp-auto-rename-toggle');
    await expect(llmToggle).toBeAttached({ timeout: 5000 });
    await expect(renameToggle).toBeAttached({ timeout: 5000 });
    expect(await llmToggle.isChecked()).toBe(false);
    expect(await renameToggle.isChecked()).toBe(false);

    // AI tab should hide provider selector while embedded LLM is gated off
    const aiTab = page.locator('[role="tab"]:has-text("AI")').first();
    await aiTab.click({ timeout: 5000 });
    await expect(page.getByTestId('ai-provider-selector')).toHaveCount(0);
  });

  test('2. Translation sync, custom translation, template preview & batch mod rename', async ({ page, e2eTempDir }) => {
    // Prepare instance with e2e-dummy-mod.jar
    const instDir = resolveSafePath(e2eTempDir, '.minecraft', 'versions', aiInstanceName);
    fs.mkdirSync(instDir, { recursive: true });
    fs.writeFileSync(
      resolveSafePath(instDir, `${aiInstanceName}.json`),
      JSON.stringify({ id: aiInstanceName, inheritsFrom: '1.20.1', libraries: [] }),
    );
    fs.writeFileSync(
      resolveSafePath(instDir, 'dlml.json'),
      JSON.stringify({
        name: aiInstanceName,
        mcVersion: '1.20.1',
        loaderType: 'Fabric',
        loaderVersion: '0.15.0',
        status: 'ready',
      }),
    );
    writeMockFabricModJar(
      resolveSafePath(instDir, 'mods', 'e2e-dummy-mod.jar'),
      'e2e_dummy_mod',
      'E2E Dummy Mod',
      '1.0.0',
    );

    // Enable auto-rename experimental toggle
    await page.locator('a[href="/settings"]').first().click({ timeout: 10000 });
    await page.locator('[role="tab"]:has-text("实验"), [role="tab"]:has-text("Experimental")').first().click();
    const renameToggle = page.getByTestId('exp-auto-rename-toggle');
    await renameToggle.locator('..').click();
    await expect(page.getByTestId('exp-auto-rename-config')).toBeVisible({ timeout: 5000 });

    // Preview resource template IPC
    const preview = await invokeTauri<{ rendered: string }>(page, 'preview_resource_template', {
      template: '[{zh}] {stem}{ext}',
    });
    expect(preview.rendered).toBeTruthy();

    // Sync translations from loopback mock backend
    const syncRes = await invokeTauri<Record<string, unknown>>(page, 'sync_translations_from_backend', {
      forceFull: true,
    });
    expect(syncRes).toBeTruthy();

    const stats = await invokeTauri<{ totalEntries: number }>(page, 'get_translation_db_stats');
    expect(stats.totalEntries).toBeGreaterThan(0);

    // Search translation candidates
    const candidates = await invokeTauri<Array<{ zhName: string }>>(page, 'search_translation_candidates', {
      query: 'JEI',
      category: 'Mod',
      limit: 10,
    });
    expect(Array.isArray(candidates)).toBe(true);

    // Set custom translation for e2e-dummy-mod
    await invokeTauri(page, 'set_custom_resource_translation', {
      category: 'Mod',
      source: 'local',
      projectId: null,
      slug: 'e2e-dummy-mod',
      rawName: 'E2E Dummy Mod',
      zhName: '自定义测试模组',
      instanceId: aiInstanceName,
    });

    // Resolve translations & preview renames for instance
    await invokeTauri(page, 'resolve_instance_translations', {
      instanceId: aiInstanceName,
      forceOnline: false,
    });

    const renamePlan = await invokeTauri<Array<{ filename: string; targetFilename: string; willRename: boolean }>>(
      page,
      'preview_resource_renames',
      {
        instanceId: aiInstanceName,
        restoreOriginal: false,
        categories: ['Mod'],
      },
    );
    expect(Array.isArray(renamePlan)).toBe(true);

    // Apply renames if any item matched
    if (renamePlan.some((p) => p.willRename)) {
      await invokeTauri(page, 'apply_resource_renames', {
        instanceId: aiInstanceName,
        restoreOriginal: false,
        categories: ['Mod'],
        items: null,
      });
    }

    // Turn experimental auto-rename toggle back off
    await renameToggle.locator('..').click();
    await expect(page.getByTestId('exp-auto-rename-config')).not.toBeVisible({ timeout: 5000 });
  });

  test('3. Remote AI models fetch & streaming crash analysis via mock OpenAI server', async ({ page, mockBackend }) => {
    // Enable embedded LLM toggle to verify provider selector appears
    await page.locator('a[href="/settings"]').first().click({ timeout: 10000 });
    await page.locator('[role="tab"]:has-text("实验"), [role="tab"]:has-text("Experimental")').first().click();
    const llmToggle = page.getByTestId('exp-embedded-llm-toggle');
    await llmToggle.locator('..').click();
    await page.locator('[role="tab"]:has-text("AI")').first().click();
    await expect(page.getByTestId('ai-provider-selector')).toBeVisible({ timeout: 5000 });

    // List local models (empty in clean sandbox)
    const localModels = await invokeTauri<string[]>(page, 'list_local_models');
    expect(Array.isArray(localModels)).toBe(true);

    // Fetch remote models from mock OpenAI-compatible server
    const remoteModels = await invokeTauri<string[]>(page, 'fetch_remote_models', {
      baseUrl: mockBackend.aiBaseUrl,
      apiKey: 'e2e-mock-key',
    });
    expect(remoteModels).toContain('e2e-mock-gpt');

    // Configure remote AI settings and save
    const settings = await invokeTauri<Record<string, unknown>>(page, 'load_launcher_settings');
    await invokeTauri(page, 'save_launcher_settings', {
      settings: {
        ...settings,
        aiConfig: {
          providerType: 'remoteApi',
          remoteBaseUrl: mockBackend.aiBaseUrl,
          remoteApiKey: 'e2e-mock-key',
          remoteModel: 'e2e-mock-gpt',
        },
      },
    });

    // Save a mock crash history entry
    const crashId = await invokeTauri<number>(page, 'save_crash_history', {
      input: {
        instanceId: aiInstanceName,
        instanceName: aiInstanceName,
        exitCode: 1,
        crashSummary: 'Fatal: E2E simulated crash triggered by -De2e.crash=true',
      },
    });
    expect(typeof crashId).toBe('number');

    // Verify get_crash_history finds our saved entry
    const crashes = await invokeTauri<Array<{ id: number; crashSummary: string }>>(page, 'get_crash_history', {
      instanceId: aiInstanceName,
    });
    expect(crashes.some((c) => c.id === crashId)).toBe(true);

    // Run AI crash analysis against mock streaming SSE endpoint
    const analysisResult = await invokeTauri<string>(page, 'analyze_crash', {
      crashLog: 'Fatal: E2E simulated crash triggered by -De2e.crash=true',
      language: 'en',
      contextType: 'crash',
    });
    expect(analysisResult).toContain('[E2E AI Diagnosis]');

    // Delete single crash entry & clear remaining crash history for instance
    await invokeTauri(page, 'delete_crash_history', { id: crashId });
    await invokeTauri(page, 'clear_crash_history', { instanceId: aiInstanceName });

    // Restore experimental flag off and clear mock AI settings
    await invokeTauri(page, 'save_launcher_settings', {
      settings: {
        ...settings,
        experimental: {
          enableEmbeddedLlm: false,
          enableAutoRenameResources: false,
        },
      },
    });

    // Cleanup test instance
    await invokeTauri(page, 'delete_instance', { versionId: aiInstanceName });
  });
});
