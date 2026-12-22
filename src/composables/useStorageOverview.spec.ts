import { describe, it, expect, vi, beforeEach } from 'vitest';
import type { StorageOverview, StorageScanProgress } from '../types/storage';

const mockInvoke = vi.hoisted(() => vi.fn());
const mockUnlisten = vi.hoisted(() => vi.fn());
let progressHandler: ((event: { payload: StorageScanProgress }) => void) | null = null;
const mockListen = vi.hoisted(() =>
  vi.fn(async (_event: string, cb: (event: { payload: StorageScanProgress }) => void) => {
    progressHandler = cb;
    return mockUnlisten;
  }),
);

vi.mock('@tauri-apps/api/core', () => ({ invoke: mockInvoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: mockListen }));

describe('useStorageOverview', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    progressHandler = null;
  });

  it('registers progress listener, scans storage, and handles actions', async () => {
    const fakeOverview: StorageOverview = {
      totalLogicalBytes: 1000,
      totalPhysicalBytes: 700,
      hardlinkSavedBytes: 300,
      totalReclaimableBytes: 200,
      minecraftBasePath: '/mc',
      dawnlandDirPath: '/dl',
      appDataDirPath: '/app',
      customJavaDirPath: null,
      scannedAtEpochMs: 1,
      volumes: [],
      categories: [],
      cleanableItems: [],
      instances: [],
      aiModels: [],
      aiEngine: { installed: false, sizeBytes: 0, logBytes: 0, isBusy: false, path: '' },
      jdks: [],
      databases: [],
      configsBytes: 0,
      configsFileCount: 0,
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
      activeBackgroundBytes: 0,
      staleBackgroundsBytes: 0,
    };

    mockInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'scan_storage_overview') {
        progressHandler?.({ payload: { stage: 'pools', progress: 2, total: 6 } });
        return fakeOverview;
      }
      if (cmd === 'clean_storage_categories') {
        return { freedBytes: 50, removedFiles: 2, categoryFreedBytes: {}, skippedItems: [] };
      }
      if (cmd === 'delete_storage_item') {
        return { freedBytes: 100, removedPath: '/dl/models/m.gguf' };
      }
      if (cmd === 'compact_storage_databases') {
        return {
          beforeBytes: 100,
          afterBytes: 70,
          freedBytes: 30,
          clearedTasks: true,
          compactedDatabases: ['tasks.db'],
          failedDatabases: [],
        };
      }
      return undefined;
    });

    const { useStorageOverview } = await import('./useStorageOverview');
    const store = useStorageOverview();

    const result = await store.scanStorage();
    expect(result).toEqual(fakeOverview);
    expect(store.hasScannedOnce.value).toBe(true);
    expect(store.isScanning.value).toBe(false);
    expect(store.scanProgress.value).toBeNull();
    expect(mockListen).toHaveBeenCalledWith('storage-scan-progress', expect.any(Function));

    const cleanReport = await store.cleanCategories(['temp_files']);
    expect(cleanReport.freedBytes).toBe(50);

    const delRes = await store.deleteItem({ kind: 'aiModel', filename: 'm.gguf' });
    expect(delRes.freedBytes).toBe(100);

    const compactRes = await store.compactDatabases(true);
    expect(compactRes.freedBytes).toBe(30);

    await store.openPath('/mc');
    expect(mockInvoke).toHaveBeenCalledWith('open_storage_path', { path: '/mc' });
  });

  it('captures scan error and resets scanning flag', async () => {
    mockInvoke.mockRejectedValueOnce(new Error('disk offline'));
    const { useStorageOverview } = await import('./useStorageOverview');
    const store = useStorageOverview();

    await expect(store.scanStorage()).rejects.toThrow('disk offline');
    expect(store.scanError.value).toBe('disk offline');
    expect(store.isScanning.value).toBe(false);
    expect(store.scanProgress.value).toBeNull();
  });
});
