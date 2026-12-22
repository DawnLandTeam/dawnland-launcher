<script setup lang="ts">
import { ref, onMounted, watch, onActivated, onUnmounted } from "vue";
import { useRoute, useRouter } from "vue-router";
import { useI18n } from "vue-i18n";
import { invoke } from "@tauri-apps/api/core";
import { Package, Plus, Gamepad2, Loader2, Check, Share2, Trash2, Clock, Play, AlertTriangle, UploadCloud, Pencil } from "@lucide/vue";

import { AlertDialog, AlertDialogTitle, AlertDialogDescription } from "../components/ui/alert-dialog";
import InstanceRenameModal from "../components/instances/InstanceRenameModal.vue";

import { getErrorMessage } from "../utils/error";
import { useTaskStatusReload } from "../composables/useTaskStatusReload";
import { useInstances } from "../composables/useInstances";
import { useStatistics } from "../composables/useStatistics";
import { trackEvent } from "../utils/analytics";
import { toast } from '../composables/useToast';
import { useInstanceIconUpdates } from "../composables/useInstanceIconUpdates";
import InstanceIcon from "../components/InstanceIcon.vue";
import { useFileDrop } from "../composables/useFileDrop";
import { type InstanceItem, isInstanceBusy, getInstanceStatusLabel } from "../types";
import { createLogger } from "../utils/logger";
import { resolveActiveBackendUrl } from "../utils/backend";

const logger = createLogger("InstancesView");

// Router — deep-link support
const route = useRoute();
const router = useRouter();
const { t } = useI18n();

// State
const { instances: installedInstances, fetchInstances: loadInstances } = useInstances();
const { hoveredInstanceId, isDragging, draggedFiles } = useFileDrop();
const { fetchAllStats, getInstanceStats, formatPlayTime, error: statsError } = useStatistics();
const copiedShareInstanceId = ref<string | null>(null);

// Delete confirmation state
const showDeleteDialog = ref(false);
const deletingInstanceId = ref("");
const deletingInstanceName = ref("");
const isDeletingInstance = ref(false);
const hasDataToDelete = ref(false);

// Rename modal state
const showRenameDialog = ref(false);
const renamingInstanceId = ref("");
const renamingInstanceName = ref("");

const openDropdownId = ref<string | null>(null);

// ---------------------------------------------------------------------------
// Deep-link: route.query.manage → auto-open settings for a specific instance
// ---------------------------------------------------------------------------
const openSettingsForInstance = async (instanceId: string) => {
  const instance = installedInstances.value.find((i) => i.id === instanceId);
  if (!instance) {
    logger.warn(`Instance "${instanceId}" not found — cannot open settings`);
    return;
  }
  router.push('/instances/' + instance.id);
};

watch(
  () => route.query.manage,
  (newId) => {
    if (newId && typeof newId === "string") {
      openSettingsForInstance(newId);
    }
  },
  { immediate: true },
);

// ---------------------------------------------------------------------------
// Deep-link: route.query.install_version & install_loader
// ---------------------------------------------------------------------------
watch(
  () => route.query,
  (query) => {
    if (route.path !== '/downloads' && query.install_version && typeof query.install_version === "string") {
      const newQuery = { ...query, tab: 'instance' };
      router.replace({ path: '/downloads', query: newQuery });
    }
  },
  { immediate: true },
);

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------
let taskAddedDebounceTimer: ReturnType<typeof setTimeout> | null = null;
const handleTaskAdded = () => {
  if (taskAddedDebounceTimer) {
    clearTimeout(taskAddedDebounceTimer);
  }
  taskAddedDebounceTimer = setTimeout(() => {
    taskAddedDebounceTimer = null;
    loadInstances();
  }, 250);
};

useTaskStatusReload(async () => {
  await loadInstances();
  await fetchAllStats();
});

// Patch icons cached in the background without rescanning all instances
useInstanceIconUpdates(({ instanceId, iconPath }) => {
  const target = installedInstances.value.find((i) => i.id === instanceId);
  if (target) target.iconPath = iconPath;
});

const handleManageQuery = async () => {
  if (route.query.manage) {
    const instanceId = route.query.manage as string;
    
    // Clear the query parameter to prevent redundant triggers
    const query = { ...route.query };
    delete query.manage;
    router.replace({ query });
    
    await openSettingsForInstance(instanceId);
  }
};

onMounted(async () => {
  trackEvent("Instances Viewed");
  globalThis.addEventListener('task-added', handleTaskAdded);
  await loadInstances();
  await fetchAllStats();
  await handleManageQuery();
});

onActivated(async () => {
  await loadInstances();
  await fetchAllStats();
  await handleManageQuery();
});

onUnmounted(() => {
  if (taskAddedDebounceTimer) {
    clearTimeout(taskAddedDebounceTimer);
    taskAddedDebounceTimer = null;
  }
  globalThis.removeEventListener('task-added', handleTaskAdded);
});

// ---------------------------------------------------------------------------
// Data loading
// Data loading
// ---------------------------------------------------------------------------
// `loadInstances` is now provided by useInstances composable

async function refreshInstancesList() {
  await loadInstances(true);
}

// ---------------------------------------------------------------------------
// Settings modal
// ---------------------------------------------------------------------------

function openSettings(instance: InstanceItem) {
  if (isInstanceBusy(instance)) return;
  router.push('/instances/' + instance.id);
}

// ---------------------------------------------------------------------------
// Instance management actions
// ---------------------------------------------------------------------------
async function shareModpack(instance: InstanceItem) {
  if (!instance.modpackProjectId || !instance.modpackVersion || !instance.modpackType) return;
  const backendUrl = await resolveActiveBackendUrl();
  if (!backendUrl) {
    logger.error('Cannot share modpack: VITE_WEB_BACKEND_URL is not configured.');
    toast.error(t('instances.share.missingBackendUrl', 'Backend URL is not configured, cannot generate share link.'));
    return;
  }
  const rawLink = `dlml://modpack/install?id=${encodeURIComponent(instance.modpackProjectId)}&source=${encodeURIComponent(instance.modpackType.toLowerCase())}&version_id=${encodeURIComponent(instance.modpackVersion)}&name=${encodeURIComponent(instance.name)}`;
  const b64 = btoa(unescape(encodeURIComponent(rawLink)));
  const link = `${backendUrl}/link?b64=${b64}`;
  
  try {
    await navigator.clipboard.writeText(link);
    copiedShareInstanceId.value = instance.id;
    setTimeout(() => {
      copiedShareInstanceId.value = null;
    }, 2000);
  } catch (err) {
    logger.error("Failed to write to clipboard:", err);
    toast.error(t('instances.share.copyFailed', 'Failed to copy link to clipboard, please check browser permissions.'));
  }
}
function openRenameDialog(instance: InstanceItem) {
  if (isInstanceBusy(instance) || instance.status === 'running') return;
  renamingInstanceId.value = instance.id;
  renamingInstanceName.value = instance.name;
  showRenameDialog.value = true;
}

async function confirmDeleteInstance(instance: InstanceItem) {
  deletingInstanceId.value = instance.id;
  deletingInstanceName.value = instance.name;
  try {
    hasDataToDelete.value = await invoke("check_instance_data", { versionId: instance.id });
  } catch (e) {
    logger.debug("Failed to check instance data before delete:", e);
    hasDataToDelete.value = false;
  }
  showDeleteDialog.value = true;
}

async function deleteInstance() {
  if (!deletingInstanceId.value) return;

  isDeletingInstance.value = true;

  try {
    await invoke("delete_instance", { versionId: deletingInstanceId.value });
    showDeleteDialog.value = false;
    await refreshInstancesList();
  } catch (e) {
    logger.error("Failed to delete instance:", e);
    alert(`Failed to delete: ${getErrorMessage(e)}`);
  } finally {
    isDeletingInstance.value = false;
    deletingInstanceId.value = "";
    deletingInstanceName.value = "";
  }
}

// ---------------------------------------------------------------------------
// Loader type badge colour helper
// ---------------------------------------------------------------------------
function loaderBadgeClass(loaderType: string): string {
  switch (loaderType.toLowerCase()) {
    case "fabric":
      return "bg-indigo-100 text-indigo-700 dark:bg-indigo-900/40 dark:text-indigo-300";
    case "forge":
      return "bg-blue-100 text-blue-700 dark:bg-blue-900/40 dark:text-blue-300";
    case "neoforge":
      return "bg-orange-100 text-orange-700 dark:bg-orange-900/40 dark:text-orange-300";
    default:
      return "bg-emerald-100 text-emerald-700 dark:bg-emerald-900/40 dark:text-emerald-300";
  }
}

function normalizedModpackVersion(version: string): string {
  return version.toLowerCase().startsWith('v') ? version : `v${version}`;
}
</script>

<template>
  <div class="flex h-full flex-col">
    <!-- Empty State -->
    <div
      v-if="installedInstances.length === 0"
      class="flex flex-1 flex-col items-center justify-center gap-4 p-4"
    >
      <div
        class="flex h-20 w-20 items-center justify-center rounded-2xl bg-muted"
      >
        <Package class="h-10 w-10 text-muted-foreground" />
      </div>
      <div class="text-center space-y-1">
        <h2 class="text-xl font-semibold">{{ $t('instances.noInstances') }}</h2>
        <p class="text-sm text-muted-foreground">
          {{ $t('instances.noInstancesDesc') }}
        </p>
      </div>
      <div class="flex items-center gap-3">
        <button
          @click="router.push('/downloads?tab=instance')"
          class="flex items-center gap-2 rounded-md bg-primary px-4 py-2 text-sm font-medium text-primary-foreground hover:bg-primary/90 transition-colors"
        >
          <Plus class="h-4 w-4" />
          {{ $t('instances.installInstance') }}
        </button>
        <button
          @click="router.push('/downloads?tab=modpack')"
          class="flex items-center gap-2 rounded-md border px-4 py-2 text-sm font-medium hover:bg-accent hover:text-accent-foreground transition-colors"
        >
          <Package class="h-4 w-4" />
          {{ $t('instances.installModpack') }}
        </button>
      </div>
    </div>

    <!-- List State -->
    <div v-else class="flex flex-1 flex-col p-4 space-y-6">
      <!-- Header -->
      <div class="flex items-center justify-between">
        <div class="flex items-center gap-3">
          <Gamepad2 class="h-7 w-7 text-primary" />
          <div>
            <h1 class="text-2xl font-bold">{{ $t('instances.title') }}</h1>
            <p class="text-sm text-muted-foreground">
              {{ $t('instances.installedCount', { count: installedInstances.length }, installedInstances.length) }}
            </p>
          </div>
        </div>
        <div class="flex items-center gap-2">
          <button
            @click="router.push('/downloads?tab=modpack')"
            class="flex items-center gap-2 rounded-md bg-secondary px-3 py-1.5 text-sm font-medium text-secondary-foreground hover:bg-secondary/90 transition-colors"
          >
            <Package class="h-4 w-4" />
            {{ $t('instances.installModpack') }}
          </button>
          <button
            @click="router.push('/downloads?tab=instance')"
            class="flex items-center gap-2 rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground hover:bg-primary/90 transition-colors"
          >
            <Plus class="h-4 w-4" />
            {{ $t('instances.add') }}
          </button>
        </div>
      </div>

      <!-- Instance Grid -->
      <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 2xl:grid-cols-5 gap-4">
        <div
          v-for="instance in installedInstances"
          :key="instance.id"
          :data-drop-instance-id="instance.id"
          @click="openSettings(instance)"
          class="group flex flex-col h-[136px] rounded-2xl border border-white/20 bg-white/60 dark:bg-zinc-900/60 backdrop-blur-md hover:border-primary/50 hover:bg-white/80 dark:hover:bg-zinc-900/80 transition-all shadow-sm relative hover:z-50 focus-within:z-50 cursor-pointer overflow-hidden"
          :class="[
            openDropdownId === instance.id ? 'z-50' : '',
            hoveredInstanceId === instance.id
              ? 'ring-2 ring-emerald-500 dark:ring-emerald-400 !border-emerald-500/80 !bg-white/95 dark:!bg-zinc-900/95 shadow-lg shadow-emerald-500/10 -translate-y-0.5 z-40'
              : isDragging && hoveredInstanceId
                ? 'opacity-60'
                : ''
          ]"
        >
          <!-- Status Overlay -->
          <div v-if="isInstanceBusy(instance)" class="absolute inset-0 z-10 bg-white/50 dark:bg-black/50 backdrop-blur-[1px] flex items-center justify-center rounded-2xl">
            <div class="bg-background/90 px-3 py-1.5 rounded-full flex items-center gap-2 shadow-sm border border-border">
              <Loader2 class="h-4 w-4 animate-spin text-primary" />
              <span class="text-xs font-medium">
                {{ $t(getInstanceStatusLabel(instance.status) || 'instances.processing') }}
              </span>
            </div>
          </div>

          <!-- Top section -->
          <div class="flex-1 p-4 flex items-start justify-between gap-2 min-h-0">
            <div class="min-w-0 flex items-start gap-3 flex-1">
              <InstanceIcon
                :icon-path="instance.iconPath"
                :alt="instance.name"
                class="mt-0.5 w-10 h-10 shrink-0 rounded-xl"
              />
              <div class="min-w-0 flex-1 flex flex-col">
                <h3 class="font-bold truncate text-[15px]" :title="instance.name">{{ instance.name }}</h3>
                <div class="flex items-center gap-1.5 mt-1.5 flex-wrap overflow-hidden max-h-[40px]">
                  <span
                    v-if="instance.status === 'running'"
                    class="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-semibold leading-none bg-emerald-100 text-emerald-700 dark:bg-emerald-900/40 dark:text-emerald-300 shrink-0 border border-emerald-200 dark:border-emerald-800"
                  >
                    <span class="h-1.5 w-1.5 rounded-full bg-emerald-500 animate-pulse"></span>
                    {{ $t('instances.running') }}
                  </span>
                  <span class="text-[10px] text-muted-foreground font-mono shrink-0 bg-neutral-200/50 dark:bg-zinc-800/50 px-1.5 py-0.5 rounded-md">
                    {{ instance.mcVersion }}
                  </span>
                  <span
                    class="inline-flex items-center rounded-md px-1.5 py-0.5 text-[10px] font-semibold leading-none shrink-0"
                    :class="loaderBadgeClass(instance.loaderType)"
                  >
                    {{ instance.loaderType }}
                  </span>
                  <span
                    v-if="instance.modpackType"
                    class="inline-flex items-center rounded-md px-1.5 py-0.5 text-[10px] font-semibold leading-none bg-purple-100 text-purple-700 dark:bg-purple-900/40 dark:text-purple-300 shrink-0"
                  >
                    {{ instance.modpackType }}
                  </span>
                  <span
                    v-if="instance.modpackVersion"
                    class="inline-flex items-center rounded-md px-1.5 py-0.5 text-[10px] font-semibold leading-none bg-zinc-100 text-zinc-700 dark:bg-zinc-800 dark:text-zinc-400 shrink-0"
                  >
                    {{ normalizedModpackVersion(instance.modpackVersion) }}
                  </span>
                </div>
              </div>
            </div>
            
            <div class="shrink-0 flex items-center -mr-1 -mt-1 relative z-20">
              <button
                @click.stop="openRenameDialog(instance)"
                class="p-1.5 rounded-md hover:bg-primary/10 text-muted-foreground hover:text-primary transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                :disabled="isInstanceBusy(instance) || instance.status === 'running'"
                :title="$t('instances.rename', 'Rename')"
              >
                <Pencil class="h-4 w-4" />
              </button>
              <button 
                v-if="instance.modpackType && instance.modpackProjectId && instance.modpackVersion"
                @click.stop="shareModpack(instance)"
                class="p-1.5 rounded-md hover:bg-primary/10 text-muted-foreground hover:text-primary transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                :disabled="isInstanceBusy(instance)"
                :title="$t('instances.shareModpack', 'Share Modpack')"
              >
                <Check v-if="copiedShareInstanceId === instance.id" class="h-4 w-4 text-green-500" />
                <Share2 v-else class="h-4 w-4" />
              </button>
              <button
                @click.stop="confirmDeleteInstance(instance)"
                class="p-1.5 rounded-md hover:bg-red-500/10 text-muted-foreground hover:text-red-500 transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                :disabled="isInstanceBusy(instance)"
                :title="$t('instances.delete')"
              >
                <Trash2 class="h-4 w-4" />
              </button>
            </div>
          </div>

          <!-- Bottom stats footer -->
          <!-- Bottom stats / drop footer -->
          <div
            v-if="hoveredInstanceId === instance.id"
            class="px-4 py-2 border-t border-emerald-500/20 bg-emerald-500/10 dark:bg-emerald-500/15 flex items-center justify-between text-[11px] font-semibold text-emerald-700 dark:text-emerald-300 shrink-0 mt-auto gap-2"
          >
            <div class="flex items-center gap-1.5 min-w-0 truncate">
              <UploadCloud class="w-3.5 h-3.5 shrink-0 animate-bounce" />
              <span class="truncate">{{ $t('dropInstall.dropToInstallHere', 'Drop to install to this instance') }}</span>
            </div>
            <span
              v-if="draggedFiles.length > 0"
              class="shrink-0 rounded-full bg-emerald-500/20 dark:bg-emerald-400/20 px-2 py-0.5 text-[10px] font-bold"
            >
              {{ draggedFiles.length === 1 ? $t(`dropInstall.kind${draggedFiles[0].kind}`, draggedFiles[0].kind) : `${draggedFiles.length}` }}
            </span>
          </div>
          <div v-else-if="statsError" class="px-4 py-2 border-t border-black/5 dark:border-white/10 flex items-center justify-center text-[11px] text-red-500 shrink-0 mt-auto gap-1">
            <AlertTriangle class="w-3.5 h-3.5" />
            <span>{{ $t('instances.statisticsError', 'Failed to load statistics') }}</span>
          </div>
          <div v-else class="px-4 py-2 border-t border-black/5 dark:border-white/10 flex items-center justify-between text-[11px] text-muted-foreground shrink-0 mt-auto">
            <div class="flex items-center gap-1.5 font-medium">
              <Clock class="w-3.5 h-3.5 opacity-70" />
              <span>{{ $t('home.playTime', { hours: formatPlayTime(getInstanceStats(instance.id)?.playTimeSeconds || 0) }) }}</span>
            </div>
            <div class="flex items-center gap-1.5 font-medium">
              <Play class="w-3.5 h-3.5 opacity-70" />
              <span>{{ $t('home.launchCount', { count: getInstanceStats(instance.id)?.launchCount || 0 }) }}</span>
            </div>
          </div>
        </div>
      </div>
    </div>

    

    <!-- Delete Confirmation Dialog -->
    <AlertDialog
      :open="showDeleteDialog"
      @update:open="showDeleteDialog = $event"
    >
      <AlertDialogTitle class="text-xl font-semibold text-neutral-900 dark:text-white">{{ $t('instances.settingsDialog.deleteTitle') }}</AlertDialogTitle>
      <AlertDialogDescription class="mt-2 text-sm text-neutral-600 dark:text-neutral-400">
        {{ $t('instances.settingsDialog.deleteDescPrefix') }}
        <strong class="text-neutral-900 dark:text-white">{{ deletingInstanceName }}</strong
        >{{ $t('instances.settingsDialog.deleteDescSuffix') }}
        <span class="block mt-2 text-red-600 dark:text-red-500 font-medium">{{ $t('instances.settingsDialog.deleteUndone') }}</span>
        <span v-if="hasDataToDelete" class="block mt-4 p-3 bg-red-100 text-red-700 dark:bg-red-900/30 dark:text-red-400 font-bold rounded border border-red-200 dark:border-red-800">
          ⚠️ {{ $t('instances.settingsDialog.deleteWarning') }}
        </span>
      </AlertDialogDescription>
      <div class="flex justify-end gap-3 mt-6">
        <button
          @click="showDeleteDialog = false"
          class="px-3 py-1.5 text-sm font-medium border rounded-md hover:bg-muted transition-colors"
          :disabled="isDeletingInstance"
        >
          {{ $t('common.cancel', 'Cancel') }}
        </button>
        <button
          @click="deleteInstance"
          :disabled="isDeletingInstance"
          class="flex items-center gap-2 px-3 py-1.5 text-sm font-medium bg-red-600 dark:bg-red-700 text-white rounded-md hover:bg-red-700 dark:hover:bg-red-600 disabled:opacity-50 transition-colors"
        >
          <Trash2 v-if="isDeletingInstance" class="h-4 w-4 animate-spin" />
          <Trash2 v-else class="h-4 w-4" />
          {{ $t('instances.delete') }}
        </button>
      </div>
    </AlertDialog>

    <!-- Rename Instance Dialog -->
    <InstanceRenameModal
      :open="showRenameDialog"
      :instance-id="renamingInstanceId"
      :instance-name="renamingInstanceName"
      @update:open="showRenameDialog = $event"
    />
  </div>
</template>
