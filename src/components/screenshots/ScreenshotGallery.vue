<script setup lang="ts">
import { computed, onActivated, onDeactivated, onMounted, onUnmounted, ref, watch } from 'vue';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { useI18n } from 'vue-i18n';
import {
  Camera,
  CheckSquare,
  Download,
  FolderOpen,
  ImageOff,
  Loader2,
  RefreshCw,
  Search,
  Star,
  Trash2,
  X,
} from '@lucide/vue';

import type { InstanceItem } from '../../types/instance';
import type { ScreenshotItem, ScreenshotRef, ScreenshotSortBy } from '../../types/screenshot';
import type { InstanceStatePayload } from '../../composables/useLaunchState';
import { useInstances } from '../../composables/useInstances';
import { useBackgroundSettings } from '../../composables/useBackgroundSettings';
import { useScreenshots } from '../../composables/useScreenshots';
import { toast } from '../../composables/useToast';
import { getErrorMessage } from '../../utils/error';
import { createLogger } from '../../utils/logger';

import DButton from '../ui/DButton.vue';
import DInput from '../ui/DInput.vue';
import DSelect, { type SelectOption } from '../ui/DSelect.vue';
import DTooltip from '../ui/DTooltip.vue';
import { AlertDialog, AlertDialogDescription, AlertDialogTitle } from '../ui/alert-dialog';
import ScreenshotCard from './ScreenshotCard.vue';
import ScreenshotLightbox from './ScreenshotLightbox.vue';
import ScreenshotRenameModal from './ScreenshotRenameModal.vue';

const ALL_INSTANCES_VALUE = '__all__';

const props = withDefaults(
  defineProps<{
    instanceId?: string | null;
  }>(),
  {
    instanceId: null,
  },
);

const logger = createLogger('ScreenshotGallery');
const { t } = useI18n();
const { instances, fetchInstances } = useInstances();
const { setScreenshotAsBackground, isUpdating: isSettingBackground } = useBackgroundSettings();
const {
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
} = useScreenshots();

const screenshots = ref<ScreenshotItem[]>([]);
const loading = ref(false);
const hasLoadedOnce = ref(false);
const selectedInstanceFilter = ref<string>(ALL_INSTANCES_VALUE);
const searchQuery = ref('');
const favoritesOnly = ref(false);
const sortBy = ref<ScreenshotSortBy>('newest');

const selectionMode = ref(false);
const selectedIds = ref<Set<string>>(new Set());
const thumbMap = ref<Map<string, string>>(new Map());

const lightboxItemId = ref<string | null>(null);
const renameTarget = ref<ScreenshotItem | null>(null);
const showRenameModal = ref(false);
const isRenaming = ref(false);
const renameServerError = ref<string | null>(null);

const deleteTargets = ref<ScreenshotItem[]>([]);
const showDeleteDialog = ref(false);
const isDeleting = ref(false);

const isExporting = ref(false);

const isGlobalMode = computed(() => !props.instanceId);
const activeFolderInstanceId = computed(() => {
  if (props.instanceId) return props.instanceId;
  return selectedInstanceFilter.value !== ALL_INSTANCES_VALUE ? selectedInstanceFilter.value : null;
});

const instanceLookup = computed(() => {
  const map = new Map<string, InstanceItem>();
  for (const inst of instances.value) {
    map.set(inst.id, inst);
  }
  return map;
});

const instanceFilterOptions = computed<SelectOption[]>(() => {
  if (!isGlobalMode.value) return [];

  const counts = new Map<string, number>();
  for (const item of screenshots.value) {
    counts.set(item.instanceId, (counts.get(item.instanceId) ?? 0) + 1);
  }

  const allIds = new Set<string>();
  for (const inst of instances.value) {
    allIds.add(inst.id);
  }
  for (const item of screenshots.value) {
    allIds.add(item.instanceId);
  }

  const sortedIds = Array.from(allIds).sort((a, b) => {
    const countDiff = (counts.get(b) ?? 0) - (counts.get(a) ?? 0);
    if (countDiff !== 0) return countDiff;
    return a.localeCompare(b);
  });

  const options: SelectOption[] = [
    {
      label: t('screenshots.allInstances'),
      value: ALL_INSTANCES_VALUE,
      sublabel: t('screenshots.countSuffix', { count: screenshots.value.length }),
    },
  ];

  for (const id of sortedIds) {
    const inst = instanceLookup.value.get(id);
    const count = counts.get(id) ?? 0;
    if (count === 0 && !inst) continue;
    options.push({
      label: inst?.name || id,
      value: id,
      iconPath: inst?.iconPath ?? null,
      showInstanceIcon: true,
      sublabel: t('screenshots.countSuffix', { count }),
    });
  }

  return options;
});

const sortOptions = computed<SelectOption[]>(() => [
  { label: t('screenshots.sort.newest'), value: 'newest' },
  { label: t('screenshots.sort.oldest'), value: 'oldest' },
  { label: t('screenshots.sort.name'), value: 'name' },
  { label: t('screenshots.sort.size'), value: 'size' },
]);

const filteredItems = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  const instFilter = isGlobalMode.value ? selectedInstanceFilter.value : null;

  const matched = screenshots.value.filter((item) => {
    if (instFilter && instFilter !== ALL_INSTANCES_VALUE && item.instanceId !== instFilter) {
      return false;
    }
    if (favoritesOnly.value && !item.isFavorite) {
      return false;
    }
    if (q) {
      const filenameMatch = item.filename.toLowerCase().includes(q);
      if (isGlobalMode.value) {
        const instName = instanceLookup.value.get(item.instanceId)?.name ?? item.instanceId;
        return filenameMatch || instName.toLowerCase().includes(q);
      }
      return filenameMatch;
    }
    return true;
  });

  const sorted = [...matched];
  sorted.sort((a, b) => {
    switch (sortBy.value) {
      case 'oldest':
        return (
          a.takenAt - b.takenAt ||
          a.modifiedAt - b.modifiedAt ||
          a.filename.localeCompare(b.filename)
        );
      case 'name':
        return a.filename.localeCompare(b.filename);
      case 'size':
        return b.size - a.size || b.takenAt - a.takenAt;
      case 'newest':
      default:
        return (
          b.takenAt - a.takenAt ||
          b.modifiedAt - a.modifiedAt ||
          a.filename.localeCompare(b.filename)
        );
    }
  });

  return sorted;
});

const lightboxIndex = computed(() => {
  if (!lightboxItemId.value) return -1;
  return filteredItems.value.findIndex((item) => item.id === lightboxItemId.value);
});

const lightboxItem = computed(() => {
  if (lightboxIndex.value < 0) return null;
  return filteredItems.value[lightboxIndex.value] ?? null;
});

const allVisibleSelected = computed(
  () =>
    filteredItems.value.length > 0 &&
    filteredItems.value.every((item) => selectedIds.value.has(item.id)),
);

const selectedItems = computed(() =>
  screenshots.value.filter((item) => selectedIds.value.has(item.id)),
);

const hasActiveFilters = computed(
  () =>
    searchQuery.value.trim().length > 0 ||
    favoritesOnly.value ||
    (isGlobalMode.value && selectedInstanceFilter.value !== ALL_INSTANCES_VALUE),
);

function resolveThumbnail(item: ScreenshotItem): string | null {
  return thumbMap.value.get(item.id) ?? getCachedThumbnailPath(item);
}

async function handleRequestThumbnail(item: ScreenshotItem) {
  const path = await requestThumbnail(item);
  if (path) {
    const next = new Map(thumbMap.value);
    next.set(item.id, path);
    thumbMap.value = next;
  }
}

let loadSeq = 0;

function syncSelectionAndThumbs(items: ScreenshotItem[]): void {
  const validIds = new Set(items.map((i) => i.id));
  if (selectedIds.value.size > 0) {
    const nextSelected = new Set<string>();
    for (const id of selectedIds.value) {
      if (validIds.has(id)) nextSelected.add(id);
    }
    selectedIds.value = nextSelected;
  }

  const nextThumbs = new Map<string, string>();
  for (const item of items) {
    const cached = getCachedThumbnailPath(item);
    if (cached) {
      nextThumbs.set(item.id, cached);
    }
  }
  thumbMap.value = nextThumbs;

  if (lightboxItemId.value && !validIds.has(lightboxItemId.value)) {
    lightboxItemId.value = null;
  }
}

async function loadScreenshots(silent = false) {
  const currentSeq = ++loadSeq;
  if (!silent || !hasLoadedOnce.value) {
    loading.value = true;
  }

  try {
    if (isGlobalMode.value && instances.value.length === 0) {
      await fetchInstances().catch((err) => {
        logger.warn('Failed to fetch instances for screenshot filter:', err);
      });
    }

    const items = await listScreenshots(props.instanceId);
    if (currentSeq !== loadSeq) return;

    screenshots.value = items;
    hasLoadedOnce.value = true;
    syncSelectionAndThumbs(items);
  } catch (err) {
    if (currentSeq !== loadSeq) return;
    const msg = getErrorMessage(err);
    logger.error('Failed to load screenshots:', msg);
    toast.error(t('screenshots.loadFailed', { error: msg }));
  } finally {
    if (currentSeq === loadSeq) {
      loading.value = false;
    }
  }
}

function toggleSelectionMode() {
  selectionMode.value = !selectionMode.value;
  if (!selectionMode.value) {
    selectedIds.value = new Set();
  }
}

function toggleSelectItem(item: ScreenshotItem) {
  if (!selectionMode.value) {
    selectionMode.value = true;
  }
  const next = new Set(selectedIds.value);
  if (next.has(item.id)) {
    next.delete(item.id);
  } else {
    next.add(item.id);
  }
  selectedIds.value = next;
}

function toggleSelectAllVisible() {
  const next = new Set(selectedIds.value);
  if (allVisibleSelected.value) {
    for (const item of filteredItems.value) {
      next.delete(item.id);
    }
  } else {
    for (const item of filteredItems.value) {
      next.add(item.id);
    }
  }
  selectedIds.value = next;
}

function clearFilters() {
  searchQuery.value = '';
  favoritesOnly.value = false;
  if (isGlobalMode.value) {
    selectedInstanceFilter.value = ALL_INSTANCES_VALUE;
  }
}

function openLightbox(item: ScreenshotItem) {
  lightboxItemId.value = item.id;
}

function prevLightbox() {
  if (lightboxIndex.value > 0) {
    const prev = filteredItems.value[lightboxIndex.value - 1];
    if (prev) lightboxItemId.value = prev.id;
  }
}

function nextLightbox() {
  if (lightboxIndex.value >= 0 && lightboxIndex.value < filteredItems.value.length - 1) {
    const next = filteredItems.value[lightboxIndex.value + 1];
    if (next) lightboxItemId.value = next.id;
  }
}

async function handleToggleFavorite(item: ScreenshotItem) {
  const targetState = !item.isFavorite;
  try {
    const confirmed = await setScreenshotFavorite(item.instanceId, item.filename, targetState);
    screenshots.value = screenshots.value.map((entry) =>
      entry.id === item.id ? { ...entry, isFavorite: confirmed } : entry,
    );
  } catch (err) {
    toast.error(t('screenshots.favoriteFailed', { error: getErrorMessage(err) }));
  }
}

async function handleCopy(item: ScreenshotItem) {
  try {
    await copyScreenshotToClipboard(item.instanceId, item.filename);
    toast.success(t('screenshots.copySuccess'));
  } catch (err) {
    toast.error(t('screenshots.copyFailed', { error: getErrorMessage(err) }));
  }
}

async function handleSetBackground(item: ScreenshotItem) {
  try {
    await setScreenshotAsBackground(item.instanceId, item.filename);
    toast.success(t('screenshots.setBackgroundSuccess'));
  } catch (err) {
    toast.error(t('screenshots.setBackgroundFailed', { error: getErrorMessage(err) }));
  }
}

async function handleReveal(item: ScreenshotItem) {
  try {
    await revealScreenshot(item.instanceId, item.filename);
  } catch (err) {
    toast.error(t('screenshots.revealFailed', { error: getErrorMessage(err) }));
  }
}

async function handleOpenFolder() {
  const targetId = activeFolderInstanceId.value;
  if (!targetId) return;
  try {
    await openScreenshotsFolder(targetId);
  } catch (err) {
    toast.error(t('screenshots.openFolderFailed', { error: getErrorMessage(err) }));
  }
}

function openRenameDialog(item: ScreenshotItem) {
  renameTarget.value = item;
  renameServerError.value = null;
  showRenameModal.value = true;
}

async function handleRenameSubmit(newStem: string) {
  const target = renameTarget.value;
  if (!target || isRenaming.value) return;

  isRenaming.value = true;
  renameServerError.value = null;
  try {
    const updated = await renameScreenshot(target.instanceId, target.filename, newStem);
    screenshots.value = screenshots.value.map((entry) =>
      entry.id === target.id ? updated : entry,
    );

    if (selectedIds.value.has(target.id)) {
      const nextSel = new Set(selectedIds.value);
      nextSel.delete(target.id);
      nextSel.add(updated.id);
      selectedIds.value = nextSel;
    }

    if (lightboxItemId.value === target.id) {
      lightboxItemId.value = updated.id;
    }

    showRenameModal.value = false;
    toast.success(t('screenshots.renameSuccess'));
  } catch (err) {
    renameServerError.value = getErrorMessage(err);
  } finally {
    isRenaming.value = false;
  }
}

function promptDeleteSingle(item: ScreenshotItem) {
  deleteTargets.value = [item];
  showDeleteDialog.value = true;
}

function promptDeleteSelected() {
  if (selectedItems.value.length === 0) return;
  deleteTargets.value = [...selectedItems.value];
  showDeleteDialog.value = true;
}

function updateStateAfterDeletion(deletedKeys: Set<string>, requestedCount: number): void {
  if (deletedKeys.size === 0) return;

  if (lightboxItemId.value && deletedKeys.has(lightboxItemId.value)) {
    const currentIdx = filteredItems.value.findIndex((i) => i.id === lightboxItemId.value);
    const remaining = filteredItems.value.filter((i) => !deletedKeys.has(i.id));
    const fallbackIdx = Math.min(Math.max(0, currentIdx), remaining.length - 1);
    lightboxItemId.value = remaining.length === 0 ? null : (remaining[fallbackIdx]?.id ?? null);
  }

  screenshots.value = screenshots.value.filter((item) => !deletedKeys.has(item.id));
  const nextSelected = new Set(selectedIds.value);
  for (const key of deletedKeys) {
    nextSelected.delete(key);
  }
  selectedIds.value = nextSelected;
  if (nextSelected.size === 0 && requestedCount > 1) {
    selectionMode.value = false;
  }
}

function notifyDeleteOutcome(result: Awaited<ReturnType<typeof deleteScreenshots>>): void {
  if (result.failed.length > 0) {
    const firstErr = result.failed[0]?.error ?? t('common.unknown');
    toast.error(
      t('screenshots.deletePartialError', {
        deleted: result.deleted.length,
        failed: result.failed.length,
        error: firstErr,
      }),
    );
  } else if (result.deleted.length > 0) {
    toast.success(t('screenshots.deleteSuccess', { count: result.deleted.length }));
  }
}

async function executeDelete() {
  if (isDeleting.value || deleteTargets.value.length === 0) return;
  isDeleting.value = true;

  const refs: ScreenshotRef[] = deleteTargets.value.map((item) => ({
    instanceId: item.instanceId,
    filename: item.filename,
  }));

  try {
    const result = await deleteScreenshots(refs);
    const deletedKeys = new Set(result.deleted.map((r) => `${r.instanceId}/${r.filename}`));
    updateStateAfterDeletion(deletedKeys, deleteTargets.value.length);
    showDeleteDialog.value = false;
    notifyDeleteOutcome(result);
  } catch (err) {
    toast.error(t('screenshots.deleteFailed', { error: getErrorMessage(err) }));
  } finally {
    isDeleting.value = false;
  }
}

async function runExport(items: ScreenshotItem[]) {
  if (isExporting.value || items.length === 0) return;
  isExporting.value = true;
  try {
    const refs: ScreenshotRef[] = items.map((item) => ({
      instanceId: item.instanceId,
      filename: item.filename,
    }));
    const result = await exportScreenshots(refs, t('screenshots.exportDialogTitle'));
    if (result.cancelled) {
      return;
    }
    if (result.failed.length > 0) {
      toast.error(
        t('screenshots.exportPartialError', {
          exported: result.exportedCount,
          failed: result.failed.length,
        }),
      );
    } else if (result.exportedCount > 0) {
      toast.success(t('screenshots.exportSuccess', { count: result.exportedCount }));
    }
  } catch (err) {
    toast.error(t('screenshots.exportFailed', { error: getErrorMessage(err) }));
  } finally {
    isExporting.value = false;
  }
}

// Auto-refresh hooks (window focus & game exit), paused when keep-alive is deactivated
let focusTimer: ReturnType<typeof setTimeout> | null = null;
let unlistenInstanceState: UnlistenFn | null = null;
let listenersAttached = false;
let lastLoadedAt = 0;

function handleWindowFocus() {
  if (focusTimer) clearTimeout(focusTimer);
  focusTimer = setTimeout(() => {
    void loadScreenshots(true);
  }, 300);
}

async function attachAutoRefreshListeners() {
  if (listenersAttached) return;
  listenersAttached = true;

  window.addEventListener('focus', handleWindowFocus);
  try {
    unlistenInstanceState = await listen<InstanceStatePayload>('instance-state-changed', (event) => {
      if (event.payload.status !== 'exited') return;
      if (props.instanceId && event.payload.versionId !== props.instanceId) return;
      void loadScreenshots(true);
    });
  } catch (err) {
    logger.warn('Failed to register instance-state-changed listener:', err);
  }
}

function detachAutoRefreshListeners() {
  if (!listenersAttached) return;
  listenersAttached = false;

  if (focusTimer) {
    clearTimeout(focusTimer);
    focusTimer = null;
  }
  window.removeEventListener('focus', handleWindowFocus);
  if (unlistenInstanceState) {
    unlistenInstanceState();
    unlistenInstanceState = null;
  }
}

watch(
  () => props.instanceId,
  () => {
    selectedInstanceFilter.value = ALL_INSTANCES_VALUE;
    selectionMode.value = false;
    selectedIds.value = new Set();
    lightboxItemId.value = null;
    hasLoadedOnce.value = false;
    lastLoadedAt = Date.now();
    void loadScreenshots();
  },
);

onMounted(() => {
  lastLoadedAt = Date.now();
  void loadScreenshots();
  void attachAutoRefreshListeners();
});

onActivated(() => {
  void attachAutoRefreshListeners();
  if (Date.now() - lastLoadedAt > 400) {
    lastLoadedAt = Date.now();
    void loadScreenshots(true);
  }
});

onDeactivated(() => {
  detachAutoRefreshListeners();
});

onUnmounted(() => {
  detachAutoRefreshListeners();
});
</script>

<template>
  <div class="flex flex-1 flex-col min-h-0 gap-4">
    <!-- Filter & Action Toolbar -->
    <div class="flex flex-wrap items-center gap-2.5">
      <div v-if="isGlobalMode" class="w-56 shrink-0">
        <DSelect
          v-model="selectedInstanceFilter"
          :options="instanceFilterOptions"
          searchable
          :search-placeholder="t('screenshots.searchInstancePlaceholder')"
          :placeholder="t('screenshots.allInstances')"
        />
      </div>

      <div class="relative flex-1 min-w-44">
        <Search class="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-muted-foreground" />
        <DInput
          v-model="searchQuery"
          :placeholder="isGlobalMode ? t('screenshots.searchGlobalPlaceholder') : t('screenshots.searchInstanceFilesPlaceholder')"
          class="pl-9"
        />
      </div>

      <DTooltip :content="t('screenshots.favoritesOnly')" placement="top">
        <DButton
          :variant="favoritesOnly ? 'primary' : 'outline'"
          class="shrink-0"
          data-testid="screenshots-favorites-filter"
          @click="favoritesOnly = !favoritesOnly"
        >
          <Star class="h-4 w-4 mr-1.5" :class="{ 'fill-current': favoritesOnly }" />
          {{ t('screenshots.favorites') }}
        </DButton>
      </DTooltip>

      <div class="w-36 shrink-0">
        <DSelect v-model="sortBy" :options="sortOptions" />
      </div>

      <DTooltip :content="t('screenshots.multiSelect')" placement="top">
        <DButton
          :variant="selectionMode ? 'primary' : 'outline'"
          class="shrink-0"
          data-testid="screenshots-multiselect-toggle"
          @click="toggleSelectionMode"
        >
          <CheckSquare class="h-4 w-4 mr-1.5" />
          {{ t('screenshots.selectMode') }}
        </DButton>
      </DTooltip>

      <DTooltip
        v-if="activeFolderInstanceId"
        :content="t('screenshots.openFolder')"
        placement="top"
      >
        <DButton
          variant="outline"
          class="shrink-0 px-3"
          data-testid="screenshots-open-folder"
          :aria-label="t('screenshots.openFolder')"
          @click="handleOpenFolder"
        >
          <FolderOpen class="h-4 w-4" />
        </DButton>
      </DTooltip>

      <DTooltip :content="t('screenshots.refresh')" placement="top">
        <DButton
          variant="outline"
          class="shrink-0 px-3"
          data-testid="screenshots-refresh-btn"
          :disabled="loading"
          :aria-label="t('screenshots.refresh')"
          @click="loadScreenshots(false)"
        >
          <RefreshCw class="h-4 w-4" :class="{ 'animate-spin': loading }" />
        </DButton>
      </DTooltip>
    </div>

    <!-- Batch Selection Action Bar -->
    <div
      v-if="selectionMode"
      data-testid="screenshots-batch-bar"
      class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-4 py-2.5 text-sm"
    >
      <div class="flex items-center gap-3">
        <span class="font-medium text-emerald-700 dark:text-emerald-300">
          {{ t('screenshots.selectedCount', { count: selectedItems.length }) }}
        </span>
        <DButton variant="outline" size="sm" @click="toggleSelectAllVisible">
          {{ allVisibleSelected ? t('common.deselectAll') : t('common.selectAll') }}
        </DButton>
      </div>

      <div class="flex items-center gap-2">
        <DButton
          variant="outline"
          size="sm"
          data-testid="screenshots-batch-export"
          :disabled="selectedItems.length === 0 || isExporting"
          @click="runExport(selectedItems)"
        >
          <Loader2 v-if="isExporting" class="mr-1.5 h-3.5 w-3.5 animate-spin" />
          <Download v-else class="mr-1.5 h-3.5 w-3.5" />
          {{ t('screenshots.exportSelected') }}
        </DButton>
        <DButton
          variant="danger"
          size="sm"
          data-testid="screenshots-batch-delete"
          :disabled="selectedItems.length === 0 || isDeleting"
          @click="promptDeleteSelected"
        >
          <Trash2 class="mr-1.5 h-3.5 w-3.5" />
          {{ t('screenshots.moveToTrash') }}
        </DButton>
        <DButton variant="ghost" size="sm" @click="toggleSelectionMode">
          <X class="mr-1 h-3.5 w-3.5" />
          {{ t('common.close') }}
        </DButton>
      </div>
    </div>

    <!-- Gallery Content -->
    <div class="flex-1 min-h-0 overflow-y-auto overflow-x-hidden pr-1 minimal-scrollbar">
      <div v-if="loading && !hasLoadedOnce" class="flex h-64 items-center justify-center">
        <div class="h-8 w-8 animate-spin rounded-full border-4 border-primary border-t-transparent" />
      </div>

      <div
        v-else-if="filteredItems.length === 0"
        class="flex h-64 flex-col items-center justify-center text-center text-muted-foreground"
      >
        <ImageOff v-if="hasActiveFilters" class="mb-3 h-14 w-14 opacity-25" />
        <Camera v-else class="mb-3 h-14 w-14 opacity-25" />
        <p class="text-base font-medium">
          {{
            hasActiveFilters
              ? t('screenshots.noMatching')
              : t('screenshots.emptyTitle')
          }}
        </p>
        <p class="mt-1 text-xs opacity-80">
          {{
            hasActiveFilters
              ? t('screenshots.noMatchingHint')
              : t('screenshots.emptyHint')
          }}
        </p>
        <DButton
          v-if="hasActiveFilters"
          variant="outline"
          size="sm"
          class="mt-4"
          @click="clearFilters"
        >
          {{ t('screenshots.clearFilters') }}
        </DButton>
      </div>

      <div
        v-else
        class="grid grid-cols-2 md:grid-cols-3 lg:grid-cols-4 gap-3.5 pb-2"
      >
        <ScreenshotCard
          v-for="item in filteredItems"
          :key="item.id"
          :item="item"
          :instance-name="instanceLookup.get(item.instanceId)?.name || item.instanceId"
          :instance-icon-path="instanceLookup.get(item.instanceId)?.iconPath ?? null"
          :show-instance-badge="isGlobalMode"
          :selection-mode="selectionMode"
          :selected="selectedIds.has(item.id)"
          :thumbnail-path="resolveThumbnail(item)"
          @open="openLightbox"
          @toggle-select="toggleSelectItem"
          @toggle-favorite="handleToggleFavorite"
          @copy="handleCopy"
          @reveal="handleReveal"
          @delete="promptDeleteSingle"
          @request-thumbnail="handleRequestThumbnail"
        />
      </div>
    </div>

    <!-- Fullscreen Lightbox -->
    <ScreenshotLightbox
      :open="Boolean(lightboxItem)"
      :item="lightboxItem"
      :current-index="lightboxIndex"
      :total-count="filteredItems.length"
      :instance-name="lightboxItem ? (instanceLookup.get(lightboxItem.instanceId)?.name || lightboxItem.instanceId) : undefined"
      :instance-icon-path="lightboxItem ? (instanceLookup.get(lightboxItem.instanceId)?.iconPath ?? null) : null"
      :show-instance-badge="isGlobalMode"
      :setting-background="isSettingBackground"
      :suspend-hotkeys="showRenameModal || showDeleteDialog"
      @close="lightboxItemId = null"
      @prev="prevLightbox"
      @next="nextLightbox"
      @toggle-favorite="handleToggleFavorite"
      @copy="handleCopy"
      @set-background="handleSetBackground"
      @rename="openRenameDialog"
      @export="runExport([$event])"
      @reveal="handleReveal"
      @delete="promptDeleteSingle"
    />

    <!-- Rename Screenshot Modal -->
    <ScreenshotRenameModal
      :open="showRenameModal"
      :item="renameTarget"
      :submitting="isRenaming"
      :server-error="renameServerError"
      @update:open="showRenameModal = $event"
      @submit="handleRenameSubmit"
    />

    <!-- Move to Trash Confirmation Dialog -->
    <AlertDialog :open="showDeleteDialog" @update:open="showDeleteDialog = $event">
      <div class="space-y-4">
        <AlertDialogTitle>
          {{
            deleteTargets.length > 1
              ? t('screenshots.deleteConfirmBatchTitle', { count: deleteTargets.length })
              : t('screenshots.deleteConfirmTitle')
          }}
        </AlertDialogTitle>
        <AlertDialogDescription>
          {{
            deleteTargets.length > 1
              ? t('screenshots.deleteConfirmBatchDesc', { count: deleteTargets.length })
              : t('screenshots.deleteConfirmDesc')
          }}
          <template v-if="deleteTargets.length === 1 && deleteTargets[0]">
            <br /><br />
            <strong class="text-foreground break-all">{{ deleteTargets[0].filename }}</strong>
          </template>
        </AlertDialogDescription>
        <div class="flex flex-col-reverse sm:flex-row sm:justify-end sm:space-x-2 mt-4">
          <DButton variant="outline" :disabled="isDeleting" @click="showDeleteDialog = false">
            {{ t('common.cancel') }}
          </DButton>
          <DButton
            variant="danger"
            data-testid="screenshots-confirm-delete-btn"
            :disabled="isDeleting"
            @click="executeDelete"
          >
            <Loader2 v-if="isDeleting" class="mr-2 h-4 w-4 animate-spin" />
            {{ t('screenshots.moveToTrash') }}
          </DButton>
        </div>
      </div>
    </AlertDialog>
  </div>
</template>
