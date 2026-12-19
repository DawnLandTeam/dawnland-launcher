import { invoke } from '@tauri-apps/api/core';
import { createLogger } from '../utils/logger';
import type {
  DeleteScreenshotsResult,
  ExportScreenshotsResult,
  ScreenshotItem,
  ScreenshotRef,
} from '../types/screenshot';

const logger = createLogger('useScreenshots');

const resolvedThumbCache = new Map<string, string>();
const inflightThumbRequests = new Map<string, Promise<string | null>>();

function getThumbCacheKey(item: Pick<ScreenshotItem, 'instanceId' | 'filename' | 'modifiedAt' | 'size'>): string {
  return `${item.instanceId}/${item.filename}:${item.modifiedAt}:${item.size}`;
}

export async function listScreenshots(instanceId?: string | null): Promise<ScreenshotItem[]> {
  const normalized = instanceId?.trim() || null;
  const items = await invoke<ScreenshotItem[]>('list_screenshots', {
    instanceId: normalized,
  });
  for (const item of items) {
    if (item.thumbnailPath) {
      resolvedThumbCache.set(getThumbCacheKey(item), item.thumbnailPath);
    }
  }
  return items;
}

export function getCachedThumbnailPath(item: ScreenshotItem): string | null {
  if (item.thumbnailPath) {
    return item.thumbnailPath;
  }
  return resolvedThumbCache.get(getThumbCacheKey(item)) ?? null;
}

export async function requestThumbnail(item: ScreenshotItem): Promise<string | null> {
  const cached = getCachedThumbnailPath(item);
  if (cached) {
    return cached;
  }

  const key = getThumbCacheKey(item);
  const existing = inflightThumbRequests.get(key);
  if (existing) {
    return existing;
  }

  const request = invoke<string>('get_screenshot_thumbnail', {
    instanceId: item.instanceId,
    filename: item.filename,
  })
    .then((path) => {
      if (path) {
        resolvedThumbCache.set(key, path);
      }
      return path || null;
    })
    .catch((err) => {
      logger.warn(`Failed to generate thumbnail for ${item.instanceId}/${item.filename}:`, err);
      return null;
    })
    .finally(() => {
      inflightThumbRequests.delete(key);
    });

  inflightThumbRequests.set(key, request);
  return request;
}

export async function setScreenshotFavorite(
  instanceId: string,
  filename: string,
  favorite: boolean,
): Promise<boolean> {
  return invoke<boolean>('set_screenshot_favorite', {
    instanceId,
    filename,
    favorite,
  });
}

export async function renameScreenshot(
  instanceId: string,
  oldFilename: string,
  newStem: string,
): Promise<ScreenshotItem> {
  const updated = await invoke<ScreenshotItem>('rename_screenshot', {
    instanceId,
    oldFilename,
    newStem,
  });
  if (updated.thumbnailPath) {
    resolvedThumbCache.set(getThumbCacheKey(updated), updated.thumbnailPath);
  }
  return updated;
}

export async function deleteScreenshots(items: ScreenshotRef[]): Promise<DeleteScreenshotsResult> {
  return invoke<DeleteScreenshotsResult>('delete_screenshots', { items });
}

export async function copyScreenshotToClipboard(
  instanceId: string,
  filename: string,
): Promise<void> {
  await invoke('copy_screenshot_to_clipboard', {
    instanceId,
    filename,
  });
}

export async function revealScreenshot(instanceId: string, filename: string): Promise<void> {
  await invoke('reveal_screenshot', {
    instanceId,
    filename,
  });
}

export async function openScreenshotsFolder(instanceId: string): Promise<void> {
  await invoke('open_instance_subfolder', {
    versionId: instanceId,
    subfolder: 'screenshots',
  });
}

export async function exportScreenshots(
  items: ScreenshotRef[],
  dialogTitle?: string,
): Promise<ExportScreenshotsResult> {
  return invoke<ExportScreenshotsResult>('export_screenshots', {
    items,
    dialogTitle: dialogTitle ?? null,
  });
}

export function __clearScreenshotThumbCacheForTesting(): void {
  resolvedThumbCache.clear();
  inflightThumbRequests.clear();
}

export function useScreenshots() {
  return {
    listScreenshots,
    getCachedThumbnailPath,
    requestThumbnail,
    setScreenshotFavorite,
    renameScreenshot,
    deleteScreenshots,
    copyScreenshotToClipboard,
    revealScreenshot,
    openScreenshotsFolder,
    exportScreenshots,
  };
}
