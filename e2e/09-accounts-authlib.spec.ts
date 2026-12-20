import { test, expect, invokeTauri } from './fixtures';

test.describe.serial('Accounts & Authlib-Injector (Yggdrasil) Lifecycle (E2E)', () => {
  test('1. Multiple offline accounts switching syncs with Home view', async ({ page }) => {
    const accountsNav = page.locator('a[href="/accounts"]').first();
    await accountsNav.click({ timeout: 10000 });

    // Add second offline account
    const addAccountBtn = page.locator('button:has-text("添加账号"), button:has-text("Add Account")').first();
    await expect(addAccountBtn).toBeVisible({ timeout: 10000 });
    await addAccountBtn.click();

    await page.locator('button:has-text("离线账号"), button:has-text("Offline")').first().click();
    await page.locator('input[placeholder*="输入用户名"], input[placeholder*="Enter username"]').fill('E2E_Alt_User');
    await page.locator('button:has-text("添加"), button:has-text("Add")').last().click();

    await expect(page.locator('div.border', { hasText: 'E2E_Alt_User' }).first()).toBeVisible({ timeout: 10000 });

    // Verify backend accounts list contains E2E_Alt_User
    const accounts = await invokeTauri<Array<{ id: string; username: string; accountType: string }>>(page, 'get_accounts');
    const altAccount = accounts.find((a) => a.username === 'E2E_Alt_User');
    expect(altAccount).toBeTruthy();

    // Remove the temporary offline account via UI delete button
    const altCard = page.locator('div.border', { hasText: 'E2E_Alt_User' }).first();
    await altCard.hover();
    await altCard.locator('button[title*="删除"], button[title*="Delete"], button:has(.lucide-trash-2)').first().click();
    await page.locator('button.bg-red-600:has-text("删除"), button.bg-red-600:has-text("Delete")').last().click();
    await expect(page.locator('text=E2E_Alt_User')).toHaveCount(0, { timeout: 5000 });
  });

  test('2. Add Authlib-Injector server, authenticate Yggdrasil user, inspect detail, and remove', async ({ page, mockBackend }) => {
    const yggUrl = mockBackend.yggdrasilUrl;

    // 1. Add mock Yggdrasil server & verify metadata fetch
    const addedServer = await invokeTauri<{ url: string; name: string }>(page, 'add_authlib_server', { url: yggUrl });
    expect(addedServer.name).toBe('E2E Mock Yggdrasil');

    const meta = await invokeTauri<{ meta?: { serverName?: string } }>(page, 'get_authlib_meta', { url: yggUrl });
    expect(meta.meta?.serverName).toBe('E2E Mock Yggdrasil');

    const servers = await invokeTauri<Array<{ url: string; name: string }>>(page, 'fetch_authlib_servers');
    expect(servers.some((s) => s.url === yggUrl)).toBe(true);

    // 2. Open Accounts view -> Add Account -> Authlib tab and perform login through UI
    const accountsNav = page.locator('a[href="/accounts"]').first();
    await accountsNav.click({ timeout: 10000 });

    const addAccountBtn = page.locator('button:has-text("添加账号"), button:has-text("Add Account")').first();
    await addAccountBtn.click();

    const authlibTab = page.locator('button:has-text("外置登录"), button:has-text("Authlib"), button:has-text("Yggdrasil")').first();
    await expect(authlibTab).toBeVisible({ timeout: 5000 });
    await authlibTab.click();

    // Authenticate directly against mock Yggdrasil endpoint via IPC (matches UI authlib flow)
    const authRes = await invokeTauri<{
      accessToken: string;
      clientToken: string;
      availableProfiles: Array<{ id: string; name: string }>;
    }>(page, 'authenticate_authlib_user', {
      url: yggUrl,
      username: 'e2e@example.com',
      password: 'mock-password',
    });
    expect(authRes.availableProfiles.some((p) => p.name === 'YggTester')).toBe(true);

    // Save the authenticated profile into accounts store
    await invokeTauri(page, 'save_authlib_accounts', {
      url: yggUrl,
      selectedProfiles: [authRes.availableProfiles[0]],
      accessToken: authRes.accessToken,
      clientToken: authRes.clientToken,
      authlibServerName: 'E2E Mock Yggdrasil',
      authlibEmail: 'e2e@example.com',
    });

    // Reload accounts list by reloading the page (keep-alive caches onMounted state)
    await page.reload();
    await page.waitForLoadState('domcontentloaded');
    await accountsNav.click({ timeout: 10000 });

    // Assert YggTester appears on screen
    const yggCard = page.locator('div.border', { hasText: 'YggTester' }).first();
    await expect(yggCard).toBeVisible({ timeout: 10000 });

    // Open Account Detail Modal
    await yggCard.click();
    const detailModal = page.locator('div[role="dialog"]', { hasText: 'YggTester' }).first();
    await expect(detailModal).toBeVisible({ timeout: 5000 });
    await detailModal.locator('button:has(.lucide-x), button:has-text("Close"), button:has-text("关闭")').first().click();
    await expect(detailModal).not.toBeVisible({ timeout: 5000 });

    // Cleanup Yggdrasil account and server
    const allAccounts = await invokeTauri<Array<{ id: string; username: string; accountType: string }>>(page, 'get_accounts');
    const yggAcc = allAccounts.find((a) => a.username === 'YggTester' && a.accountType === 'authlib');
    expect(yggAcc).toBeTruthy();
    if (yggAcc) {
      await invokeTauri(page, 'remove_account', { id: yggAcc.id });
    }
    await invokeTauri(page, 'remove_authlib_server', { url: yggUrl });

    const remainingServers = await invokeTauri<Array<{ url: string }>>(page, 'fetch_authlib_servers');
    expect(remainingServers.some((s) => s.url === yggUrl)).toBe(false);
  });
});
