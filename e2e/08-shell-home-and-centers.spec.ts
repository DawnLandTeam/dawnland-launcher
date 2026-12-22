import { test, expect, invokeTauri } from './fixtures';

test.describe.serial('Shell, Home, Announcement, Notification & Task Centers (E2E)', () => {
  test('1. Titlebar Announcement Center loads mock announcements and marks read', async ({ page, mockBackend }) => {
    const announcementText = '[E2E] Welcome to Dawnland Launcher E2E Test Suite!';
    const fetched = await invokeTauri<{ announcements: string[] }>(page, 'fetch_launcher_announcement');
    expect(fetched.announcements).toContain(announcementText);

    // Open Announcement Center via titlebar toggle
    const toggleBtn = page.locator('button.announcement-toggle').first();
    await expect(toggleBtn).toBeVisible({ timeout: 10000 });
    await toggleBtn.click();

    // Announcement text should be visible in center panel
    const panel = page.locator('.z-\\[100\\]', { hasText: /公告|Announcements/ }).first();
    await expect(panel).toBeVisible({ timeout: 10000 });
    await expect(panel.getByText(announcementText)).toBeVisible({ timeout: 10000 });

    // Trigger refresh inside announcement center
    const refreshBtn = panel.locator('button[aria-label*="刷新"], button[aria-label*="Refresh"]').first();
    if (await refreshBtn.isVisible().catch(() => false)) {
      await refreshBtn.click();
    }

    // Verify read state persisted via backend IPC
    const readList = await invokeTauri<string[]>(page, 'get_read_announcements');
    expect(Array.isArray(readList)).toBe(true);
    await invokeTauri<string[]>(page, 'mark_announcements_read', { announcements: [announcementText] });
    const updatedRead = await invokeTauri<string[]>(page, 'get_read_announcements');
    expect(updatedRead).toContain(announcementText);

    // Close announcement center
    const closeBtn = panel.locator('button[aria-label*="关闭"], button[aria-label*="Close"]').first();
    await closeBtn.click();
    await expect(panel).not.toBeVisible({ timeout: 5000 });

    // Confirm mock backend actually served the announcement endpoint
    expect(mockBackend.getRequests('/api/launcher/announcement').length).toBeGreaterThan(0);
  });

  test('2. Titlebar Notification Center & Sidebar dark/light theme toggle', async ({ page }) => {
    // Open Notification Center
    const notifToggle = page.locator('button.notification-toggle').first();
    await expect(notifToggle).toBeVisible({ timeout: 5000 });
    await notifToggle.click();

    const notifPanel = page.locator('.z-\\[100\\]', { hasText: /通知|Notifications/ }).first();
    await expect(notifPanel).toBeVisible({ timeout: 5000 });

    // Close Notification Center
    await notifToggle.click();
    await expect(notifPanel).not.toBeVisible({ timeout: 5000 });

    // Toggle theme (dark/light) and restore initial state
    const htmlEl = page.locator('html');
    const wasDark = await htmlEl.evaluate((el) => el.classList.contains('dark'));
    const themeBtn = page.locator(
      'aside button[aria-label*="暗色"], aside button[aria-label*="亮色"], aside button[aria-label*="深色"], aside button[aria-label*="浅色"], aside button[aria-label*="Dark"], aside button[aria-label*="Light"]',
    ).first();
    await expect(themeBtn).toBeVisible({ timeout: 5000 });
    await themeBtn.click();
    await page.waitForTimeout(200);
    const isDarkNow = await htmlEl.evaluate((el) => el.classList.contains('dark'));
    expect(isDarkNow).toBe(!wasDark);

    // Restore original theme
    await themeBtn.click();
    const isDarkRestored = await htmlEl.evaluate((el) => el.classList.contains('dark'));
    expect(isDarkRestored).toBe(wasDark);
  });

  test('3. Home view, backend endpoint health, client config & stats IPCs', async ({ page, mockBackend }) => {
    const homeNav = page.locator('a[href="/"]').first();
    await homeNav.click({ timeout: 10000 });
    await expect(page.locator('h1, h2', { hasText: 'Dawnland' }).first()).toBeVisible({ timeout: 10000 });

    // Verify active backend URL points to our loopback mock server
    const activeUrl = await invokeTauri<string | null>(page, 'get_active_backend_url');
    expect(activeUrl).toBe(mockBackend.baseUrl);

    // Verify client config & system info IPCs succeed
    const clientCfg = await invokeTauri<{ curseforgeApiKey: string | null }>(page, 'fetch_client_config');
    expect(clientCfg).toBeTruthy();

    const sysInfo = await invokeTauri<Record<string, unknown>>(page, 'get_system_info');
    expect(sysInfo).toBeTruthy();

    const sysLocale = await invokeTauri<string | null>(page, 'get_system_locale');
    expect(sysLocale === null || typeof sysLocale === 'string').toBe(true);

    const sysMem = await invokeTauri<{ totalMb: number; recommendedMaxMb: number }>(page, 'get_system_memory');
    expect(sysMem.totalMb).toBeGreaterThan(0);

    // Verify statistics IPCs
    const allStats = await invokeTauri<Record<string, unknown>>(page, 'get_all_stats');
    expect(allStats).toBeTruthy();
  });

  test('4. Task Center drawer & task history management', async ({ page }) => {
    const taskToggle = page.locator('button.task-center-toggle').first();
    await expect(taskToggle).toBeVisible({ timeout: 5000 });
    await taskToggle.click();

    const taskPanel = page.locator('.z-\\[100\\]', { hasText: /任务中心|Task Center/ }).first();
    await expect(taskPanel).toBeVisible({ timeout: 5000 });

    // Verify task history IPC returns an array
    const history = await invokeTauri<Array<{ id: string; status: string }>>(page, 'get_task_history');
    expect(Array.isArray(history)).toBe(true);

    // If there are finished tasks, open detail modal on the first one and close it
    if (history.length > 0) {
      const firstCard = taskPanel.locator('.cursor-pointer').first();
      if (await firstCard.isVisible().catch(() => false)) {
        await firstCard.click();
        const detailModal = page.locator('.task-detail-modal').first();
        if (await detailModal.isVisible({ timeout: 3000 }).catch(() => false)) {
          await page.keyboard.press('Escape');
        }
      }
    }

    // Close task center
    await taskToggle.click();
    await expect(taskPanel).not.toBeVisible({ timeout: 5000 });
  });

  test('5. Drag-and-drop authlib-injector URI triggers add_authlib_server in App shell', async ({ page, mockBackend }) => {
    const yggUrl = mockBackend.yggdrasilUrl;
    const dropPayload = `authlib-injector:yggdrasil-server:${encodeURIComponent(yggUrl)}`;

    // Dismiss alert raised by App.vue handleDrop after adding the server
    const dialogPromise = page.waitForEvent('dialog', { timeout: 10000 }).then(async (dialog) => {
      const msg = dialog.message();
      await dialog.dismiss().catch(() => {});
      return msg;
    }).catch(() => '');

    await page.evaluate((payload) => {
      const dt = new DataTransfer();
      dt.setData('text/plain', payload);
      const evt = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt });
      document.dispatchEvent(evt);
    }, dropPayload);

    await dialogPromise;

    await expect(async () => {
      const servers = await invokeTauri<Array<{ url: string; name: string }>>(page, 'fetch_authlib_servers');
      expect(servers.some((s) => s.url === yggUrl)).toBe(true);
    }).toPass({ timeout: 10000 });

    // Cleanup so 09-accounts-authlib starts clean
    await invokeTauri(page, 'remove_authlib_server', { url: yggUrl });
  });
});
