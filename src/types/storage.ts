export type CleanableCategoryId =
  | 'pool_orphans'
  | 'shared_assets_libraries'
  | 'temp_files'
  | 'caches'
  | 'logs_and_crashes'
  | 'instance_natives';

export type StorageCategoryId =
  | 'instances'
  | 'shared_game_files'
  | 'mod_pool'
  | 'ai_models'
  | 'ai_engine'
  | 'portable_jdks'
  | 'caches'
  | 'temp_files'
  | 'logs_and_crashes'
  | 'instance_natives'
  | 'databases_and_configs'
  | 'global_assets';

export interface StorageScanProgress {
  stage: string;
  progress: number;
  total: number;
}

export interface DiskVolumeInfo {
  mountPoint: string;
  name: string;
  totalBytes: number;
  availableBytes: number;
  usedBytes: number;
  isPrimary: boolean;
  roles: string[];
}

export interface StorageCategorySummary {
  id: string;
  logicalBytes: number;
  physicalBytes: number;
  reclaimableBytes: number;
  fileCount: number;
  tier: number;
  path: string;
  cleanableId: string | null;
}

export interface InstanceStorageItem {
  id: string;
  displayName: string;
  logicalBytes: number;
  exclusiveReclaimableBytes: number;
  sharedHardlinkBytes: number;
  cleanableBytes: number;
  logsBytes: number;
  crashReportsBytes: number;
  nativesBytes: number;
  fileCount: number;
  isRunning: boolean;
  path: string;
}

export interface AiModelStorageItem {
  filename: string;
  sizeBytes: number;
  path: string;
}

export interface AiEngineStorageItem {
  installed: boolean;
  sizeBytes: number;
  logBytes: number;
  isBusy: boolean;
  path: string;
}

export interface JdkStorageItem {
  name: string;
  path: string;
  source: string;
  sizeBytes: number;
  isInUse: boolean;
}

export interface DatabaseStorageItem {
  id: string;
  filename: string;
  sizeBytes: number;
  walShmBytes: number;
  exists: boolean;
  path: string;
}

export interface StorageOverview {
  totalLogicalBytes: number;
  totalPhysicalBytes: number;
  hardlinkSavedBytes: number;
  totalReclaimableBytes: number;
  minecraftBasePath: string;
  dawnlandDirPath: string;
  appDataDirPath: string | null;
  customJavaDirPath: string | null;
  scannedAtEpochMs: number;
  volumes: DiskVolumeInfo[];
  categories: StorageCategorySummary[];
  cleanableItems: StorageCategorySummary[];
  instances: InstanceStorageItem[];
  aiModels: AiModelStorageItem[];
  aiEngine: AiEngineStorageItem;
  jdks: JdkStorageItem[];
  databases: DatabaseStorageItem[];
  configsBytes: number;
  configsFileCount: number;
  activeBackgroundBytes: number;
  staleBackgroundsBytes: number;
  screenshotThumbsBytes: number;
  modCacheBytes: number;
  versionCacheBytes: number;
  tempBytes: number;
  launcherLogsBytes: number;
  launcherLogsReclaimableBytes: number;
  instanceLogsBytes: number;
  instanceCrashReportsBytes: number;
  instanceNativesBytes: number;
  aiEngineLogBytes: number;
}

export interface SkippedCleanupItem {
  category: string;
  target: string;
  reason: string;
}

export interface StorageCleanReport {
  freedBytes: number;
  removedFiles: number;
  categoryFreedBytes: Record<string, number>;
  skippedItems: SkippedCleanupItem[];
}

export type DeleteStorageTarget =
  | { kind: 'aiModel'; filename: string }
  | { kind: 'aiEngine' }
  | { kind: 'portableJdk'; path: string };

export interface DeleteStorageItemResult {
  freedBytes: number;
  removedPath: string;
}

export interface DatabaseCompactReport {
  beforeBytes: number;
  afterBytes: number;
  freedBytes: number;
  clearedTasks: boolean;
  compactedDatabases: string[];
  failedDatabases: string[];
}
