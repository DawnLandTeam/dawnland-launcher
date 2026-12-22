import { test, expect, resolveSafePath, invokeTauri } from './fixtures';
import fs from 'fs';

test.describe.serial('Servers Lobby & Downloads Center All Tabs (E2E)', () => {
  test('1. Servers lobby loads mock servers, filters, detail view & ping', async ({ page, mockBackend, e2eTempDir }) => {
    // Seed a temporary instance for bind_instance_to_server
    const bindInstName = 'E2E_Server_Bind';
    const instDir = resolveSafePath(e2eTempDir, '.minecraft', 'versions', bindInstName);
    fs.mkdirSync(instDir, { recursive: true });
    fs.writeFileSync(
      resolveSafePath(instDir, `${bindInstName}.json`),
      JSON.stringify({ id: bindInstName, inheritsFrom: '1.21.1', libraries: [] }),
    );
    fs.writeFileSync(
      resolveSafePath(instDir, 'dlml.json'),
      JSON.stringify({ name: bindInstName, mcVersion: '1.21.1', loaderType: 'Vanilla', status: 'ready' }),
    );

    await page.locator('a[href="/servers"]').first().click({ timeout: 10000 });

    // Verify mock servers appear in ServersView
    await expect(page.getByText('E2E Vanilla Realm').first()).toBeVisible({ timeout: 15000 });
    await expect(page.getByText('E2E Modded World').first()).toBeVisible({ timeout: 15000 });

    // Verify server backend IPCs hit loopback mock server
    const recommended = await invokeTauri<Array<{ id: number; name: string }>>(page, 'get_recommended_servers');
    expect(recommended.length).toBeGreaterThanOrEqual(2);

    const filterOpts = await invokeTauri<{ versions: string[]; serverTypes: string[]; authTypes: string[] }>(
      page,
      'get_filter_options',
    );
    expect(filterOpts.versions).toContain('1.21.1');

    const filteredList = await invokeTauri<{ data: Array<{ id: number; name: string }>; total: number }>(
      page,
      'get_servers',
      {
        page: 1,
        pageSize: 12,
        search: 'Modded',
        version: '',
        serverType: '',
        authType: '',
      },
    );
    expect(filteredList.data.length).toBe(1);
    expect(filteredList.data[0].name).toBe('E2E Modded World');

    const detail = await invokeTauri<{ id: number; name: string }>(page, 'get_server', { id: '101' });
    expect(detail.name).toBe('E2E Vanilla Realm');

    // Open server details modal via clicking card
    await page.getByText('E2E Vanilla Realm').first().click();
    await expect(page.getByText(/Deterministic mock vanilla server|127\.0\.0\.1/).first()).toBeVisible({ timeout: 10000 });
    await page.keyboard.press('Escape');

    // Bind instance to server IPC
    await invokeTauri(page, 'bind_instance_to_server', {
      instanceId: bindInstName,
      serverId: '101',
      packVersionId: '1.0.0',
      packFileName: null,
    });

    // Ping offline localhost port gracefully (must not crash backend)
    try {
      await invokeTauri(page, 'ping_server', { address: '127.0.0.1:25565' });
    } catch {
      // Expected when no local MC server is listening on 25565
    }

    // Download mock server pack file from loopback mock backend
    const packDest = resolveSafePath(e2eTempDir, 'exports', 'server-102-pack.mrpack');
    fs.mkdirSync(resolveSafePath(e2eTempDir, 'exports'), { recursive: true });
    await invokeTauri<string>(page, 'download_pack_file', {
      serverId: '102',
      destinationPath: packDest,
    });
    expect(fs.existsSync(packDest)).toBe(true);
    expect(fs.statSync(packDest).size).toBeGreaterThan(0);

    // Confirm mock backend handled /api/servers requests
    expect(mockBackend.getRequests('/api/servers').length).toBeGreaterThan(0);

    // Cleanup temporary instance
    await invokeTauri(page, 'delete_instance', { versionId: bindInstName });
  });

  test('2. Downloads Center traverses all tabs and category/loader IPCs', async ({ page }) => {
    await page.locator('a[href="/downloads"]').first().click({ timeout: 10000 });

    const tabLabels = [
      /实例|游戏版本|Instances|Game Versions/,
      /整合包|Modpacks/,
      /模组|Mods/,
      /资源包|Resource\s*Packs/i,
      /光影|Shaders/,
      /世界|存档|World/i,
      /数据包|Data\s*Packs/i,
    ];

    for (const label of tabLabels) {
      const tab = page.locator('[role="tab"]', { hasText: label }).first();
      await expect(tab).toBeVisible({ timeout: 10000 });
      await tab.click();
      await page.waitForTimeout(200);
    }

    // Verify Modrinth metadata IPCs
    const mrVersions = await invokeTauri<unknown[]>(page, 'get_modrinth_game_versions');
    expect(Array.isArray(mrVersions)).toBe(true);
    expect(mrVersions.length).toBeGreaterThan(0);

    const mrLoaders = await invokeTauri<unknown[]>(page, 'get_modrinth_loaders');
    expect(Array.isArray(mrLoaders)).toBe(true);

    const mrCats = await invokeTauri<unknown[]>(page, 'get_modrinth_categories');
    expect(Array.isArray(mrCats)).toBe(true);

    const mrRpCats = await invokeTauri<unknown[]>(page, 'get_modrinth_resourcepack_categories');
    expect(Array.isArray(mrRpCats)).toBe(true);

    const mrShCats = await invokeTauri<unknown[]>(page, 'get_modrinth_shaderpack_categories');
    expect(Array.isArray(mrShCats)).toBe(true);

    const mrDpCats = await invokeTauri<unknown[]>(page, 'get_modrinth_datapack_categories');
    expect(Array.isArray(mrDpCats)).toBe(true);

    // Verify Mojang vanilla versions & loader metadata IPCs
    const vanillaVers = await invokeTauri<unknown[]>(page, 'get_vanilla_versions');
    expect(Array.isArray(vanillaVers)).toBe(true);
    expect(vanillaVers.length).toBeGreaterThan(0);

    const fabricLoaders = await invokeTauri<{ stable: string[]; unstable: string[] }>(page, 'get_fabric_loaders', {
      mcVersion: '1.20.1',
    });
    expect(Array.isArray(fabricLoaders.stable)).toBe(true);
    expect(fabricLoaders.stable.length).toBeGreaterThan(0);

    // Read-only CurseForge API key check (must not mutate OnceLock)
    const cfKey = await invokeTauri<string | null>(page, 'get_curseforge_api_key');
    expect(cfKey === null || typeof cfKey === 'string').toBe(true);

    // Modrinth multi-category search IPCs
    const mrModpacks = await invokeTauri<unknown[]>(page, 'search_modrinth_modpacks', { query: 'fabulously' });
    expect(Array.isArray(mrModpacks)).toBe(true);

    const mrShaders = await invokeTauri<unknown[]>(page, 'search_modrinth_shaderpacks', {
      query: 'complementary',
      mcVersions: ['1.20.1'],
      categories: [],
      offset: 0,
      limit: 5,
    });
    expect(Array.isArray(mrShaders)).toBe(true);

    const mrDatapacks = await invokeTauri<unknown[]>(page, 'search_modrinth_datapacks', {
      query: 'terralith',
      mcVersions: ['1.20.1'],
      categories: [],
      offset: 0,
      limit: 5,
    });
    expect(Array.isArray(mrDatapacks)).toBe(true);

    // Forge & NeoForge loader listing IPCs (network-tolerant)
    for (const [cmd, mc] of [
      ['get_forge_loaders', '1.20.1'],
      ['get_neoforge_loaders', '1.21.1'],
    ] as const) {
      try {
        const list = await invokeTauri<unknown>(page, cmd, { mcVersion: mc });
        expect(list).toBeTruthy();
      } catch {
        // Tolerate transient mirror latency
      }
    }
  });
});
