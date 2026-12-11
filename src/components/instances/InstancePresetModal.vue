<script setup lang="ts">
import { ref, computed, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { useRouter } from 'vue-router';
import { invoke } from '@tauri-apps/api/core';
import { Search, Trash2, ArrowRight, RefreshCw, Edit, Layers, Sparkles, Box, Download } from '@lucide/vue';
import { DialogContent, DialogTitle } from '../ui/dialog';
import { AlertDialog, AlertDialogTitle, AlertDialogDescription } from '../ui/alert-dialog';
import DInput from '../ui/DInput.vue';
import DButton from '../ui/DButton.vue';
import { toast } from '../../composables/useToast';
import { getErrorMessage } from '../../utils/error';
import PresetResolveDialog from './PresetResolveDialog.vue';
import PresetEditorDialog from './PresetEditorDialog.vue';
import { createLogger } from '../../utils/logger';

const logger = createLogger('InstancePresetModal');

export type PresetModalCategory = 'mods' | 'shaders' | 'resourcepacks';

interface OnlinePresetItem {
  filename: string;
  isDir: boolean;
  size: number;
}

interface ResolvedPresetMod {
  project_id: string;
  project_name: string;
  filename: string;
}

interface FailedPresetMod {
  project_id: string;
  name: string;
}

interface ResolvedPresetData {
  resolved_mods: ResolvedPresetMod[];
  failed_mods: FailedPresetMod[];
}

const props = defineProps<{
  open: boolean;
  instanceId: string;
  category: PresetModalCategory;
}>();

const emit = defineEmits<{
  (e: 'update:open', value: boolean): void;
  (e: 'applied'): void;
}>();

const { t } = useI18n();
const router = useRouter();

const categoryMeta = computed<{
  assetType: 'mod_groups' | 'shaderpacks' | 'resourcepacks';
  downloadsTab: 'mod' | 'shader' | 'resourcepack';
  titleKey: string;
  titleFallback: string;
  searchPlaceholderKey: string;
  searchPlaceholderFallback: string;
  emptyKey: string;
  emptyFallback: string;
  hintKey: string;
  hintFallback: string;
}>(() => {
  switch (props.category) {
    case 'shaders':
      return {
        assetType: 'shaderpacks',
        downloadsTab: 'shader',
        titleKey: 'instances.customShaders',
        titleFallback: 'Shader Presets',
        searchPlaceholderKey: 'instances.searchCustomShaders',
        searchPlaceholderFallback: 'Search shader presets...',
        emptyKey: 'instances.noCustomShaders',
        emptyFallback: 'No shader presets found yet.',
        hintKey: 'instances.customShadersHint',
        hintFallback: 'Add shaders to a preset from the Download Center so you can auto-match and install compatible versions for any MC version or loader.',
      };
    case 'resourcepacks':
      return {
        assetType: 'resourcepacks',
        downloadsTab: 'resourcepack',
        titleKey: 'instances.customResourcepacks',
        titleFallback: 'Resource Pack Presets',
        searchPlaceholderKey: 'instances.searchCustomResourcepacks',
        searchPlaceholderFallback: 'Search resource pack presets...',
        emptyKey: 'instances.noCustomResourcepacks',
        emptyFallback: 'No resource pack presets found yet.',
        hintKey: 'instances.customResourcepacksHint',
        hintFallback: 'Add resource packs to a preset from the Download Center so you can auto-match and install compatible versions for any MC version.',
      };
    case 'mods':
    default:
      return {
        assetType: 'mod_groups',
        downloadsTab: 'mod',
        titleKey: 'instances.modGroup',
        titleFallback: 'Mod Presets',
        searchPlaceholderKey: 'instances.searchModGroups',
        searchPlaceholderFallback: 'Search mod presets...',
        emptyKey: 'instances.noCustomMods',
        emptyFallback: 'No mod presets found yet.',
        hintKey: 'instances.customModsHint',
        hintFallback: 'Add mods to a preset from the Download Center so you can auto-match and download compatible versions across different MC versions and mod loaders.',
      };
  }
});

const presets = ref<OnlinePresetItem[]>([]);
const loading = ref(false);
const searchQuery = ref('');

const showDeleteConfirm = ref(false);
const presetToDelete = ref<OnlinePresetItem | null>(null);
const isDeleting = ref(false);
const applyingPreset = ref<string | null>(null);

const showResolveDialog = ref(false);
const resolvedData = ref<ResolvedPresetData | null>(null);
const presetToApply = ref<string | null>(null);

const showEditorDialog = ref(false);
const presetToEdit = ref<string | null>(null);

const narrowedPresetName = computed<string>(() => presetToEdit.value ?? '');

function openEditor(preset: OnlinePresetItem) {
  presetToEdit.value = preset.filename;
  showEditorDialog.value = true;
}

const filteredPresets = computed(() => {
  if (!searchQuery.value) return presets.value;
  const q = searchQuery.value.toLowerCase();
  return presets.value.filter(preset =>
    preset.filename.replace(/\.json$/i, '').toLowerCase().includes(q)
  );
});

async function loadPresets() {
  loading.value = true;
  try {
    const result = await invoke<OnlinePresetItem[]>('get_asset_presets', {
      assetType: categoryMeta.value.assetType,
    });
    presets.value = [...(result ?? [])].sort((a, b) =>
      a.filename.toLowerCase().localeCompare(b.filename.toLowerCase()),
    );
  } catch (error) {
    logger.error('Failed to load online presets:', error);
    toast.error(t('common.error', 'Error'), getErrorMessage(error));
  } finally {
    loading.value = false;
  }
}

watch(
  () => [props.open, props.instanceId, props.category] as const,
  ([isOpen]) => {
    if (isOpen) {
      searchQuery.value = '';
      void loadPresets();
    }
  },
  { immediate: true },
);

function confirmDelete(preset: OnlinePresetItem) {
  presetToDelete.value = preset;
  showDeleteConfirm.value = true;
}

async function executeDelete() {
  if (!presetToDelete.value) return;
  isDeleting.value = true;
  try {
    await invoke('delete_custom_asset', {
      assetType: categoryMeta.value.assetType,
      filename: presetToDelete.value.filename,
    });
    presets.value = presets.value.filter(p => p.filename !== presetToDelete.value?.filename);
    showDeleteConfirm.value = false;
  } catch (error) {
    logger.error('Failed to delete preset:', error);
    toast.error(t('common.error', 'Error'), getErrorMessage(error));
  } finally {
    isDeleting.value = false;
  }
}

async function applyPreset(preset: OnlinePresetItem) {
  if (!props.instanceId || applyingPreset.value) return;

  applyingPreset.value = preset.filename;
  try {
    const result = await invoke<ResolvedPresetData>('resolve_preset_for_instance', {
      versionId: props.instanceId,
      assetType: categoryMeta.value.assetType,
      presetName: preset.filename,
    });

    resolvedData.value = result;
    presetToApply.value = preset.filename;
    showResolveDialog.value = true;
  } catch (error) {
    logger.error('Failed to resolve preset:', error);
    toast.error(t('common.error', 'Error'), getErrorMessage(error));
  } finally {
    applyingPreset.value = null;
  }
}

function handleResolveDialogClose() {
  showResolveDialog.value = false;
  resolvedData.value = null;
  presetToApply.value = null;
  emit('applied');
}

function goToDownloadsForPresets() {
  emit('update:open', false);
  void router.push({
    path: '/downloads',
    query: { tab: categoryMeta.value.downloadsTab },
  });
}
</script>

<template>
  <DialogContent :open="open" @update:open="emit('update:open', $event)" class="max-w-2xl p-5">
    <div class="flex items-center justify-between mb-4">
      <DialogTitle class="flex items-center gap-2">
        <Sparkles v-if="category === 'shaders'" class="w-5 h-5 text-primary" />
        <Box v-else-if="category === 'resourcepacks'" class="w-5 h-5 text-primary" />
        <Layers v-else class="w-5 h-5 text-primary" />
        {{ t(categoryMeta.titleKey, categoryMeta.titleFallback) }}
      </DialogTitle>
    </div>

    <div class="flex flex-col gap-4">
      <div class="flex items-center gap-2.5">
        <DInput
          v-model="searchQuery"
          :placeholder="t(categoryMeta.searchPlaceholderKey, categoryMeta.searchPlaceholderFallback)"
          class="flex-1"
        >
          <template #prefix>
            <Search class="w-4 h-4 text-muted-foreground" />
          </template>
        </DInput>

        <DButton variant="outline" size="sm" class="px-2.5" :disabled="loading" @click="loadPresets">
          <RefreshCw class="w-4 h-4" :class="{ 'animate-spin': loading }" />
        </DButton>
      </div>

      <div v-if="loading" class="flex justify-center items-center py-12">
        <div class="w-8 h-8 border-4 border-primary border-t-transparent rounded-full animate-spin"></div>
      </div>

      <div v-else-if="filteredPresets.length === 0" class="flex flex-col items-center justify-center py-12 text-center text-muted-foreground">
        <Layers class="w-12 h-12 mb-3 opacity-20" />
        <p class="text-base font-medium text-foreground">{{ t(categoryMeta.emptyKey, categoryMeta.emptyFallback) }}</p>
        <p class="text-xs mt-1.5 max-w-md leading-relaxed">{{ t(categoryMeta.hintKey, categoryMeta.hintFallback) }}</p>
        <DButton
          data-testid="preset-goto-downloads-btn"
          variant="primary"
          size="sm"
          class="mt-4"
          @click="goToDownloadsForPresets"
        >
          <Download class="w-4 h-4 mr-1.5" />
          {{ t('instances.goToDownloadsForPresets') }}
        </DButton>
      </div>

      <div v-else class="max-h-[55vh] overflow-y-auto space-y-2.5 pr-1">
        <div
          v-for="preset in filteredPresets"
          :key="preset.filename"
          class="flex items-center gap-3.5 p-3 rounded-lg border bg-card text-card-foreground shadow-sm"
        >
          <div class="w-10 h-10 rounded bg-muted flex items-center justify-center overflow-hidden flex-shrink-0 border">
            <Layers class="w-5 h-5 text-primary" />
          </div>

          <div class="flex-1 min-w-0">
            <div class="flex items-center gap-2">
              <span class="font-medium text-sm truncate" :title="preset.filename">
                {{ preset.filename.replace(/\.json$/i, '') }}
              </span>
              <span class="bg-primary/10 text-primary text-[10px] px-1.5 py-0.5 rounded border border-primary/20 flex-shrink-0 font-medium">
                {{ t('instances.presetGroup', 'Preset Group') }}
              </span>
            </div>
            <div class="text-xs text-muted-foreground mt-0.5">
              {{ t('instances.presetGroupHint', 'Online preset · auto-matches version & loader') }}
            </div>
          </div>

          <div class="flex items-center gap-1.5 flex-shrink-0">
            <DButton
              data-testid="preset-apply-btn"
              variant="primary"
              size="sm"
              class="px-3"
              :disabled="applyingPreset === preset.filename"
              @click="applyPreset(preset)"
            >
              <template v-if="applyingPreset === preset.filename">
                <div class="w-3.5 h-3.5 border-2 border-current border-t-transparent rounded-full animate-spin mr-1.5"></div>
                {{ t('instances.applying', 'Applying...') }}
              </template>
              <template v-else>
                <ArrowRight class="w-3.5 h-3.5 mr-1" />
                {{ t('instances.applyToInstance', 'Apply') }}
              </template>
            </DButton>

            <DButton
              variant="outline"
              size="sm"
              class="px-2"
              :title="t('instances.editPreset', 'Edit Preset')"
              @click="openEditor(preset)"
            >
              <Edit class="w-4 h-4" />
            </DButton>

            <DButton
              variant="danger"
              size="sm"
              class="px-2"
              @click="confirmDelete(preset)"
            >
              <Trash2 class="w-4 h-4" />
            </DButton>
          </div>
        </div>
      </div>
    </div>

    <AlertDialog :open="showDeleteConfirm" @update:open="showDeleteConfirm = $event">
      <div class="space-y-4">
        <AlertDialogTitle>{{ t('instances.deleteConfirm', 'Are you sure you want to delete this?') }}</AlertDialogTitle>
        <AlertDialogDescription>
          {{ t('instances.deleteGlobalAssetConfirmDesc', 'This action cannot be undone. The preset will be permanently deleted.') }}
          <br/><br/>
          <strong class="text-foreground break-all">{{ presetToDelete?.filename.replace(/\.json$/i, '') }}</strong>
        </AlertDialogDescription>
        <div class="flex flex-col-reverse sm:flex-row sm:justify-end sm:space-x-2 mt-4">
          <DButton variant="outline" @click="showDeleteConfirm = false">{{ t('instances.cancel', 'Cancel') }}</DButton>
          <DButton variant="danger" @click="executeDelete" :disabled="isDeleting">
            <template v-if="isDeleting">
              <div class="w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin mr-2"></div>
            </template>
            {{ t('instances.delete', 'Delete') }}
          </DButton>
        </div>
      </div>
    </AlertDialog>

    <PresetResolveDialog
      v-if="resolvedData && presetToApply"
      :open="showResolveDialog"
      @update:open="showResolveDialog = $event"
      :instanceId="instanceId"
      :presetName="presetToApply"
      :assetType="categoryMeta.assetType"
      :resolvedData="resolvedData"
      @close="handleResolveDialogClose"
    />

    <PresetEditorDialog
      v-if="presetToEdit"
      v-model:open="showEditorDialog"
      :presetName="narrowedPresetName"
      :assetType="categoryMeta.assetType"
    />
  </DialogContent>
</template>
