import { describe, it, expect, vi, beforeEach } from 'vitest';
import {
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
  __clearScreenshotThumbCacheForTesting,
  useScreenshots,
} from './useScreenshots';
import type { ScreenshotItem } from '../types/screenshot';

const mockInvoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', () => ({ invoke: mockInvoke }));

const sampleItem: ScreenshotItem = {
  id: 'Inst1/shot.png',
  instanceId: 'Inst1',
  filename: 'shot.png',
  filePath: '/mc/versions/Inst1/screenshots/shot.png',
  thumbnailPath: null,
  width: 1920,
  height: 1080,
  size: 1024,
  modifiedAt: 1700000000000,
  takenAt: 1700000000000,
  isFavorite: false,
};

describe('useScreenshots', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    __clearScreenshotThumbCacheForTesting();
  });

  it('lists screenshots and caches returned thumbnail paths', async () => {
    mockInvoke.mockResolvedValueOnce([{ ...sampleItem, thumbnailPath: '/thumbs/1.jpg' }]);
    const list = await listScreenshots('  Inst1  ');
    expect(mockInvoke).toHaveBeenCalledWith('list_screenshots', { instanceId: 'Inst1' });
    expect(list).toHaveLength(1);
    expect(getCachedThumbnailPath(sampleItem)).toBe('/thumbs/1.jpg');
  });

  it('deduplicates inflight thumbnail requests and handles errors gracefully', async () => {
    let resolveThumb!: (v: string) => void;
    mockInvoke.mockImplementationOnce(
      () =>
        new Promise<string>((resolve) => {
          resolveThumb = resolve;
        }),
    );
    const p1 = requestThumbnail(sampleItem);
    const p2 = requestThumbnail(sampleItem);
    resolveThumb('/thumbs/generated.jpg');
    const [r1, r2] = await Promise.all([p1, p2]);
    expect(r1).toBe('/thumbs/generated.jpg');
    expect(r2).toBe('/thumbs/generated.jpg');
    expect(mockInvoke).toHaveBeenCalledTimes(1);

    // Subsequent request hits cache
    expect(await requestThumbnail(sampleItem)).toBe('/thumbs/generated.jpg');
    expect(mockInvoke).toHaveBeenCalledTimes(1);

    // Error returns null
    const other: ScreenshotItem = { ...sampleItem, filename: 'fail.png', id: 'Inst1/fail.png' };
    mockInvoke.mockRejectedValueOnce(new Error('decode failed'));
    expect(await requestThumbnail(other)).toBeNull();
  });

  it('invokes favorite, rename, delete, copy, reveal, open folder, and export commands', async () => {
    mockInvoke.mockResolvedValueOnce(true);
    expect(await setScreenshotFavorite('Inst1', 'shot.png', true)).toBe(true);
    expect(mockInvoke).toHaveBeenLastCalledWith('set_screenshot_favorite', {
      instanceId: 'Inst1',
      filename: 'shot.png',
      favorite: true,
    });

    const renamed: ScreenshotItem = { ...sampleItem, filename: 'new.png', thumbnailPath: '/thumbs/new.jpg' };
    mockInvoke.mockResolvedValueOnce(renamed);
    expect(await renameScreenshot('Inst1', 'shot.png', 'new')).toEqual(renamed);
    expect(getCachedThumbnailPath({ ...renamed, thumbnailPath: null })).toBe('/thumbs/new.jpg');

    mockInvoke.mockResolvedValueOnce({ deletedCount: 1, failed: [] });
    expect(await deleteScreenshots([{ instanceId: 'Inst1', filename: 'new.png' }])).toEqual({
      deletedCount: 1,
      failed: [],
    });

    mockInvoke.mockResolvedValueOnce(undefined);
    await copyScreenshotToClipboard('Inst1', 'new.png');
    mockInvoke.mockResolvedValueOnce(undefined);
    await revealScreenshot('Inst1', 'new.png');
    mockInvoke.mockResolvedValueOnce(undefined);
    await openScreenshotsFolder('Inst1');
    expect(mockInvoke).toHaveBeenLastCalledWith('open_instance_subfolder', {
      versionId: 'Inst1',
      subfolder: 'screenshots',
    });

    mockInvoke.mockResolvedValueOnce({ exportedCount: 1, cancelled: false, failed: [] });
    await exportScreenshots([{ instanceId: 'Inst1', filename: 'new.png' }]);
    expect(mockInvoke).toHaveBeenLastCalledWith('export_screenshots', {
      items: [{ instanceId: 'Inst1', filename: 'new.png' }],
      dialogTitle: null,
    });

    expect(typeof useScreenshots().listScreenshots).toBe('function');
  });
});
