<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import {
  AlertTriangle,
  Bot,
  ChevronDown,
  CircleHelp,
  Coffee,
  Database,
  FolderOpen,
  Gamepad2,
  HardDrive,
  Layers,
  Loader2,
  Package,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Trash2,
} from '@lucide/vue';
import DButton from '../ui/DButton.vue';
import DSelect from '../ui/DSelect.vue';
import DTooltip from '../ui/DTooltip.vue';
import { AlertDialog, AlertDialogDescription, AlertDialogTitle } from '../ui/alert-dialog';
import { useStorageOverview } from '../../composables/useStorageOverview';
import { toast } from '../../composables/useToast';
import type { CacheGcReport, CacheRetentionPolicy } from '../../types/resourceNaming';
import type {
  CleanableCategoryId,
  DatabaseCompactReport,
  DeleteStorageTarget,
  StorageCleanReport,
} from '../../types/storage';
import { getErrorMessage } from '../../utils/error';
import { formatBytes } from '../../utils/format';
import { createLogger } from '../../utils/logger';

const logger = createLogger('StorageSettings');
const { t } = useI18n();

const props = defineProps<{
  enableGlobalModCache: boolean;
  autoCleanCache: boolean;
  cacheRetentionPolicy: CacheRetentionPolicy;
  autoCleanSharedAssets: boolean;
  lastGcReport: CacheGcReport | null;
}>();

const emit = defineEmits<{
  'update:enableGlobalModCache': [value: boolean];
  'update:autoCleanCache': [value: boolean];
  'update:cacheRetentionPolicy': [value: CacheRetentionPolicy];
  'update:autoCleanSharedAssets': [value: boolean];
  'save-policy': [];
}>();

const {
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
} = useStorageOverview();

const CATEGORY_COLORS: Record<string, string> = {
  instances: 'bg-blue-500',
  shared_game_files: 'bg-indigo-500',
  mod_pool: 'bg-emerald-500',
  ai_models: 'bg-purple-500',
  ai_engine: 'bg-fuchsia-500',
  portable_jdks: 'bg-amber-500',
  caches: 'bg-cyan-500',
  temp_files: 'bg-rose-500',
  logs_and_crashes: 'bg-orange-500',
  instance_natives: 'bg-teal-500',
  databases_and_configs: 'bg-slate-500',
  global_assets: 'bg-lime-500',
};

const selectedCleanables = ref<CleanableCategoryId[]>([
  'pool_orphans',
  'temp_files',
  'caches',
  'logs_and_crashes',
  'instance_natives',
]);
const isCleaning = ref(false);
const lastCleanReport = ref<StorageCleanReport | null>(null);

const clearFinishedTasks = ref(false);
const isCompacting = ref(false);
const lastCompactReport = ref<DatabaseCompactReport | null>(null);

const expandedInstances = ref(false);
const expandedAi = ref(false);
const expandedJdks = ref(false);
const expandedDatabases = ref(false);
const expandedCacheDetails = ref(false);

const pendingDeleteTarget = ref<DeleteStorageTarget | null>(null);
const pendingDeleteLabel = ref('');
const isDeleting = ref(false);

const hoveredCategoryId = ref<string | null>(null);

const cacheRetentionOptions = computed(() => [
  { label: t('settings.general.cacheRetentionImmediate'), value: 'immediate' },
  { label: t('settings.general.cacheRetention24h'), value: '24h' },
  { label: t('settings.general.cacheRetention7d'), value: '7d' },
]);

const primaryVolume = computed(() => {
  const vols = overview.value?.volumes ?? [];
  return vols.find((v) => v.isPrimary) ?? vols[0] ?? null;
});

const extraVolumes = computed(() => {
  const primary = primaryVolume.value;
  return (overview.value?.volumes ?? []).filter((v) => v !== primary);
});

const volumeUsedPercent = computed(() => {
  const vol = primaryVolume.value;
  if (!vol || vol.totalBytes <= 0) return 0;
  return Math.min(100, Math.round((vol.usedBytes / vol.totalBytes) * 100));
});

const segmentedCategories = computed(() => {
  const data = overview.value;
  if (!data || data.totalPhysicalBytes <= 0) return [];
  const total = data.totalPhysicalBytes;
  return data.categories
    .filter((cat) => cat.physicalBytes > 0)
    .sort((a, b) => b.physicalBytes - a.physicalBytes)
    .map((cat) => {
      const percent = (cat.physicalBytes / total) * 100;
      return {
        ...cat,
        percent,
        colorClass: CATEGORY_COLORS[cat.id] ?? 'bg-zinc-500',
      };
    });
});

const hoveredCategory = computed(() => {
  if (!hoveredCategoryId.value) return null;
  return segmentedCategories.value.find((c) => c.id === hoveredCategoryId.value) ?? null;
});

const selectedReclaimableBytes = computed(() => {
  const items = overview.value?.cleanableItems ?? [];
  const selectedSet = new Set<string>(selectedCleanables.value);
  return items
    .filter((item) => selectedSet.has(item.id))
    .reduce((sum, item) => sum + item.reclaimableBytes, 0);
});

const allCleanablesSelected = computed(() => {
  const items = overview.value?.cleanableItems ?? [];
  return items.length > 0 && selectedCleanables.value.length === items.length;
});

const lastScannedText = computed(() => {
  const ts = overview.value?.scannedAtEpochMs;
  if (!ts) return '';
  return new Date(ts).toLocaleTimeString();
});

const progressPercent = computed(() => {
  const prog = scanProgress.value;
  if (!prog || prog.total <= 0) return 0;
  return Math.min(100, Math.round((prog.progress / prog.total) * 100));
});

const totalDbBytes = computed(() => {
  const dbs = overview.value?.databases ?? [];
  return dbs.reduce((sum, db) => sum + db.sizeBytes + db.walShmBytes, 0);
});

const totalDbWalShmBytes = computed(() => {
  const dbs = overview.value?.databases ?? [];
  return dbs.reduce((sum, db) => sum + db.walShmBytes, 0);
});

const sharedGameSummary = computed(
  () => overview.value?.categories.find((c) => c.id === 'shared_game_files') ?? null,
);
const modPoolSummary = computed(
  () => overview.value?.categories.find((c) => c.id === 'mod_pool') ?? null,
);
const globalAssetsSummary = computed(
  () => overview.value?.categories.find((c) => c.id === 'global_assets') ?? null,
);

onMounted(() => {
  if (!hasScannedOnce.value && !isScanning.value) {
    void handleScan();
  }
});

async function handleScan(): Promise<void> {
  try {
    await scanStorage();
  } catch (err) {
    toast.error(t('settings.storage.scanFailed'), getErrorMessage(err));
  }
}

function toggleCleanable(id: string): void {
  const typedId = id as CleanableCategoryId;
  const idx = selectedCleanables.value.indexOf(typedId);
  if (idx >= 0) {
    selectedCleanables.value.splice(idx, 1);
  } else {
    selectedCleanables.value.push(typedId);
  }
}

function toggleSelectAllCleanables(): void {
  const items = overview.value?.cleanableItems ?? [];
  if (allCleanablesSelected.value) {
    selectedCleanables.value = [];
  } else {
    selectedCleanables.value = items.map((i) => i.id as CleanableCategoryId);
  }
}

async function handleCleanSelected(): Promise<void> {
  if (isCleaning.value || selectedCleanables.value.length === 0) {
    if (selectedCleanables.value.length === 0) {
      toast.info(t('settings.storage.cleanable.noSelection'));
    }
    return;
  }
  isCleaning.value = true;
  try {
    const report = await cleanCategories([...selectedCleanables.value]);
    lastCleanReport.value = report;
    toast.success(
      t('settings.storage.cleanable.cleanSuccess', {
        freed: formatBytes(report.freedBytes, 1),
        count: report.removedFiles,
      }),
    );
    if (report.skippedItems.length > 0) {
      toast.info(
        t('settings.storage.cleanable.cleanSkipped', {
          skipped: report.skippedItems.length,
        }),
      );
    }
    await scanStorage();
  } catch (err) {
    logger.error('Failed to clean storage categories:', err);
    toast.error(t('common.operationFailed'), getErrorMessage(err));
  } finally {
    isCleaning.value = false;
  }
}

function requestDelete(target: DeleteStorageTarget, label: string): void {
  pendingDeleteTarget.value = target;
  pendingDeleteLabel.value = label;
}

function cancelDelete(): void {
  if (isDeleting.value) return;
  pendingDeleteTarget.value = null;
  pendingDeleteLabel.value = '';
}

async function confirmDelete(): Promise<void> {
  const target = pendingDeleteTarget.value;
  if (!target || isDeleting.value) return;
  isDeleting.value = true;
  try {
    const res = await deleteItem(target);
    toast.success(
      t('settings.storage.delete.success', {
        name: pendingDeleteLabel.value,
        freed: formatBytes(res.freedBytes, 1),
      }),
    );
    pendingDeleteTarget.value = null;
    pendingDeleteLabel.value = '';
    await scanStorage();
  } catch (err) {
    const msg = getErrorMessage(err);
    logger.error('Failed to delete storage item:', err);
    if (msg.includes('AI_ENGINE_BUSY')) {
      toast.error(t('settings.storage.delete.failed'), t('settings.storage.delete.busyAi'));
    } else if (msg.includes('JDK_IN_USE')) {
      toast.error(t('settings.storage.delete.failed'), t('settings.storage.delete.jdkInUse'));
    } else {
      toast.error(t('settings.storage.delete.failed'), msg);
    }
  } finally {
    isDeleting.value = false;
  }
}

async function handleCompactDatabases(): Promise<void> {
  if (isCompacting.value) return;
  isCompacting.value = true;
  try {
    const report = await compactDatabases(clearFinishedTasks.value);
    lastCompactReport.value = report;
    if (report.failedDatabases.length > 0) {
      toast.info(
        t('settings.storage.databases.compactPartial', {
          count: report.compactedDatabases.length,
          freed: formatBytes(report.freedBytes, 1),
        }),
      );
    } else {
      toast.success(
        t('settings.storage.databases.compactSuccess', {
          before: formatBytes(report.beforeBytes, 1),
          after: formatBytes(report.afterBytes, 1),
          freed: formatBytes(report.freedBytes, 1),
        }),
      );
    }
    await scanStorage();
  } catch (err) {
    logger.error('Failed to compact databases:', err);
    toast.error(t('common.operationFailed'), getErrorMessage(err));
  } finally {
    isCompacting.value = false;
  }
}

async function handleOpenPath(path: string): Promise<void> {
  try {
    await openPath(path);
  } catch (err) {
    logger.warn('Failed to open storage path:', err);
    toast.error(t('settings.storage.breakdown.openFolderFailed'), getErrorMessage(err));
  }
}

function getSkipReasonLabel(reason: string): string {
  const key = `settings.storage.skipReasons.${reason}`;
  const translated = t(key);
  return translated === key ? reason : translated;
}

function getVolumeRoleLabel(role: string): string {
  const key = `settings.storage.volumeRoles.${role}`;
  const translated = t(key);
  return translated === key ? role : translated;
}

function getStageLabel(stage: string): string {
  const key = `settings.storage.stages.${stage}`;
  const translated = t(key);
  return translated === key ? stage : translated;
}

const deleteConfirmTitle = computed(() => {
  const target = pendingDeleteTarget.value;
  if (!target) return '';
  if (target.kind === 'portableJdk') return t('settings.storage.jdks.deleteConfirmTitle');
  return t('settings.storage.ai.deleteConfirmTitle');
});

const deleteConfirmDescription = computed(() => {
  const target = pendingDeleteTarget.value;
  if (!target) return '';
  if (target.kind === 'aiModel') {
    return t('settings.storage.ai.deleteModelConfirmDesc', { name: pendingDeleteLabel.value });
  }
  if (target.kind === 'aiEngine') {
    return t('settings.storage.ai.deleteEngineConfirmDesc');
  }
  return t('settings.storage.jdks.deleteConfirmDesc', { name: pendingDeleteLabel.value });
});

function onToggleGlobalModCache(event: Event): void {
  const checked = (event.target as HTMLInputElement).checked;
  emit('update:enableGlobalModCache', checked);
  emit('save-policy');
}

function onToggleAutoCleanCache(event: Event): void {
  const checked = (event.target as HTMLInputElement).checked;
  emit('update:autoCleanCache', checked);
  emit('save-policy');
}

function onChangeRetentionPolicy(val: string | number | boolean | null): void {
  if (val === 'immediate' || val === '24h' || val === '7d') {
    emit('update:cacheRetentionPolicy', val);
    emit('save-policy');
  }
}

function onToggleAutoCleanSharedAssets(event: Event): void {
  const checked = (event.target as HTMLInputElement).checked;
  emit('update:autoCleanSharedAssets', checked);
  emit('save-policy');
}
</script>

<template>
  <div class="space-y-4">
    <!-- 1. Overview & Segmented Bar Card -->
    <div
      data-testid="storage-overview-card"
      class="rounded-lg border border-white/20 bg-white/60 p-5 dark:bg-zinc-900/60 backdrop-blur-md shadow-sm space-y-4"
    >
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div class="space-y-1">
          <h2 class="text-lg font-semibold flex items-center gap-2 text-foreground">
            <HardDrive :size="19" class="text-primary shrink-0" />
            {{ $t('settings.storage.title') }}
          </h2>
          <p class="text-xs text-muted-foreground">
            {{ $t('settings.storage.subtitle') }}
            <span v-if="lastScannedText" class="ml-2 opacity-75">
              · {{ $t('settings.storage.lastScanned') }} {{ lastScannedText }}
            </span>
          </p>
        </div>

        <DButton
          data-testid="storage-rescan-btn"
          variant="outline"
          size="sm"
          :disabled="isScanning"
          @click="handleScan"
        >
          <Loader2 v-if="isScanning" class="w-4 h-4 mr-1.5 animate-spin" />
          <RefreshCw v-else class="w-4 h-4 mr-1.5" />
          {{ isScanning ? $t('settings.storage.scanning') : $t('settings.storage.rescan') }}
        </DButton>
      </div>

      <!-- Scanning Progress -->
      <div v-if="isScanning" class="space-y-2 py-2">
        <div class="flex items-center justify-between text-xs text-muted-foreground">
          <span>
            {{
              $t('settings.storage.scanProgress', {
                stage: getStageLabel(scanProgress?.stage ?? 'instances'),
                progress: scanProgress?.progress ?? 0,
                total: scanProgress?.total ?? 6,
              })
            }}
          </span>
          <span class="font-mono">{{ progressPercent }}%</span>
        </div>
        <div class="h-2 w-full rounded-full bg-black/10 dark:bg-white/10 overflow-hidden">
          <div
            class="h-full bg-primary transition-all duration-300"
            :style="{ width: `${progressPercent}%` }"
          ></div>
        </div>
        <div v-if="!overview" class="grid grid-cols-1 sm:grid-cols-3 gap-3 pt-2 animate-pulse">
          <div class="h-16 rounded-lg bg-black/5 dark:bg-white/5"></div>
          <div class="h-16 rounded-lg bg-black/5 dark:bg-white/5"></div>
          <div class="h-16 rounded-lg bg-black/5 dark:bg-white/5"></div>
        </div>
      </div>

      <!-- Error Notice -->
      <div
        v-if="scanError && !isScanning"
        class="rounded-md border border-red-500/30 bg-red-500/10 p-3 text-xs text-red-700 dark:text-red-300 flex items-center gap-2"
      >
        <AlertTriangle :size="15" class="shrink-0" />
        <span>{{ $t('settings.storage.scanFailed') }}: {{ scanError }}</span>
      </div>

      <!-- Main Stats -->
      <template v-if="overview">
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <div class="rounded-lg border border-black/5 dark:border-white/5 bg-white/50 dark:bg-zinc-950/40 p-3">
            <div class="text-xs text-muted-foreground">{{ $t('settings.storage.totalPhysical') }}</div>
            <div class="text-xl font-bold font-mono text-foreground mt-0.5">
              {{ formatBytes(overview.totalPhysicalBytes, 2) }}
            </div>
            <div class="text-[11px] text-muted-foreground mt-0.5">
              {{ $t('settings.storage.totalLogical') }}: {{ formatBytes(overview.totalLogicalBytes, 2) }}
            </div>
          </div>

          <div class="rounded-lg border border-emerald-500/20 bg-emerald-500/10 p-3">
            <div class="text-xs text-emerald-700 dark:text-emerald-300 flex items-center gap-1">
              <Sparkles :size="13" />
              {{ $t('settings.storage.hardlinkSaved') }}
              <DTooltip :content="$t('settings.storage.hardlinkSavedTip')">
                <span class="inline-flex cursor-help opacity-70 hover:opacity-100">
                  <CircleHelp :size="12" />
                </span>
              </DTooltip>
            </div>
            <div
              data-testid="storage-hardlink-saved"
              class="text-xl font-bold font-mono text-emerald-700 dark:text-emerald-300 mt-0.5"
            >
              {{ formatBytes(overview.hardlinkSavedBytes, 2) }}
            </div>
            <div class="text-[11px] text-emerald-700/80 dark:text-emerald-300/80 mt-0.5">
              {{ $t('settings.storage.tiers.safe') }}
            </div>
          </div>

          <div class="rounded-lg border border-primary/20 bg-primary/10 p-3">
            <div class="text-xs text-primary">{{ $t('settings.storage.reclaimableTotal') }}</div>
            <div class="text-xl font-bold font-mono text-primary mt-0.5">
              {{ formatBytes(overview.totalReclaimableBytes, 2) }}
            </div>
            <div v-if="primaryVolume" class="text-[11px] text-muted-foreground mt-0.5">
              {{ $t('settings.storage.diskFree') }}: {{ formatBytes(primaryVolume.availableBytes, 1) }}
            </div>
          </div>
        </div>

        <!-- Segmented Horizontal Storage Bar -->
        <div class="space-y-2">
          <div class="flex items-center justify-between text-xs">
            <span class="font-medium text-foreground">{{ $t('settings.storage.breakdown.title') }}</span>
            <span v-if="hoveredCategory" class="font-mono text-muted-foreground">
              {{ $t(`settings.storage.categories.${hoveredCategory.id}`) }}:
              {{ formatBytes(hoveredCategory.physicalBytes, 2) }}
              ({{ hoveredCategory.percent.toFixed(1) }}%)
            </span>
          </div>

          <div
            data-testid="storage-segmented-bar"
            class="h-4 w-full rounded-full bg-black/10 dark:bg-white/10 overflow-hidden flex"
            @mouseleave="hoveredCategoryId = null"
          >
            <div
              v-for="seg in segmentedCategories"
              :key="seg.id"
              :class="[
                seg.colorClass,
                'h-full transition-opacity duration-150 cursor-pointer',
                hoveredCategoryId && hoveredCategoryId !== seg.id ? 'opacity-40' : 'opacity-100',
              ]"
              :style="{ width: `${Math.max(seg.percent, 0.8)}%` }"
              :title="`${$t(`settings.storage.categories.${seg.id}`)}: ${formatBytes(seg.physicalBytes, 2)} (${seg.percent.toFixed(1)}%)`"
              @mouseenter="hoveredCategoryId = seg.id"
            ></div>
          </div>

          <!-- Legend -->
          <div class="flex flex-wrap gap-x-4 gap-y-1.5 pt-1">
            <div
              v-for="seg in segmentedCategories"
              :key="`legend-${seg.id}`"
              class="flex items-center gap-1.5 text-[11px] text-muted-foreground cursor-default"
              @mouseenter="hoveredCategoryId = seg.id"
              @mouseleave="hoveredCategoryId = null"
            >
              <span class="inline-block h-2.5 w-2.5 rounded-sm shrink-0" :class="seg.colorClass"></span>
              <span>{{ $t(`settings.storage.categories.${seg.id}`) }}</span>
              <span class="font-mono text-foreground/80">{{ formatBytes(seg.physicalBytes, 1) }}</span>
            </div>
          </div>
        </div>

        <!-- Disk Volumes Bar -->
        <div
          v-if="primaryVolume"
          data-testid="storage-volumes-section"
          class="pt-3 border-t border-black/5 dark:border-white/5 space-y-2"
        >
          <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
            <span class="font-medium text-foreground flex items-center gap-1.5">
              {{ $t('settings.storage.diskSpaceTitle') }}
              <span class="px-1.5 py-0.5 rounded bg-black/5 dark:bg-white/10 font-mono text-[10px]">
                {{ primaryVolume.mountPoint }}
              </span>
              <span class="text-[10px] text-muted-foreground">({{ $t('settings.storage.primaryVolume') }})</span>
            </span>
            <span class="font-mono text-muted-foreground">
              {{ $t('settings.storage.diskUsed') }} {{ formatBytes(primaryVolume.usedBytes, 1) }} /
              {{ $t('settings.storage.diskTotal') }} {{ formatBytes(primaryVolume.totalBytes, 1) }} ·
              {{ $t('settings.storage.diskFree') }} {{ formatBytes(primaryVolume.availableBytes, 1) }}
            </span>
          </div>
          <div class="h-1.5 w-full rounded-full bg-black/10 dark:bg-white/10 overflow-hidden">
            <div
              class="h-full rounded-full transition-all duration-300"
              :class="volumeUsedPercent >= 90 ? 'bg-red-500' : volumeUsedPercent >= 75 ? 'bg-amber-500' : 'bg-emerald-500'"
              :style="{ width: `${volumeUsedPercent}%` }"
            ></div>
          </div>

          <div v-if="extraVolumes.length > 0" class="flex flex-wrap gap-2 pt-1">
            <div
              v-for="vol in extraVolumes"
              :key="vol.mountPoint"
              class="inline-flex items-center gap-1.5 rounded-md border border-black/10 dark:border-white/10 bg-white/40 dark:bg-zinc-950/40 px-2 py-1 text-[11px]"
            >
              <span class="font-mono font-medium">{{ vol.mountPoint }}</span>
              <span class="text-muted-foreground">
                {{ vol.roles.map(getVolumeRoleLabel).join(' / ') }}
              </span>
              <span class="font-mono text-emerald-600 dark:text-emerald-400">
                {{ $t('settings.storage.diskFree') }} {{ formatBytes(vol.availableBytes, 1) }}
              </span>
            </div>
          </div>
        </div>
      </template>
    </div>

    <!-- 2. Tier 1 One-Click Safe Cleanup Card -->
    <div
      v-if="overview"
      data-testid="storage-cleanable-card"
      class="rounded-lg border border-white/20 bg-white/60 p-5 dark:bg-zinc-900/60 backdrop-blur-md shadow-sm space-y-4"
    >
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h3 class="text-base font-semibold flex items-center gap-2 text-foreground">
            <ShieldCheck :size="18" class="text-emerald-500 shrink-0" />
            {{ $t('settings.storage.cleanable.title') }}
          </h3>
          <p class="text-xs text-muted-foreground mt-0.5">
            {{ $t('settings.storage.cleanable.desc') }}
          </p>
        </div>

        <div class="flex items-center gap-2">
          <DButton variant="ghost" size="sm" @click="toggleSelectAllCleanables">
            {{
              allCleanablesSelected
                ? $t('settings.storage.cleanable.clearSelection')
                : $t('settings.storage.cleanable.selectAll')
            }}
          </DButton>
          <DButton
            data-testid="storage-clean-btn"
            variant="primary"
            size="sm"
            :disabled="isCleaning || selectedCleanables.length === 0"
            @click="handleCleanSelected"
          >
            <Loader2 v-if="isCleaning" class="w-4 h-4 mr-1.5 animate-spin" />
            <Trash2 v-else class="w-4 h-4 mr-1.5" />
            {{
              isCleaning
                ? $t('settings.storage.cleanable.cleaning')
                : $t('settings.storage.cleanable.cleanButton')
            }}
          </DButton>
        </div>
      </div>

      <div class="grid grid-cols-1 md:grid-cols-2 gap-2.5">
        <label
          v-for="item in overview.cleanableItems"
          :key="item.id"
          :data-testid="`cleanable-item-${item.id}`"
          class="flex items-start gap-3 rounded-lg border p-3 cursor-pointer transition-colors"
          :class="
            selectedCleanables.includes(item.id as CleanableCategoryId)
              ? 'border-primary/40 bg-primary/5 dark:bg-primary/10'
              : 'border-black/5 dark:border-white/5 bg-white/40 dark:bg-zinc-950/30 hover:bg-white/60 dark:hover:bg-zinc-950/50'
          "
        >
          <input
            type="checkbox"
            class="mt-0.5 h-4 w-4 rounded accent-primary shrink-0"
            :checked="selectedCleanables.includes(item.id as CleanableCategoryId)"
            @change="toggleCleanable(item.id)"
          />
          <div class="flex-1 min-w-0">
            <div class="flex items-center justify-between gap-2">
              <span class="text-sm font-medium text-foreground truncate">
                {{ $t(`settings.storage.cleanable.${item.id}`) }}
              </span>
              <span class="text-xs font-mono font-semibold text-primary shrink-0">
                {{ formatBytes(item.reclaimableBytes, 1) }}
              </span>
            </div>
            <p class="text-[11px] text-muted-foreground mt-0.5 leading-snug">
              {{ $t(`settings.storage.cleanableDesc.${item.id}`) }}
            </p>
          </div>
        </label>
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-black/5 dark:border-white/5 text-xs">
        <span class="text-muted-foreground">
          {{
            $t('settings.storage.cleanable.selectedSummary', {
              count: selectedCleanables.length,
              size: formatBytes(selectedReclaimableBytes, 1),
            })
          }}
        </span>
        <button
          type="button"
          class="inline-flex items-center gap-1 text-primary hover:underline"
          @click="expandedCacheDetails = !expandedCacheDetails"
        >
          <ChevronDown
            :size="14"
            class="transition-transform"
            :class="{ 'rotate-180': expandedCacheDetails }"
          />
          {{ $t('settings.storage.categories.caches') }}
        </button>
      </div>

      <div
        v-if="expandedCacheDetails"
        class="grid grid-cols-2 sm:grid-cols-4 gap-2 text-[11px] rounded-md bg-black/5 dark:bg-white/5 p-3"
      >
        <div>
          <span class="text-muted-foreground">{{ $t('settings.storage.cacheDetails.modCache') }}:</span>
          <span class="font-mono ml-1">{{ formatBytes(overview.modCacheBytes, 1) }}</span>
        </div>
        <div>
          <span class="text-muted-foreground">{{ $t('settings.storage.cacheDetails.versionCache') }}:</span>
          <span class="font-mono ml-1">{{ formatBytes(overview.versionCacheBytes, 1) }}</span>
        </div>
        <div>
          <span class="text-muted-foreground">{{ $t('settings.storage.cacheDetails.screenshotThumbs') }}:</span>
          <span class="font-mono ml-1">{{ formatBytes(overview.screenshotThumbsBytes, 1) }}</span>
        </div>
        <div>
          <span class="text-muted-foreground">{{ $t('settings.storage.cacheDetails.staleBackgrounds') }}:</span>
          <span class="font-mono ml-1">{{ formatBytes(overview.staleBackgroundsBytes, 1) }}</span>
        </div>
        <div>
          <span class="text-muted-foreground">{{ $t('settings.storage.cacheDetails.launcherLogs') }}:</span>
          <span class="font-mono ml-1">{{ formatBytes(overview.launcherLogsBytes, 1) }}</span>
        </div>
        <div>
          <span class="text-muted-foreground">{{ $t('settings.storage.cacheDetails.instanceLogs') }}:</span>
          <span class="font-mono ml-1">{{ formatBytes(overview.instanceLogsBytes, 1) }}</span>
        </div>
        <div>
          <span class="text-muted-foreground">{{ $t('settings.storage.cacheDetails.instanceCrashes') }}:</span>
          <span class="font-mono ml-1">{{ formatBytes(overview.instanceCrashReportsBytes, 1) }}</span>
        </div>
        <div>
          <span class="text-muted-foreground">{{ $t('settings.storage.cacheDetails.instanceNatives') }}:</span>
          <span class="font-mono ml-1">{{ formatBytes(overview.instanceNativesBytes, 1) }}</span>
        </div>
      </div>

      <!-- Last Clean Report & Skipped Reasons -->
      <div
        v-if="lastCleanReport && lastCleanReport.skippedItems.length > 0"
        class="rounded-md border border-amber-500/30 bg-amber-500/10 p-3 text-xs text-amber-800 dark:text-amber-300 space-y-1"
      >
        <div class="font-medium flex items-center gap-1.5">
          <AlertTriangle :size="14" />
          {{ $t('settings.storage.cleanable.cleanSkipped', { skipped: lastCleanReport.skippedItems.length }) }}
        </div>
        <ul class="list-disc pl-5 space-y-0.5 text-[11px]">
          <li v-for="(skip, idx) in lastCleanReport.skippedItems" :key="`${skip.category}-${skip.target}-${idx}`">
            <span class="font-mono">{{ skip.target }}</span> — {{ getSkipReasonLabel(skip.reason) }}
          </li>
        </ul>
      </div>
    </div>

    <!-- 3. Expandable Category Breakdown & Drill-Down -->
    <template v-if="overview">
      <!-- 3A. Game Instances (Tier 3 protected, drill-down) -->
      <div class="rounded-lg border border-white/20 bg-white/60 dark:bg-zinc-900/60 backdrop-blur-md shadow-sm overflow-hidden">
        <button
          type="button"
          class="w-full p-4 flex items-center justify-between text-left hover:bg-black/5 dark:hover:bg-white/5 transition-colors"
          @click="expandedInstances = !expandedInstances"
        >
          <div class="flex items-center gap-2.5 min-w-0">
            <Gamepad2 :size="18" class="text-blue-500 shrink-0" />
            <div class="min-w-0">
              <div class="flex items-center gap-2">
                <span class="text-sm font-semibold text-foreground">{{ $t('settings.storage.instances.title') }}</span>
                <span class="text-[10px] px-1.5 py-0.5 rounded bg-black/5 dark:bg-white/10 text-muted-foreground">
                  {{ $t('settings.storage.tiers.protected') }}
                </span>
              </div>
              <p class="text-xs text-muted-foreground">
                {{ overview.instances.length }} · {{ formatBytes(overview.categories.find(c => c.id === 'instances')?.logicalBytes ?? 0, 1) }}
              </p>
            </div>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <DButton
              variant="ghost"
              size="sm"
              @click.stop="handleOpenPath(overview.categories.find(c => c.id === 'instances')?.path ?? overview.minecraftBasePath)"
            >
              <FolderOpen :size="14" class="mr-1" />
              {{ $t('settings.storage.breakdown.openFolder') }}
            </DButton>
            <ChevronDown :size="16" class="text-muted-foreground transition-transform" :class="{ 'rotate-180': expandedInstances }" />
          </div>
        </button>

        <div v-if="expandedInstances" class="border-t border-black/5 dark:border-white/5 divide-y divide-black/5 dark:divide-white/5">
          <div v-if="overview.instances.length === 0" class="p-4 text-xs text-muted-foreground text-center">
            {{ $t('settings.storage.instances.empty') }}
          </div>
          <div
            v-for="inst in overview.instances"
            :key="inst.id"
            class="px-4 py-3 flex flex-wrap items-center justify-between gap-2 hover:bg-black/5 dark:hover:bg-white/5 transition-colors"
          >
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-2">
                <span class="text-sm font-medium text-foreground truncate">{{ inst.displayName }}</span>
                <span
                  v-if="inst.isRunning"
                  class="text-[10px] px-1.5 py-0.5 rounded bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 font-medium"
                >
                  {{ $t('settings.storage.instances.running') }}
                </span>
              </div>
              <div class="flex flex-wrap gap-x-3 gap-y-0.5 text-[11px] text-muted-foreground mt-0.5 font-mono">
                <span>{{ $t('settings.storage.instances.logical') }}: {{ formatBytes(inst.logicalBytes, 1) }}</span>
                <span class="text-foreground/80">{{ $t('settings.storage.instances.exclusive') }}: {{ formatBytes(inst.exclusiveReclaimableBytes, 1) }}</span>
                <span v-if="inst.sharedHardlinkBytes > 0" class="text-emerald-600 dark:text-emerald-400">
                  {{ $t('settings.storage.instances.shared') }}: {{ formatBytes(inst.sharedHardlinkBytes, 1) }}
                </span>
                <span v-if="inst.cleanableBytes > 0" class="text-amber-600 dark:text-amber-400">
                  {{ $t('settings.storage.instances.cleanable') }}: {{ formatBytes(inst.cleanableBytes, 1) }}
                </span>
              </div>
            </div>
            <DButton variant="ghost" size="sm" @click="handleOpenPath(inst.path)">
              <FolderOpen :size="14" />
            </DButton>
          </div>
        </div>
      </div>

      <!-- 3B. Local AI Models & Engine (Tier 2 individual delete) -->
      <div class="rounded-lg border border-white/20 bg-white/60 dark:bg-zinc-900/60 backdrop-blur-md shadow-sm overflow-hidden">
        <button
          type="button"
          class="w-full p-4 flex items-center justify-between text-left hover:bg-black/5 dark:hover:bg-white/5 transition-colors"
          @click="expandedAi = !expandedAi"
        >
          <div class="flex items-center gap-2.5 min-w-0">
            <Bot :size="18" class="text-purple-500 shrink-0" />
            <div class="min-w-0">
              <div class="flex items-center gap-2">
                <span class="text-sm font-semibold text-foreground">{{ $t('settings.storage.ai.title') }}</span>
                <span class="text-[10px] px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-700 dark:text-amber-300">
                  {{ $t('settings.storage.tiers.optional') }}
                </span>
              </div>
              <p class="text-xs text-muted-foreground font-mono">
                {{
                  formatBytes(
                    (overview.categories.find(c => c.id === 'ai_models')?.logicalBytes ?? 0) +
                      overview.aiEngine.sizeBytes,
                    1,
                  )
                }}
              </p>
            </div>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <DButton
              variant="ghost"
              size="sm"
              @click.stop="handleOpenPath(overview.categories.find(c => c.id === 'ai_models')?.path ?? overview.dawnlandDirPath)"
            >
              <FolderOpen :size="14" class="mr-1" />
              {{ $t('settings.storage.breakdown.openFolder') }}
            </DButton>
            <ChevronDown :size="16" class="text-muted-foreground transition-transform" :class="{ 'rotate-180': expandedAi }" />
          </div>
        </button>

        <div v-if="expandedAi" class="border-t border-black/5 dark:border-white/5 p-4 space-y-3">
          <!-- AI Engine -->
          <div class="rounded-md border border-black/5 dark:border-white/5 bg-white/40 dark:bg-zinc-950/30 p-3 flex flex-wrap items-center justify-between gap-2">
            <div>
              <div class="flex items-center gap-2 text-sm font-medium text-foreground">
                {{ $t('settings.storage.ai.engineTitle') }}
                <span
                  class="text-[10px] px-1.5 py-0.5 rounded"
                  :class="overview.aiEngine.installed ? 'bg-purple-500/15 text-purple-600 dark:text-purple-300' : 'bg-black/5 dark:bg-white/10 text-muted-foreground'"
                >
                  {{ overview.aiEngine.installed ? $t('settings.storage.ai.engineInstalled') : $t('settings.storage.ai.engineNotInstalled') }}
                </span>
                <span v-if="overview.aiEngine.isBusy" class="text-[10px] px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-600 dark:text-amber-300">
                  {{ $t('settings.storage.ai.engineBusy') }}
                </span>
              </div>
              <div class="text-[11px] text-muted-foreground font-mono mt-0.5">
                {{ formatBytes(overview.aiEngine.sizeBytes, 1) }}
                <span v-if="overview.aiEngine.logBytes > 0" class="ml-2">
                  · {{ $t('settings.storage.ai.engineLog') }}: {{ formatBytes(overview.aiEngine.logBytes, 1) }}
                </span>
              </div>
            </div>
            <div class="flex items-center gap-1.5">
              <DButton variant="ghost" size="sm" @click="handleOpenPath(overview.aiEngine.path)">
                <FolderOpen :size="14" />
              </DButton>
              <DButton
                v-if="overview.aiEngine.installed"
                data-testid="delete-ai-engine-btn"
                variant="outline"
                size="sm"
                :disabled="overview.aiEngine.isBusy"
                class="text-red-600 dark:text-red-400 border-red-500/30 hover:bg-red-500/10"
                @click="requestDelete({ kind: 'aiEngine' }, $t('settings.storage.ai.engineTitle'))"
              >
                <Trash2 :size="14" class="mr-1" />
                {{ $t('settings.storage.ai.deleteEngine') }}
              </DButton>
            </div>
          </div>

          <!-- Local Models -->
          <div class="space-y-1.5">
            <div class="text-xs font-medium text-muted-foreground">{{ $t('settings.storage.ai.modelsTitle') }}</div>
            <div v-if="overview.aiModels.length === 0" class="text-xs text-muted-foreground py-2">
              {{ $t('settings.storage.ai.emptyModels') }}
            </div>
            <div
              v-for="model in overview.aiModels"
              :key="model.filename"
              class="rounded-md border border-black/5 dark:border-white/5 bg-white/40 dark:bg-zinc-950/30 px-3 py-2 flex items-center justify-between gap-2"
            >
              <div class="min-w-0">
                <div class="text-sm font-mono text-foreground truncate">{{ model.filename }}</div>
                <div class="text-[11px] text-muted-foreground font-mono">{{ formatBytes(model.sizeBytes, 2) }}</div>
              </div>
              <DButton
                :data-testid="`delete-ai-model-${model.filename}`"
                variant="outline"
                size="sm"
                :disabled="overview.aiEngine.isBusy"
                class="text-red-600 dark:text-red-400 border-red-500/30 hover:bg-red-500/10 shrink-0"
                @click="requestDelete({ kind: 'aiModel', filename: model.filename }, model.filename)"
              >
                <Trash2 :size="14" class="mr-1" />
                {{ $t('settings.storage.ai.deleteModel') }}
              </DButton>
            </div>
          </div>
        </div>
      </div>

      <!-- 3C. Portable JDKs (Tier 2 individual delete) -->
      <div class="rounded-lg border border-white/20 bg-white/60 dark:bg-zinc-900/60 backdrop-blur-md shadow-sm overflow-hidden">
        <button
          type="button"
          class="w-full p-4 flex items-center justify-between text-left hover:bg-black/5 dark:hover:bg-white/5 transition-colors"
          @click="expandedJdks = !expandedJdks"
        >
          <div class="flex items-center gap-2.5 min-w-0">
            <Coffee :size="18" class="text-amber-500 shrink-0" />
            <div class="min-w-0">
              <div class="flex items-center gap-2">
                <span class="text-sm font-semibold text-foreground">{{ $t('settings.storage.jdks.title') }}</span>
                <span class="text-[10px] px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-700 dark:text-amber-300">
                  {{ $t('settings.storage.tiers.optional') }}
                </span>
              </div>
              <p class="text-xs text-muted-foreground font-mono">
                {{ overview.jdks.length }} · {{ formatBytes(overview.categories.find(c => c.id === 'portable_jdks')?.logicalBytes ?? 0, 1) }}
              </p>
            </div>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <DButton
              variant="ghost"
              size="sm"
              @click.stop="handleOpenPath(overview.categories.find(c => c.id === 'portable_jdks')?.path ?? overview.dawnlandDirPath)"
            >
              <FolderOpen :size="14" class="mr-1" />
              {{ $t('settings.storage.breakdown.openFolder') }}
            </DButton>
            <ChevronDown :size="16" class="text-muted-foreground transition-transform" :class="{ 'rotate-180': expandedJdks }" />
          </div>
        </button>

        <div v-if="expandedJdks" class="border-t border-black/5 dark:border-white/5 divide-y divide-black/5 dark:divide-white/5">
          <div v-if="overview.jdks.length === 0" class="p-4 text-xs text-muted-foreground text-center">
            {{ $t('settings.storage.jdks.empty') }}
          </div>
          <div
            v-for="jdk in overview.jdks"
            :key="jdk.path"
            class="px-4 py-3 flex flex-wrap items-center justify-between gap-2"
          >
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-2">
                <span class="text-sm font-mono text-foreground truncate">{{ jdk.name }}</span>
                <span class="text-[10px] px-1.5 py-0.5 rounded bg-black/5 dark:bg-white/10 text-muted-foreground">
                  {{
                    jdk.source === 'custom'
                      ? $t('settings.storage.jdks.sourceCustom')
                      : $t('settings.storage.jdks.sourceDefault')
                  }}
                </span>
                <span
                  v-if="jdk.isInUse"
                  class="text-[10px] px-1.5 py-0.5 rounded bg-emerald-500/15 text-emerald-600 dark:text-emerald-400"
                >
                  {{ $t('settings.storage.jdks.inUse') }}
                </span>
              </div>
              <div class="text-[11px] text-muted-foreground font-mono truncate mt-0.5">
                {{ formatBytes(jdk.sizeBytes, 1) }} · {{ jdk.path }}
              </div>
            </div>
            <div class="flex items-center gap-1.5 shrink-0">
              <DButton variant="ghost" size="sm" @click="handleOpenPath(jdk.path)">
                <FolderOpen :size="14" />
              </DButton>
              <DButton
                :data-testid="`delete-jdk-${jdk.name}`"
                variant="outline"
                size="sm"
                :disabled="jdk.isInUse"
                class="text-red-600 dark:text-red-400 border-red-500/30 hover:bg-red-500/10"
                @click="requestDelete({ kind: 'portableJdk', path: jdk.path }, jdk.name)"
              >
                <Trash2 :size="14" class="mr-1" />
                {{ $t('settings.storage.jdks.deleteJdk') }}
              </DButton>
            </div>
          </div>
        </div>
      </div>

      <!-- 3D. Databases & Configs -->
      <div class="rounded-lg border border-white/20 bg-white/60 dark:bg-zinc-900/60 backdrop-blur-md shadow-sm overflow-hidden">
        <button
          type="button"
          class="w-full p-4 flex items-center justify-between text-left hover:bg-black/5 dark:hover:bg-white/5 transition-colors"
          @click="expandedDatabases = !expandedDatabases"
        >
          <div class="flex items-center gap-2.5 min-w-0">
            <Database :size="18" class="text-slate-500 shrink-0" />
            <div class="min-w-0">
              <div class="flex items-center gap-2">
                <span class="text-sm font-semibold text-foreground">{{ $t('settings.storage.databases.title') }}</span>
                <span class="text-[10px] px-1.5 py-0.5 rounded bg-black/5 dark:bg-white/10 text-muted-foreground">
                  {{ $t('settings.storage.tiers.protected') }}
                </span>
              </div>
              <p class="text-xs text-muted-foreground font-mono">
                {{ formatBytes(totalDbBytes + overview.configsBytes, 2) }}
                <span v-if="totalDbWalShmBytes > 0" class="ml-1 opacity-75">
                  ({{ $t('settings.storage.databases.walShmLabel') }}: {{ formatBytes(totalDbWalShmBytes, 1) }})
                </span>
              </p>
            </div>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <DButton variant="ghost" size="sm" @click.stop="handleOpenPath(overview.dawnlandDirPath)">
              <FolderOpen :size="14" class="mr-1" />
              {{ $t('settings.storage.breakdown.openFolder') }}
            </DButton>
            <ChevronDown :size="16" class="text-muted-foreground transition-transform" :class="{ 'rotate-180': expandedDatabases }" />
          </div>
        </button>

        <div v-if="expandedDatabases" class="border-t border-black/5 dark:border-white/5 p-4 space-y-3">
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
            <div
              v-for="db in overview.databases"
              :key="db.id"
              class="rounded-md border border-black/5 dark:border-white/5 bg-white/40 dark:bg-zinc-950/30 px-3 py-2 flex items-center justify-between text-xs"
            >
              <div>
                <div class="font-medium text-foreground">{{ $t(`settings.storage.databases.dbNames.${db.id}`) }}</div>
                <div class="font-mono text-[10px] text-muted-foreground">{{ db.filename }}</div>
              </div>
              <div class="text-right font-mono">
                <div class="text-foreground">{{ formatBytes(db.sizeBytes, 2) }}</div>
                <div v-if="db.walShmBytes > 0" class="text-[10px] text-muted-foreground">
                  +{{ formatBytes(db.walShmBytes, 1) }} WAL
                </div>
              </div>
            </div>
            <div class="rounded-md border border-black/5 dark:border-white/5 bg-white/40 dark:bg-zinc-950/30 px-3 py-2 flex items-center justify-between text-xs">
              <div>
                <div class="font-medium text-foreground">{{ $t('settings.storage.databases.configsLabel') }}</div>
                <div class="text-[10px] text-muted-foreground">
                  {{ $t('settings.storage.breakdown.filesCount', { count: overview.configsFileCount }) }}
                </div>
              </div>
              <div class="font-mono text-foreground">{{ formatBytes(overview.configsBytes, 2) }}</div>
            </div>
          </div>

          <div class="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-black/5 dark:border-white/5">
            <label class="inline-flex items-center gap-2 text-xs text-foreground cursor-pointer">
              <input type="checkbox" v-model="clearFinishedTasks" class="h-4 w-4 rounded accent-primary" />
              {{ $t('settings.storage.databases.clearFinishedTasks') }}
            </label>
            <DButton
              data-testid="compact-db-btn"
              variant="outline"
              size="sm"
              :disabled="isCompacting"
              @click="handleCompactDatabases"
            >
              <Loader2 v-if="isCompacting" class="w-4 h-4 mr-1.5 animate-spin" />
              <Database v-else class="w-4 h-4 mr-1.5" />
              {{
                isCompacting
                  ? $t('settings.storage.databases.compacting')
                  : $t('settings.storage.databases.compactButton')
              }}
            </DButton>
          </div>
          <p v-if="lastCompactReport" class="text-[11px] text-muted-foreground font-mono">
            {{
              $t('settings.storage.databases.compactSuccess', {
                before: formatBytes(lastCompactReport.beforeBytes, 2),
                after: formatBytes(lastCompactReport.afterBytes, 2),
                freed: formatBytes(lastCompactReport.freedBytes, 2),
              })
            }}
          </p>
        </div>
      </div>

      <!-- 3E. Summary Rows: Shared Assets/Libs, Mod Pool, Global Asset Presets -->
      <div class="rounded-lg border border-white/20 bg-white/60 dark:bg-zinc-900/60 backdrop-blur-md shadow-sm divide-y divide-black/5 dark:divide-white/5">
        <div
          v-if="sharedGameSummary"
          class="px-4 py-3 flex flex-wrap items-center justify-between gap-2"
        >
          <div class="flex items-center gap-2.5">
            <Layers :size="16" class="text-indigo-500 shrink-0" />
            <div>
              <div class="text-sm font-medium text-foreground">{{ $t('settings.storage.categories.shared_game_files') }}</div>
              <div class="text-[11px] text-muted-foreground font-mono">
                {{ formatBytes(sharedGameSummary.logicalBytes, 1) }} ·
                {{ $t('settings.storage.breakdown.filesCount', { count: sharedGameSummary.fileCount }) }}
              </div>
            </div>
          </div>
          <DButton variant="ghost" size="sm" @click="handleOpenPath(sharedGameSummary.path)">
            <FolderOpen :size="14" class="mr-1" />
            {{ $t('settings.storage.breakdown.openFolder') }}
          </DButton>
        </div>

        <div
          v-if="modPoolSummary"
          class="px-4 py-3 flex flex-wrap items-center justify-between gap-2"
        >
          <div class="flex items-center gap-2.5">
            <Package :size="16" class="text-emerald-500 shrink-0" />
            <div>
              <div class="text-sm font-medium text-foreground">{{ $t('settings.storage.categories.mod_pool') }}</div>
              <div class="text-[11px] text-muted-foreground font-mono">
                {{ formatBytes(modPoolSummary.logicalBytes, 1) }} ·
                {{ $t('settings.storage.breakdown.filesCount', { count: modPoolSummary.fileCount }) }}
              </div>
            </div>
          </div>
          <DButton variant="ghost" size="sm" @click="handleOpenPath(modPoolSummary.path)">
            <FolderOpen :size="14" class="mr-1" />
            {{ $t('settings.storage.breakdown.openFolder') }}
          </DButton>
        </div>

        <div
          v-if="globalAssetsSummary"
          class="px-4 py-3 flex flex-wrap items-center justify-between gap-2"
        >
          <div class="flex items-center gap-2.5">
            <Package :size="16" class="text-lime-500 shrink-0" />
            <div>
              <div class="text-sm font-medium text-foreground flex items-center gap-2">
                {{ $t('settings.storage.categories.global_assets') }}
                <span class="text-[10px] px-1.5 py-0.5 rounded bg-black/5 dark:bg-white/10 text-muted-foreground">
                  {{ $t('settings.storage.tiers.protected') }}
                </span>
              </div>
              <div class="text-[11px] text-muted-foreground font-mono">
                {{ formatBytes(globalAssetsSummary.logicalBytes, 1) }} ·
                {{ $t('settings.storage.breakdown.filesCount', { count: globalAssetsSummary.fileCount }) }}
              </div>
            </div>
          </div>
          <DButton variant="ghost" size="sm" @click="handleOpenPath(globalAssetsSummary.path)">
            <FolderOpen :size="14" class="mr-1" />
            {{ $t('settings.storage.breakdown.openFolder') }}
          </DButton>
        </div>
      </div>
    </template>

    <!-- 4. Cache & Auto-GC Policy Card (Migrated from General tab) -->
    <div class="rounded-lg border border-white/20 bg-white/60 p-5 dark:bg-zinc-900/60 backdrop-blur-md shadow-sm space-y-4">
      <div>
        <h3 class="text-base font-semibold flex items-center gap-2 text-foreground">
          <Package :size="18" class="text-primary shrink-0" />
          {{ $t('settings.storage.policy.title') }}
        </h3>
        <p class="text-xs text-muted-foreground mt-0.5">
          {{ $t('settings.storage.policy.desc') }}
        </p>
      </div>

      <div class="flex items-center justify-between gap-4">
        <span class="text-sm font-medium flex items-center gap-1.5 text-foreground">
          {{ $t('settings.general.globalModCacheTitle') }}
          <DTooltip :content="$t('settings.general.globalModCacheDesc')">
            <span class="inline-flex p-0.5 rounded-full text-muted-foreground/60 hover:text-foreground hover:bg-neutral-200/50 dark:hover:bg-zinc-800/50 cursor-help transition-colors">
              <CircleHelp :size="14" />
            </span>
          </DTooltip>
        </span>
        <label class="relative inline-flex items-center cursor-pointer shrink-0">
          <span class="sr-only">{{ $t('settings.general.globalModCacheTitle') }}</span>
          <input
            type="checkbox"
            :checked="props.enableGlobalModCache"
            class="sr-only peer"
            @change="onToggleGlobalModCache"
          />
          <div class="w-11 h-6 bg-gray-200 peer-focus:outline-none peer-focus:ring-4 peer-focus:ring-primary/30 dark:peer-focus:ring-primary/80 rounded-full peer dark:bg-zinc-700 peer-checked:after:translate-x-full peer-checked:after:border-white dark:peer-checked:after:border-zinc-900 after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white dark:peer-checked:after:bg-zinc-900 after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-primary"></div>
        </label>
      </div>

      <div v-if="props.enableGlobalModCache" class="space-y-3 pt-3 border-t border-black/5 dark:border-white/5">
        <div class="flex items-center justify-between gap-4">
          <span class="text-sm font-medium flex items-center gap-1.5 text-foreground">
            {{ $t('settings.general.autoCleanCacheTitle') }}
            <DTooltip :content="$t('settings.general.autoCleanCacheDesc')">
              <span class="inline-flex p-0.5 rounded-full text-muted-foreground/60 hover:text-foreground hover:bg-neutral-200/50 dark:hover:bg-zinc-800/50 cursor-help transition-colors">
                <CircleHelp :size="14" />
              </span>
            </DTooltip>
          </span>
          <label class="relative inline-flex items-center cursor-pointer shrink-0">
            <span class="sr-only">{{ $t('settings.general.autoCleanCacheTitle') }}</span>
            <input
              type="checkbox"
              :checked="props.autoCleanCache"
              class="sr-only peer"
              @change="onToggleAutoCleanCache"
            />
            <div class="w-11 h-6 bg-gray-200 peer-focus:outline-none peer-focus:ring-4 peer-focus:ring-primary/30 dark:peer-focus:ring-primary/80 rounded-full peer dark:bg-zinc-700 peer-checked:after:translate-x-full peer-checked:after:border-white dark:peer-checked:after:border-zinc-900 after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white dark:peer-checked:after:bg-zinc-900 after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-primary"></div>
          </label>
        </div>

        <div class="flex items-center justify-between gap-4">
          <span class="text-sm font-medium text-foreground">
            {{ $t('settings.general.cacheRetentionPolicyTitle') }}
          </span>
          <DSelect
            :model-value="props.cacheRetentionPolicy"
            :options="cacheRetentionOptions"
            :disabled="!props.autoCleanCache"
            class="min-w-[240px]"
            @update:model-value="onChangeRetentionPolicy"
          />
        </div>

        <div class="flex items-center justify-between gap-4">
          <span class="text-sm font-medium flex items-center gap-1.5 text-foreground">
            {{ $t('settings.general.autoCleanSharedAssetsTitle') }}
            <DTooltip :content="$t('settings.general.autoCleanSharedAssetsDesc')">
              <span class="inline-flex p-0.5 rounded-full text-muted-foreground/60 hover:text-foreground hover:bg-neutral-200/50 dark:hover:bg-zinc-800/50 cursor-help transition-colors">
                <CircleHelp :size="14" />
              </span>
            </DTooltip>
          </span>
          <label class="relative inline-flex items-center cursor-pointer shrink-0">
            <span class="sr-only">{{ $t('settings.general.autoCleanSharedAssetsTitle') }}</span>
            <input
              type="checkbox"
              :checked="props.autoCleanSharedAssets"
              class="sr-only peer"
              @change="onToggleAutoCleanSharedAssets"
            />
            <div class="w-11 h-6 bg-gray-200 peer-focus:outline-none peer-focus:ring-4 peer-focus:ring-primary/30 dark:peer-focus:ring-primary/80 rounded-full peer dark:bg-zinc-700 peer-checked:after:translate-x-full peer-checked:after:border-white dark:peer-checked:after:border-zinc-900 after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white dark:peer-checked:after:bg-zinc-900 after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-primary"></div>
          </label>
        </div>

        <p
          v-if="props.lastGcReport && props.lastGcReport.freedBytes > 0"
          class="text-xs text-muted-foreground pt-1"
        >
          {{
            $t('settings.general.lastCacheCleaned', {
              size: formatBytes(props.lastGcReport.freedBytes, 2),
              pools: props.lastGcReport.removedPoolObjects + props.lastGcReport.removedTmpFiles,
              modCache: props.lastGcReport.removedModCacheEntries + props.lastGcReport.removedModIcons,
              versions: props.lastGcReport.removedVersionCaches,
              shared: props.lastGcReport.removedAssets + props.lastGcReport.removedLibraries,
            })
          }}
        </p>
      </div>
    </div>

    <!-- Tier 2 Delete Confirmation Dialog -->
    <AlertDialog
      :open="pendingDeleteTarget !== null"
      @update:open="(val) => { if (!val) cancelDelete(); }"
    >
      <div class="space-y-3">
        <AlertDialogTitle>{{ deleteConfirmTitle }}</AlertDialogTitle>
        <AlertDialogDescription>{{ deleteConfirmDescription }}</AlertDialogDescription>
        <div class="flex justify-end gap-2 pt-2">
          <DButton variant="outline" size="sm" :disabled="isDeleting" @click="cancelDelete">
            {{ $t('settings.storage.delete.cancel') }}
          </DButton>
          <DButton
            data-testid="confirm-delete-storage-item-btn"
            variant="danger"
            size="sm"
            :disabled="isDeleting"
            @click="confirmDelete"
          >
            <Loader2 v-if="isDeleting" class="w-4 h-4 mr-1.5 animate-spin" />
            {{ $t('settings.storage.delete.confirm') }}
          </DButton>
        </div>
      </div>
    </AlertDialog>
  </div>
</template>
