<template>
  <div class="flex-1 h-full w-full flex flex-col min-h-0 bg-white/40 dark:bg-zinc-900/40">
    <div class="px-6 py-4 border-b border-neutral-200/50 dark:border-zinc-800/50 flex-shrink-0 flex items-center justify-between">
      <h3 class="text-lg font-semibold flex items-center gap-2">
        <Package class="w-5 h-5 text-primary" />
        {{ $t('instances.localModsTitle', 'Local Mods Management') }}
      </h3>
    </div>

    <div class="flex-shrink-0 px-6 pt-6 pb-4 flex flex-col gap-4">
      <!-- Vanilla Instance Warning Banner -->
      <div
        v-if="isVanilla"
        class="flex flex-col sm:flex-row sm:items-center justify-between gap-3 p-3.5 rounded-lg border border-primary/30 bg-primary/5 text-xs text-neutral-800 dark:text-neutral-200"
      >
        <div class="flex items-center gap-2.5">
          <AlertCircle class="w-4 h-4 text-primary shrink-0" />
          <span>{{ t('instances.loaderManagement.installBanner', 'This instance is pure Vanilla Minecraft, which cannot run mods. Install a Mod Loader to enable mod support!') }}</span>
        </div>
        <DButton size="sm" variant="primary" class="shrink-0" @click="showInstallDialog = true">
          <Download class="w-3.5 h-3.5 mr-1.5" />
          {{ t('instances.loaderManagement.installLoaderBtn', 'Install Mod Loader') }}
        </DButton>
      </div>

      <div class="flex items-center gap-3">
        <DInput
          v-model="searchQuery"
          :placeholder="$t('instances.searchLocalMods', 'Search installed mods...')"
          class="flex-1"
        >
          <template #prefix>
            <Search class="w-4 h-4 text-muted-foreground" />
          </template>
        </DInput>

        <DButton
          v-if="autoRenameEnabled"
          variant="outline"
          @click="showRenameModal = true"
          :title="$t('instances.resourceNaming.batchRenameBtnTip')"
        >
          <FolderSync class="w-4 h-4 mr-1.5" />
          {{ $t('instances.resourceNaming.batchRenameBtn') }}
        </DButton>

        <DButton variant="outline" @click="showPresetModal = true">
          <Layers class="w-4 h-4 mr-1.5" />
          {{ $t('instances.applyPreset') }}
        </DButton>
        
        <DButton variant="outline" @click="loadMods({ silent: true })" class="px-3" :disabled="loading || refreshing">
          <RefreshCw class="w-4 h-4" :class="{ 'animate-spin': loading || refreshing }" />
        </DButton>
        
        <DButton variant="primary" @click="handleDownloadMore">
          <Download class="w-4 h-4 mr-2" />
          {{ $t('instances.downloadMoreMods', 'Download More Mods') }}
        </DButton>
      </div>
    </div>

    <div v-if="loading" class="flex-1 min-h-0 flex justify-center items-center py-12">
      <div class="w-8 h-8 border-4 border-primary border-t-transparent rounded-full animate-spin"></div>
    </div>
      
    <div v-else-if="displayMods.length === 0" class="flex-1 min-h-0 flex flex-col items-center justify-center py-16 text-center text-muted-foreground">
      <Package class="w-16 h-16 mb-4 opacity-20" />
      <p class="text-lg font-medium">{{ $t('instances.noLocalMods', 'No mods installed for this instance') }}</p>
    </div>
      
    <div v-else v-bind="containerProps" class="flex-1 min-h-0 overflow-y-auto overflow-x-hidden px-6 pb-6 minimal-scrollbar">
      <div v-bind="wrapperProps">
        <div
          v-for="{ data: item } in virtualMods"
          :key="item.mod.filename"
          class="h-[86px] pb-3"
        >
          <div
            class="h-full flex items-center gap-4 px-3 rounded-lg border bg-card text-card-foreground shadow-sm transition-all hover:shadow-md"
            :class="{'opacity-60': !item.mod.enabled}"
          >
            <div class="w-12 h-12 rounded bg-muted flex items-center justify-center overflow-hidden flex-shrink-0 border">
              <img
                v-if="item.mod.iconUrl && !item.mod.iconError"
                :src="convertFileSrc(item.mod.iconUrl)"
                :alt="item.display.primaryTitle"
                loading="lazy"
                decoding="async"
                class="w-full h-full object-cover"
                @error="item.mod.iconError = true"
              />
              <Puzzle v-else class="w-6 h-6 text-muted-foreground" />
            </div>
            
            <div class="flex-1 min-w-0">
              <div class="font-medium text-sm truncate" :title="item.display.primaryTitle">
                {{ item.display.primaryTitle }}
              </div>
              <div class="text-xs text-muted-foreground mt-1 flex items-center gap-2">
                <span v-if="item.mod.managedByModpack" class="bg-primary/10 text-primary px-1.5 py-0.5 rounded text-[10px] border border-primary/20">{{ $t('instances.modpack', 'Modpack') }}</span>
                <span v-else class="bg-secondary text-secondary-foreground px-1.5 py-0.5 rounded text-[10px] border">{{ $t('instances.manual', 'Manual') }}</span>
                <span v-if="item.mod.version && !item.mod.version.includes('${')" class="bg-secondary px-1.5 py-0.5 rounded">{{ item.mod.version }}</span>
                <span class="truncate" :title="item.display.secondaryDetail || item.mod.filename">
                  {{ item.display.secondaryDetail || item.mod.filename }}
                </span>
              </div>
            </div>
            
            <div class="flex items-center gap-2 flex-shrink-0">
              <DButton
                v-if="resourceNamingSettings.enableOnlineTranslation"
                variant="ghost"
                size="sm"
                class="px-2"
                :title="$t('instances.resourceNaming.editTranslationTitle')"
                @click="openEditTranslation(item.mod)"
              >
                <Languages class="w-4 h-4 text-muted-foreground" />
              </DButton>

              <DButton 
                :variant="item.mod.enabled ? 'outline' : 'secondary'"
                size="sm"
                @click="toggleMod(item.mod)"
                :disabled="item.mod.isToggling"
                class="w-20"
              >
                <template v-if="item.mod.isToggling">
                  <div class="w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin"></div>
                </template>
                <template v-else>
                  {{ item.mod.enabled ? $t('instances.disable', 'Disable') : $t('instances.enable', 'Enable') }}
                </template>
              </DButton>
              
              <DButton 
                variant="danger" 
                size="sm" 
                class="px-2"
                @click="confirmDelete(item.mod)"
              >
                <Trash2 class="w-4 h-4" />
              </DButton>
            </div>
          </div>
        </div>
      </div>
    </div>

    <!-- Delete Confirmation Alert Dialog -->
    <AlertDialog :open="showDeleteConfirm" @update:open="showDeleteConfirm = $event">
      <div class="space-y-4">
        <AlertDialogTitle>{{ $t('instances.deleteModConfirm', 'Are you sure you want to delete this mod?') }}</AlertDialogTitle>
        <AlertDialogDescription>
          {{ $t('instances.deleteModConfirmDesc', 'This action cannot be undone. The mod file will be permanently deleted.') }}
          <br/><br/>
          <strong class="text-foreground break-all">{{ modToDelete?.name || modToDelete?.filename }}</strong>
        </AlertDialogDescription>
        <div class="flex flex-col-reverse sm:flex-row sm:justify-end sm:space-x-2 mt-4">
          <DButton variant="outline" @click="showDeleteConfirm = false">{{ $t('instances.cancel', 'Cancel') }}</DButton>
          <DButton variant="danger" @click="executeDelete" :disabled="isDeleting">
             <template v-if="isDeleting">
               <div class="w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin mr-2"></div>
             </template>
             {{ $t('instances.delete', 'Delete') }}
          </DButton>
        </div>
      </div>
    </AlertDialog>

    <ModLoaderInstallDialog
      :open="showInstallDialog"
      :instance-id="instanceId"
      :mc-version="currentInstance?.mcVersion || ''"
      :current-loader-type="currentInstance?.loaderType || 'Vanilla'"
      :current-loader-version="currentInstance?.loaderVersion"
      mode="install"
      @update:open="showInstallDialog = $event"
      @success="handleInstallSuccess"
    />

    <ResourceRenameModal
      :open="showRenameModal"
      :instance-id="instanceId"
      :categories="['Mod']"
      @update:open="showRenameModal = $event"
      @applied="loadMods({ silent: true })"
    />

    <ResourceTranslationEditModal
      :open="showEditTranslationModal"
      :target="editingTranslationTarget"
      @update:open="showEditTranslationModal = $event"
      @saved="loadMods({ silent: true })"
    />

    <InstancePresetModal
      :open="showPresetModal"
      :instance-id="instanceId"
      category="mods"
      @update:open="showPresetModal = $event"
      @applied="loadMods({ silent: true })"
    />
  </div>
</template>

<script setup lang="ts">
import { ref, computed, watch, onMounted, onUnmounted, onActivated } from 'vue';
import { useVirtualList } from '@vueuse/core';
import { useRouter } from 'vue-router';
import { useI18n } from 'vue-i18n';
import { invoke, convertFileSrc } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { Package, Search, Puzzle, Download, Trash2, RefreshCw, AlertCircle, FolderSync, Languages, Layers } from '@lucide/vue';
import { AlertDialog, AlertDialogTitle, AlertDialogDescription } from '../ui/alert-dialog';
import DInput from '../ui/DInput.vue';
import DButton from '../ui/DButton.vue';
import ModLoaderInstallDialog from './ModLoaderInstallDialog.vue';
import ResourceRenameModal from './ResourceRenameModal.vue';
import ResourceTranslationEditModal, { type TranslationEditTarget } from './ResourceTranslationEditModal.vue';
import InstancePresetModal from './InstancePresetModal.vue';
import { useInstances } from '../../composables/useInstances';
import { formatResourceDisplay, useResourceNaming } from '../../composables/useResourceNaming';
import { toast } from '../../composables/useToast';
import { getErrorMessage } from '../../utils/error';
import { createLogger } from '../../utils/logger';

const logger = createLogger('InstanceModsTab');
import { INSTANCE_ASSETS_UPDATED_EVENT } from '../../composables/useFileDrop';
import type { InstanceAssetsUpdatedDetail } from '../../types/drop';
import { RESOURCE_NAMING_UPDATED_EVENT, type LocalModItem } from '../../types/resourceNaming';

const props = defineProps<{
  instanceId: string;
  instance?: any;
}>();

const { instances, fetchInstances } = useInstances();
const { resourceNamingSettings, autoRenameEnabled, refreshResourceNamingSettings } = useResourceNaming();
const showInstallDialog = ref(false);
const showRenameModal = ref(false);
const showPresetModal = ref(false);
const showEditTranslationModal = ref(false);
const editingTranslationTarget = ref<TranslationEditTarget | null>(null);

const currentInstance = computed(() => {
  if (props.instance) return props.instance;
  return instances.value.find((i) => i.id === props.instanceId);
});

const isVanilla = computed(() => {
  const type = currentInstance.value?.loaderType;
  return type ? type.toLowerCase() === 'vanilla' : false;
});

async function handleInstallSuccess() {
  await fetchInstances(true);
}

const router = useRouter();
const { t } = useI18n();

interface LocalMod extends LocalModItem {
  isToggling?: boolean;
  iconError?: boolean;
}

const mods = ref<LocalMod[]>([]);
const loading = ref(false);
const refreshing = ref(false);
const searchQuery = ref('');

const showDeleteConfirm = ref(false);
const modToDelete = ref<LocalMod | null>(null);
const isDeleting = ref(false);

function getModDisplay(mod: LocalMod) {
  return formatResourceDisplay(resourceNamingSettings.value.managementDisplayStyle, {
    zhName: mod.zhName,
    rawName: mod.name,
    filename: mod.filename,
    originalFilename: mod.originalFilename,
  });
}

function openEditTranslation(mod: LocalMod) {
  const safeModId = mod.modId && mod.modId.toLowerCase() !== 'examplemod' ? mod.modId : null;
  editingTranslationTarget.value = {
    category: 'Mod',
    instanceId: props.instanceId,
    relPath: `mods/${mod.filename}`,
    filename: mod.originalFilename || mod.filename,
    source: mod.source ?? null,
    projectId: mod.projectId ?? null,
    slug: mod.slug ?? safeModId,
    rawName: mod.name ?? mod.originalFilename ?? mod.filename,
    currentZhName: mod.zhName ?? null,
  };
  showEditTranslationModal.value = true;
}

const filteredMods = computed(() => {
  if (!searchQuery.value) return mods.value;
  const q = searchQuery.value.toLowerCase();
  return mods.value.filter(mod => 
    (mod.zhName && mod.zhName.toLowerCase().includes(q)) ||
    (mod.name && mod.name.toLowerCase().includes(q)) ||
    (mod.originalFilename && mod.originalFilename.toLowerCase().includes(q)) ||
    mod.filename.toLowerCase().includes(q)
  );
});

const displayMods = computed(() =>
  filteredMods.value.map((mod) => ({
    mod,
    display: getModDisplay(mod),
  }))
);

const {
  list: virtualMods,
  containerProps,
  wrapperProps,
  scrollTo,
} = useVirtualList(displayMods, {
  itemHeight: 86,
  overscan: 6,
});

watch(searchQuery, () => {
  scrollTo(0);
});

let loadSeq = 0;

async function loadMods(options?: { silent?: boolean }) {
  const currentInstanceId = props.instanceId;
  if (!currentInstanceId) {
    mods.value = [];
    return;
  }

  const seq = ++loadSeq;
  const isSilent = Boolean(options?.silent && mods.value.length > 0);
  if (isSilent) {
    refreshing.value = true;
  } else {
    loading.value = true;
  }
  try {
    const result = await invoke<LocalModItem[]>('get_installed_mods', { versionId: currentInstanceId });
    if (seq !== loadSeq || props.instanceId !== currentInstanceId) {
      return;
    }
    mods.value = result.map(mod => ({
      ...mod,
      isToggling: false,
      iconError: false
    }));
  } catch (error) {
    if (seq !== loadSeq || props.instanceId !== currentInstanceId) {
      return;
    }
    logger.error('Failed to load mods:', error);
    toast.error(
      t('common.error', 'Error'),
      getErrorMessage(error)
    );
  } finally {
    if (seq === loadSeq && props.instanceId === currentInstanceId) {
      loading.value = false;
      refreshing.value = false;
    }
  }
}

watch(() => props.instanceId, () => {
  searchQuery.value = '';
  mods.value = [];
  loadMods();
}, { immediate: true });

function handleAssetsUpdated(event: Event) {
  const detail = (event as CustomEvent<InstanceAssetsUpdatedDetail>).detail;
  if (detail && detail.instanceId === props.instanceId && detail.kinds.includes('Mod')) {
    loadMods({ silent: true });
  }
}

function handleNamingSettingsUpdated() {
  refreshResourceNamingSettings();
}

let unlistenTranslationUpdate: UnlistenFn | null = null;

onMounted(async () => {
  globalThis.addEventListener(INSTANCE_ASSETS_UPDATED_EVENT, handleAssetsUpdated);
  globalThis.addEventListener(RESOURCE_NAMING_UPDATED_EVENT, handleNamingSettingsUpdated);
  try {
    unlistenTranslationUpdate = await listen<{ instanceId: string }>('instance-translations-updated', (ev) => {
      if (ev.payload?.instanceId === props.instanceId) {
        loadMods({ silent: true });
      }
    });
  } catch {
    // non-tauri test env
  }
});

onActivated(() => {
  refreshResourceNamingSettings();
  loadMods({ silent: true });
});

onUnmounted(() => {
  globalThis.removeEventListener(INSTANCE_ASSETS_UPDATED_EVENT, handleAssetsUpdated);
  globalThis.removeEventListener(RESOURCE_NAMING_UPDATED_EVENT, handleNamingSettingsUpdated);
  if (unlistenTranslationUpdate) {
    unlistenTranslationUpdate();
    unlistenTranslationUpdate = null;
  }
});

async function toggleMod(mod: LocalMod) {
  if (mod.isToggling) return;
  
  mod.isToggling = true;
  const targetState = !mod.enabled;
  
  try {
    await invoke('toggle_mod_status', {
      versionId: props.instanceId,
      filename: mod.filename,
      enable: targetState
    });
    mod.enabled = targetState;
  } catch (error) {
    logger.error('Failed to toggle mod:', error);
    toast.error(
      t('common.error', 'Error'),
      getErrorMessage(error)
    );
  } finally {
    mod.isToggling = false;
  }
}

function confirmDelete(mod: LocalMod) {
  modToDelete.value = mod;
  showDeleteConfirm.value = true;
}

async function executeDelete() {
  if (!modToDelete.value) return;
  
  isDeleting.value = true;
  try {
    await invoke('delete_local_mod', {
      versionId: props.instanceId,
      filename: modToDelete.value.filename,
      isEnabled: modToDelete.value.enabled
    });
    
    // Remove from list
    mods.value = mods.value.filter(m => m.filename !== modToDelete.value!.filename);
    showDeleteConfirm.value = false;
  } catch (error) {
    logger.error('Failed to delete mod:', error);
    toast.error(
      t('common.error', 'Error'),
      getErrorMessage(error)
    );
  } finally {
    isDeleting.value = false;
  }
}

function handleDownloadMore() {
  router.push({ path: '/downloads', query: { tab: 'mod', instanceId: props.instanceId, source: 'modrinth' } });
}
</script>

<style scoped>
.minimal-scrollbar::-webkit-scrollbar {
  width: 4px;
}
.minimal-scrollbar::-webkit-scrollbar-track {
  background: transparent;
}
.minimal-scrollbar::-webkit-scrollbar-thumb {
  background: rgba(150, 150, 150, 0.3);
  border-radius: 4px;
}
:global(.dark) .minimal-scrollbar::-webkit-scrollbar-thumb {
  background: rgba(255, 255, 255, 0.2);
}
</style>

