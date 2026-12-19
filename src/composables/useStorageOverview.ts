import { ref } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  CleanableCategoryId,
  DatabaseCompactReport,
  DeleteStorageItemResult,
  DeleteStorageTarget,
  StorageCleanReport,
  StorageOverview,
  StorageScanProgress,
} from '../types/storage';
import { createLogger } from '../utils/logger';

const logger = createLogger('Storage');

const overview = ref<StorageOverview | null>(null);
const isScanning = ref(false);
const hasScannedOnce = ref(false);
const scanProgress = ref<StorageScanProgress | null>(null);
const scanError = ref<string | null>(null);

let unlistenProgress: UnlistenFn | null = null;
let listenerPromise: Promise<void> | null = null;

async function ensureProgressListener(): Promise<void> {
  if (unlistenProgress) return;
  if (!listenerPromise) {
    listenerPromise = listen<StorageScanProgress>('storage-scan-progress', (event) => {
      scanProgress.value = event.payload;
    })
      .then((unlisten) => {
        unlistenProgress = unlisten;
      })
      .catch((err) => {
        logger.warn('Failed to register storage-scan-progress listener:', err);
      })
      .finally(() => {
        listenerPromise = null;
      });
  }
  await listenerPromise;
}

export function useStorageOverview() {
  async function scanStorage(): Promise<StorageOverview | null> {
    if (isScanning.value) return overview.value;
    await ensureProgressListener();
    isScanning.value = true;
    scanError.value = null;
    scanProgress.value = { stage: 'instances', progress: 0, total: 6 };
    try {
      const result = await invoke<StorageOverview>('scan_storage_overview');
      overview.value = result;
      hasScannedOnce.value = true;
      return result;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      scanError.value = message;
      logger.error('Failed to scan storage overview:', err);
      throw err;
    } finally {
      isScanning.value = false;
      scanProgress.value = null;
    }
  }

  async function cleanCategories(categories: CleanableCategoryId[]): Promise<StorageCleanReport> {
    const report = await invoke<StorageCleanReport>('clean_storage_categories', { categories });
    logger.info(`Storage cleanup finished: freed=${report.freedBytes}, removed=${report.removedFiles}`);
    return report;
  }

  async function deleteItem(target: DeleteStorageTarget): Promise<DeleteStorageItemResult> {
    const result = await invoke<DeleteStorageItemResult>('delete_storage_item', { target });
    logger.info(`Deleted storage item: freed=${result.freedBytes}`);
    return result;
  }

  async function compactDatabases(clearFinishedTasks: boolean): Promise<DatabaseCompactReport> {
    const report = await invoke<DatabaseCompactReport>('compact_storage_databases', {
      clearFinishedTasks,
    });
    logger.info(`Database compaction finished: freed=${report.freedBytes}`);
    return report;
  }

  async function openPath(path: string): Promise<void> {
    await invoke<void>('open_storage_path', { path });
  }

  return {
    overview,
    isScanning,
    hasScannedOnce,
    scanProgress,
    scanError,
    scanStorage,
    cleanCategories,
    deleteItem,
    compactDatabases,
    openPath,
  };
}
