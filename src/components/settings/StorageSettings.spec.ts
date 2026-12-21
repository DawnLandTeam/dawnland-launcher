import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils';
import i18n from '../../i18n';
import type { StorageOverview } from '../../types/storage';

const mockInvoke = vi.hoisted(() => vi.fn());
const mockListen = vi.hoisted(() => vi.fn().mockResolvedValue(async () => {}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: mockInvoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: mockListen }));
vi.mock('../../composables/useToast', () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
  },
}));

const MOCK_OVERVIEW: StorageOverview = {
  totalLogicalBytes: 1024 * 1024 * 100,
  totalPhysicalBytes: 1024 * 1024 * 70,
  hardlinkSavedBytes: 1024 * 1024 * 30,
  totalReclaimableBytes: 1024 * 1024 * 15,
  minecraftBasePath: 'D:\\Game\\.minecraft',
  dawnlandDirPath: 'D:\\Game\\.dawnland',
  appDataDirPath: 'C:\\Users\\Test\\AppData\\Roaming\\DLML',
  customJavaDirPath: null,
  scannedAtEpochMs: 1700000000000,
  volumes: [
    {
      mountPoint: 'D:\\',
      name: 'Data',
      totalBytes: 1024 * 1024 * 1024 * 200,
      availableBytes: 1024 * 1024 * 1024 * 120,
      usedBytes: 1024 * 1024 * 1024 * 80,
      isPrimary: true,
      roles: ['minecraft', 'dawnland'],
    },
  ],
  categories: [
    {
      id: 'instances',
      logicalBytes: 1024 * 1024 * 40,
      physicalBytes: 1024 * 1024 * 20,
      reclaimableBytes: 0,
      fileCount: 120,
      tier: 3,
      path: 'D:\\Game\\.minecraft\\versions',
      cleanableId: null,
    },
    {
      id: 'ai_models',
      logicalBytes: 1024 * 1024 * 30,
      physicalBytes: 1024 * 1024 * 30,
      reclaimableBytes: 1024 * 1024 * 30,
      fileCount: 1,
      tier: 2,
      path: 'D:\\Game\\.dawnland\\models',
      cleanableId: null,
    },
    {
      id: 'caches',
      logicalBytes: 1024 * 1024 * 15,
      physicalBytes: 1024 * 1024 * 15,
      reclaimableBytes: 1024 * 1024 * 15,
      fileCount: 50,
      tier: 1,
      path: 'D:\\Game\\.dawnland\\cache',
      cleanableId: 'caches',
    },
  ],
  cleanableItems: [
    {
      id: 'pool_orphans',
      logicalBytes: 1024 * 1024 * 5,
      physicalBytes: 1024 * 1024 * 5,
      reclaimableBytes: 1024 * 1024 * 5,
      fileCount: 2,
      tier: 1,
      path: 'D:\\Game\\.dawnland\\pools',
      cleanableId: 'pool_orphans',
    },
    {
      id: 'caches',
      logicalBytes: 1024 * 1024 * 10,
      physicalBytes: 1024 * 1024 * 10,
      reclaimableBytes: 1024 * 1024 * 10,
      fileCount: 20,
      tier: 1,
      path: 'D:\\Game\\.dawnland\\cache',
      cleanableId: 'caches',
    },
  ],
  instances: [
    {
      id: 'InstA',
      displayName: 'Instance Alpha',
      logicalBytes: 1024 * 1024 * 40,
      exclusiveReclaimableBytes: 1024 * 1024 * 20,
      sharedHardlinkBytes: 1024 * 1024 * 20,
      cleanableBytes: 1024 * 1024 * 2,
      logsBytes: 1024 * 1024,
      crashReportsBytes: 0,
      nativesBytes: 1024 * 1024,
      fileCount: 120,
      isRunning: false,
      path: 'D:\\Game\\.minecraft\\versions\\InstA',
    },
  ],
  aiModels: [
    {
      filename: 'tiny.gguf',
      sizeBytes: 1024 * 1024 * 30,
      path: 'D:\\Game\\.dawnland\\models\\tiny.gguf',
    },
  ],
  aiEngine: {
    installed: true,
    sizeBytes: 1024 * 1024 * 5,
    logBytes: 4096,
    isBusy: false,
    path: 'D:\\Game\\.dawnland\\ai_engine',
  },
  jdks: [],
  databases: [
    {
      id: 'tasks',
      filename: 'tasks.db',
      sizeBytes: 1024 * 1024,
      walShmBytes: 4096,
      exists: true,
      path: 'D:\\Game\\.dawnland\\tasks.db',
    },
  ],
  configsBytes: 8192,
  configsFileCount: 5,
  activeBackgroundBytes: 0,
  staleBackgroundsBytes: 0,
  screenshotThumbsBytes: 0,
  modCacheBytes: 0,
  versionCacheBytes: 0,
  tempBytes: 0,
  launcherLogsBytes: 0,
  launcherLogsReclaimableBytes: 0,
  instanceLogsBytes: 0,
  instanceCrashReportsBytes: 0,
  instanceNativesBytes: 0,
  aiEngineLogBytes: 0,
};

const STORAGE_PROPS = {
  enableGlobalModCache: true,
  autoCleanCache: true,
  cacheRetentionPolicy: 'immediate' as const,
  autoCleanSharedAssets: false,
  lastGcReport: null,
};

describe('StorageSettings.vue', () => {
  const wrappers: VueWrapper[] = [];

  beforeEach(async () => {
    vi.resetModules();
    mockInvoke.mockReset();
    mockListen.mockClear();
    i18n.global.locale.value = 'zh-CN';

    mockInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'scan_storage_overview') return MOCK_OVERVIEW;
      if (cmd === 'clean_storage_categories') {
        return {
          freedBytes: 1024 * 1024 * 10,
          removedFiles: 5,
          categoryFreedBytes: { caches: 1024 * 1024 * 10 },
          skippedItems: [],
        };
      }
      if (cmd === 'delete_storage_item') {
        return {
          freedBytes: 1024 * 1024 * 30,
          removedPath: 'D:\\Game\\.dawnland\\models\\tiny.gguf',
        };
      }
      if (cmd === 'compact_storage_databases') {
        return {
          beforeBytes: 1024 * 1024,
          afterBytes: 512 * 1024,
          freedBytes: 512 * 1024,
          clearedTasks: false,
          compactedDatabases: ['tasks.db'],
          failedDatabases: [],
        };
      }
      return undefined;
    });

    const { default: StorageSettings } = await import('./StorageSettings.vue');
    const wrapper = mount(StorageSettings, {
      global: { plugins: [i18n] },
      props: STORAGE_PROPS,
      attachTo: document.body,
    });
    wrappers.push(wrapper);
    await flushPromises();
  });

  afterEach(() => {
    while (wrappers.length > 0) {
      wrappers.pop()?.unmount();
    }
    document.body.innerHTML = '';
  });

  it('auto-scans on mount and renders segmented bar, hardlink savings, and volumes section', () => {
    const wrapper = wrappers[0];
    expect(mockInvoke).toHaveBeenCalledWith('scan_storage_overview');
    expect(wrapper.find('[data-testid="storage-segmented-bar"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="storage-hardlink-saved"]').text()).toContain('30 MB');
    expect(wrapper.find('[data-testid="storage-volumes-section"]').exists()).toBe(true);
  });

  it('invokes clean_storage_categories and re-scans after clicking clean button', async () => {
    const wrapper = wrappers[0];
    await wrapper.find('[data-testid="storage-clean-btn"]').trigger('click');
    await flushPromises();

    expect(mockInvoke).toHaveBeenCalledWith(
      'clean_storage_categories',
      expect.objectContaining({ categories: expect.any(Array) }),
    );
    const scanCalls = mockInvoke.mock.calls.filter(([cmd]) => cmd === 'scan_storage_overview');
    expect(scanCalls).toHaveLength(2);
  });

  it('opens confirmation dialog before invoking delete_storage_item for an AI model', async () => {
    const wrapper = wrappers[0];
    const aiToggle = wrapper
      .findAll('button')
      .find((btn) => btn.text().includes('本地 AI 模型与推理引擎'));
    expect(aiToggle).toBeDefined();
    await aiToggle!.trigger('click');
    await flushPromises();

    const deleteBtn = wrapper.find('[data-testid="delete-ai-model-tiny.gguf"]');
    expect(deleteBtn.exists()).toBe(true);
    await deleteBtn.trigger('click');
    await flushPromises();

    // Not deleted until user confirms in AlertDialog
    expect(mockInvoke).not.toHaveBeenCalledWith('delete_storage_item', expect.anything());

    const confirmBtn = document.body.querySelector(
      '[data-testid="confirm-delete-storage-item-btn"]',
    ) as HTMLButtonElement | null;
    expect(confirmBtn).not.toBeNull();
    confirmBtn!.click();
    await flushPromises();

    expect(mockInvoke).toHaveBeenCalledWith('delete_storage_item', {
      target: { kind: 'aiModel', filename: 'tiny.gguf' },
    });
  });

  it('invokes compact_storage_databases from the databases section', async () => {
    const wrapper = wrappers[0];
    const dbToggle = wrapper
      .findAll('button')
      .find((btn) => btn.text().includes('数据库与配置文件'));
    expect(dbToggle).toBeDefined();
    await dbToggle!.trigger('click');
    await flushPromises();

    const compactBtn = wrapper.find('[data-testid="compact-db-btn"]');
    expect(compactBtn.exists()).toBe(true);
    await compactBtn.trigger('click');
    await flushPromises();

    expect(mockInvoke).toHaveBeenCalledWith('compact_storage_databases', {
      clearFinishedTasks: false,
    });
  });
});
