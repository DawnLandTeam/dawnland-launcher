<template>
  <div :class="embedded ? 'flex-1 min-h-0 flex flex-col' : 'flex-1 h-full w-full flex flex-col min-h-0 bg-white/40 dark:bg-zinc-900/40'">
    <div v-if="!embedded" class="px-6 py-4 border-b border-neutral-200/50 dark:border-zinc-800/50 flex-shrink-0 flex items-center justify-between">
      <h3 class="text-lg font-semibold flex items-center gap-2">
        <Package class="w-5 h-5 text-primary" />
        {{ $t('instances.localDatapacksTitle', 'Local Datapacks Management') }}
      </h3>
    </div>

    <div class="flex-1 overflow-y-auto overflow-x-hidden p-6 flex flex-col gap-4 minimal-scrollbar">
      <div class="flex flex-col sm:flex-row sm:items-center gap-3">
        <!-- World Selector -->
        <div class="w-full sm:w-64 flex-shrink-0">
          <DSelect
            v-model="selectedWorld"
            :options="worldOptions"
            :placeholder="$t('instances.selectWorldToManage', 'Select World')"
            class="w-full"
            :disabled="loadingWorlds"
          />
        </div>

        <DInput
          v-model="searchQuery"
          :placeholder="$t('instances.searchLocalDatapacks', 'Search installed datapacks...')"
          class="flex-1"
          :disabled="!selectedWorld"
        >
          <template #prefix>
            <Search class="w-4 h-4 text-muted-foreground" />
          </template>
        </DInput>

        <DButton
          v-if="autoRenameEnabled"
          variant="outline"
          @click="showRenameModal = true"
          :disabled="!selectedWorld"
          :title="$t('instances.resourceNaming.batchRenameBtnTip')"
        >
          <FolderSync class="w-4 h-4 mr-1.5" />
          {{ $t('instances.resourceNaming.batchRenameBtn') }}
        </DButton>
        
        <DButton variant="primary" @click="handleDownloadMore" :disabled="!selectedWorld">
          <Download class="w-4 h-4 mr-2" />
          {{ $t('instances.downloadMoreDatapacks', 'Download More Datapacks') }}
        </DButton>
      </div>

      <div v-if="loadingWorlds || loadingDatapacks" class="flex justify-center items-center py-12 flex-1">
        <div class="w-8 h-8 border-4 border-primary border-t-transparent rounded-full animate-spin"></div>
      </div>
      
      <div v-else-if="!selectedWorld" class="flex flex-col items-center justify-center py-16 text-center text-muted-foreground flex-1">
        <Globe2 class="w-16 h-16 mb-4 opacity-20" />
        <p class="text-lg font-medium">{{ $t('instances.selectWorldToManage', 'Select a World to Manage') }}</p>
      </div>

      <div v-else-if="filteredDatapacks.length === 0" class="flex flex-col items-center justify-center py-16 text-center text-muted-foreground flex-1">
        <Package class="w-16 h-16 mb-4 opacity-20" />
        <p class="text-lg font-medium">{{ $t('instances.noLocalDatapacks', 'No datapacks found in this world') }}</p>
      </div>
      
      <div v-else class="grid gap-3">
        <div 
          v-for="pack in filteredDatapacks" 
          :key="pack.filename"
          class="flex items-center gap-4 p-3 rounded-lg border bg-card text-card-foreground shadow-sm transition-all hover:shadow-md"
        >
          <div class="w-12 h-12 rounded bg-muted flex items-center justify-center overflow-hidden flex-shrink-0 border">
            <FolderArchive v-if="pack.filename.endsWith('.zip')" class="w-6 h-6 text-muted-foreground" />
            <Folder v-else class="w-6 h-6 text-muted-foreground" />
          </div>
          
          <div class="flex-1 min-w-0">
            <div class="font-medium text-sm truncate" :title="getPackDisplay(pack).primaryTitle">
              {{ getPackDisplay(pack).primaryTitle }}
            </div>
            <div class="text-xs text-muted-foreground mt-1 flex items-center gap-2">
              <span>{{ pack.is_dir ? 'Folder' : formatSize(pack.size) }}</span>
              <span v-if="getPackDisplay(pack).secondaryDetail" class="truncate" :title="getPackDisplay(pack).secondaryDetail">
                {{ getPackDisplay(pack).secondaryDetail }}
              </span>
            </div>
          </div>
          
          <div class="flex items-center gap-2 flex-shrink-0">
            <DButton
              v-if="!pack.is_dir && resourceNamingSettings.enableOnlineTranslation"
              variant="ghost"
              size="sm"
              class="px-2"
              :title="$t('instances.resourceNaming.editTranslationTitle')"
              @click="openEditTranslation(pack)"
            >
              <Languages class="w-4 h-4 text-muted-foreground" />
            </DButton>
            <DButton 
              variant="danger" 
              size="sm" 
              class="px-2"
              @click="confirmDelete(pack)"
            >
              <Trash2 class="w-4 h-4" />
            </DButton>
          </div>
        </div>
      </div>
    </div>

    <!-- Delete Confirmation Alert Dialog -->
    <AlertDialog :open="showDeleteConfirm" @update:open="showDeleteConfirm = $event">
      <div class="space-y-4">
        <AlertDialogTitle>{{ $t('instances.deleteDatapackConfirm', 'Are you sure you want to delete this datapack?') }}</AlertDialogTitle>
        <AlertDialogDescription>
          {{ $t('instances.deleteDatapackConfirmDesc', 'This action cannot be undone. The datapack will be permanently deleted.') }}
          <br/><br/>
          <strong class="text-foreground break-all">{{ packToDelete?.filename }}</strong>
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

    <ResourceRenameModal
      :open="showRenameModal"
      :instance-id="instanceId"
      :categories="['Datapack']"
      @update:open="showRenameModal = $event"
      @applied="loadDatapacks"
    />

    <ResourceTranslationEditModal
      :open="showEditTranslationModal"
      :target="editingTranslationTarget"
      @update:open="showEditTranslationModal = $event"
      @saved="loadDatapacks"
    />
  </div>
</template>

<script setup lang="ts">
import { ref, computed, watch, onMounted, onUnmounted, onActivated } from 'vue';
import { useRouter } from 'vue-router';
import { useI18n } from 'vue-i18n';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { Package, Search, Download, Trash2, Globe2, FolderArchive, Folder, FolderSync, Languages } from '@lucide/vue';
import { AlertDialog, AlertDialogTitle, AlertDialogDescription } from '../ui/alert-dialog';
import DInput from '../ui/DInput.vue';
import DButton from '../ui/DButton.vue';
import DSelect from '../ui/DSelect.vue';
import ResourceRenameModal from './ResourceRenameModal.vue';
import ResourceTranslationEditModal, { type TranslationEditTarget } from './ResourceTranslationEditModal.vue';
import { formatResourceDisplay, useResourceNaming } from '../../composables/useResourceNaming';
import { toast } from '../../composables/useToast';
import { getErrorMessage } from '../../utils/error';
import { createLogger } from '../../utils/logger';

const logger = createLogger('InstanceDatapacksTab');
import { useFileDrop, INSTANCE_ASSETS_UPDATED_EVENT } from '../../composables/useFileDrop';
import type { InstanceAssetsUpdatedDetail } from '../../types/drop';
import { RESOURCE_NAMING_UPDATED_EVENT, type LocalDatapackItem } from '../../types/resourceNaming';

const props = defineProps<{
  instanceId: string;
  initialWorld?: string;
  embedded?: boolean;
}>();

const router = useRouter();
const { t } = useI18n();
const { resourceNamingSettings, autoRenameEnabled, refreshResourceNamingSettings } = useResourceNaming();
const showRenameModal = ref(false);
const showEditTranslationModal = ref(false);
const editingTranslationTarget = ref<TranslationEditTarget | null>(null);

const loadingWorlds = ref(false);
const worldOptions = ref<{label: string, value: string}[]>([]);
const selectedWorld = ref<string>('');
const { setActiveDatapackWorld } = useFileDrop();

const datapacks = ref<LocalDatapackItem[]>([]);
const loadingDatapacks = ref(false);
const searchQuery = ref('');

const showDeleteConfirm = ref(false);
const packToDelete = ref<LocalDatapackItem | null>(null);
const isDeleting = ref(false);

function getPackDisplay(pack: LocalDatapackItem) {
  return formatResourceDisplay(resourceNamingSettings.value.managementDisplayStyle, {
    zhName: pack.zh_name,
    rawName: null,
    filename: pack.filename,
    originalFilename: pack.original_filename,
  });
}

function openEditTranslation(pack: LocalDatapackItem) {
  if (!selectedWorld.value) return;
  editingTranslationTarget.value = {
    category: 'Datapack',
    instanceId: props.instanceId,
    relPath: `saves/${selectedWorld.value}/datapacks/${pack.filename}`,
    filename: pack.original_filename || pack.filename,
    source: pack.source ?? null,
    projectId: pack.project_id ?? null,
    slug: pack.slug ?? null,
    rawName: pack.original_filename || pack.filename,
    currentZhName: pack.zh_name ?? null,
  };
  showEditTranslationModal.value = true;
}

const filteredDatapacks = computed(() => {
  if (!searchQuery.value) return datapacks.value;
  const q = searchQuery.value.toLowerCase();
  return datapacks.value.filter(pack => 
    (pack.zh_name && pack.zh_name.toLowerCase().includes(q)) ||
    (pack.original_filename && pack.original_filename.toLowerCase().includes(q)) ||
    pack.filename.toLowerCase().includes(q)
  );
});

let worldsLoadSeq = 0;
let datapacksLoadSeq = 0;

async function loadWorlds() {
  const currentInstanceId = props.instanceId;
  if (!currentInstanceId) {
    worldOptions.value = [];
    selectedWorld.value = '';
    datapacks.value = [];
    return;
  }

  const seq = ++worldsLoadSeq;
  loadingWorlds.value = true;
  try {
    const saves = await invoke<string[]>('get_instance_saves', { instanceId: currentInstanceId });
    if (seq !== worldsLoadSeq || props.instanceId !== currentInstanceId) {
      return;
    }
    worldOptions.value = saves.map(save => ({ label: save, value: save }));
    if (worldOptions.value.length > 0) {
      if (props.initialWorld && saves.includes(props.initialWorld)) {
        selectedWorld.value = props.initialWorld;
      } else if (!selectedWorld.value || !saves.includes(selectedWorld.value)) {
        selectedWorld.value = worldOptions.value[0].value;
      } else {
        // Even if the selected world name matches across instances, reload datapacks for the new instance
        loadDatapacks();
      }
    } else {
      selectedWorld.value = '';
      datapacks.value = [];
    }
  } catch (e) {
    if (seq !== worldsLoadSeq || props.instanceId !== currentInstanceId) {
      return;
    }
    logger.error('Failed to load worlds:', e);
    worldOptions.value = [];
    selectedWorld.value = '';
    datapacks.value = [];
    toast.error(t('common.error', 'Error'), getErrorMessage(e));
  } finally {
    if (seq === worldsLoadSeq && props.instanceId === currentInstanceId) {
      loadingWorlds.value = false;
    }
  }
}

async function loadDatapacks() {
  const currentInstanceId = props.instanceId;
  const currentWorld = selectedWorld.value;
  if (!currentInstanceId || !currentWorld) {
    datapacks.value = [];
    return;
  }
  
  const seq = ++datapacksLoadSeq;
  loadingDatapacks.value = true;
  try {
    const result = await invoke<LocalDatapackItem[]>('get_installed_datapacks', { 
      versionId: currentInstanceId,
      worldName: currentWorld
    });
    if (
      seq !== datapacksLoadSeq ||
      props.instanceId !== currentInstanceId ||
      selectedWorld.value !== currentWorld
    ) {
      return;
    }
    datapacks.value = result;
  } catch (error) {
    if (
      seq !== datapacksLoadSeq ||
      props.instanceId !== currentInstanceId ||
      selectedWorld.value !== currentWorld
    ) {
      return;
    }
    logger.error('Failed to load datapacks:', error);
    toast.error(
      t('common.error', 'Error'),
      getErrorMessage(error)
    );
  } finally {
    if (
      seq === datapacksLoadSeq &&
      props.instanceId === currentInstanceId &&
      selectedWorld.value === currentWorld
    ) {
      loadingDatapacks.value = false;
    }
  }
}

watch(() => props.instanceId, () => {
  searchQuery.value = '';
  datapacks.value = [];
  loadWorlds();
}, { immediate: true });

watch(selectedWorld, (val) => {
  setActiveDatapackWorld(val || null);
  loadDatapacks();
});

watch(
  () => props.initialWorld,
  (nextWorld) => {
    if (nextWorld && worldOptions.value.some((w) => w.value === nextWorld)) {
      selectedWorld.value = nextWorld;
    }
  },
);

function handleAssetsUpdated(event: Event) {
  const detail = (event as CustomEvent<InstanceAssetsUpdatedDetail>).detail;
  if (!detail || detail.instanceId !== props.instanceId) return;
  if (detail.kinds.includes('World')) {
    loadWorlds();
  } else if (detail.kinds.includes('Datapack')) {
    loadDatapacks();
  }
}

function handleNamingSettingsUpdated() {
  refreshResourceNamingSettings();
}

let unlistenTranslationUpdate: UnlistenFn | null = null;

onMounted(async () => {
  setActiveDatapackWorld(selectedWorld.value || null);
  globalThis.addEventListener(INSTANCE_ASSETS_UPDATED_EVENT, handleAssetsUpdated);
  globalThis.addEventListener(RESOURCE_NAMING_UPDATED_EVENT, handleNamingSettingsUpdated);
  try {
    unlistenTranslationUpdate = await listen<{ instanceId: string }>('instance-translations-updated', (ev) => {
      if (ev.payload?.instanceId === props.instanceId) {
        loadDatapacks();
      }
    });
  } catch {
    // non-tauri test env
  }
});

onActivated(() => {
  setActiveDatapackWorld(selectedWorld.value || null);
  refreshResourceNamingSettings();
  loadWorlds();
});

onUnmounted(() => {
  setActiveDatapackWorld(null);
  globalThis.removeEventListener(INSTANCE_ASSETS_UPDATED_EVENT, handleAssetsUpdated);
  globalThis.removeEventListener(RESOURCE_NAMING_UPDATED_EVENT, handleNamingSettingsUpdated);
  if (unlistenTranslationUpdate) {
    unlistenTranslationUpdate();
    unlistenTranslationUpdate = null;
  }
});

function confirmDelete(pack: LocalDatapackItem) {
  packToDelete.value = pack;
  showDeleteConfirm.value = true;
}

async function executeDelete() {
  if (!packToDelete.value || !selectedWorld.value) return;
  
  isDeleting.value = true;
  try {
    await invoke('delete_local_datapack', {
      versionId: props.instanceId,
      worldName: selectedWorld.value,
      filename: packToDelete.value.filename,
    });
    
    // Remove from list
    datapacks.value = datapacks.value.filter(p => p.filename !== packToDelete.value!.filename);
    showDeleteConfirm.value = false;
  } catch (error) {
    logger.error('Failed to delete datapack:', error);
    toast.error(
      t('common.error', 'Error'),
      getErrorMessage(error)
    );
  } finally {
    isDeleting.value = false;
  }
}

function handleDownloadMore() {
  router.push({ path: '/downloads', query: { tab: 'datapack', instanceId: props.instanceId, world: selectedWorld.value } });
}

function formatSize(bytes: number) {
  if (bytes === 0) return '0 B';
  const k = 1024;
  const sizes = ['B', 'KB', 'MB', 'GB'];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return Number.parseFloat((bytes / Math.pow(k, i)).toFixed(2)) + ' ' + sizes[i];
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
