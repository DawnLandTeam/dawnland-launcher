export interface ScreenshotItem {
  id: string;
  instanceId: string;
  filename: string;
  filePath: string;
  thumbnailPath: string | null;
  width: number | null;
  height: number | null;
  size: number;
  modifiedAt: number;
  takenAt: number;
  isFavorite: boolean;
}

export interface ScreenshotRef {
  instanceId: string;
  filename: string;
}

export interface ScreenshotOpError {
  instanceId: string;
  filename: string;
  error: string;
}

export interface DeleteScreenshotsResult {
  deleted: ScreenshotRef[];
  failed: ScreenshotOpError[];
}

export interface ExportScreenshotsResult {
  cancelled: boolean;
  exportedCount: number;
  failed: ScreenshotOpError[];
  targetDir: string | null;
}

export type ScreenshotSortBy = 'newest' | 'oldest' | 'name' | 'size';
