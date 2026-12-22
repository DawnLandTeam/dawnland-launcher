<script setup lang="ts">
import { ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { invoke } from '@tauri-apps/api/core';
import { Languages, Loader2 } from '@lucide/vue';
import { DialogContent, DialogDescription, DialogTitle } from '../ui/dialog';
import DButton from '../ui/DButton.vue';
import DInput from '../ui/DInput.vue';
import { toast } from '../../composables/useToast';
import { getErrorMessage } from '../../utils/error';
import type { AssetCategory, TranslationLookupResult } from '../../types/resourceNaming';

export interface TranslationEditTarget {
  category: AssetCategory;
  instanceId: string;
  relPath: string;
  filename: string;
  source?: string | null;
  projectId?: string | null;
  slug?: string | null;
  rawName?: string | null;
  currentZhName?: string | null;
}

const props = defineProps<{
  open: boolean;
  target: TranslationEditTarget | null;
}>();

const emit = defineEmits<{
  (e: 'update:open', value: boolean): void;
  (e: 'saved', result: TranslationLookupResult): void;
}>();

const { t } = useI18n();

const zhInput = ref('');
const isSaving = ref(false);

watch(
  () => [props.open, props.target] as const,
  ([isOpen, targetVal]) => {
    if (isOpen && targetVal) {
      zhInput.value = targetVal.currentZhName || '';
    }
  },
);

async function handleSave() {
  if (!props.target || isSaving.value) return;
  const trimmed = zhInput.value.trim();
  if (!trimmed) {
    toast.error(t('instances.resourceNaming.zhNameRequired'));
    return;
  }

  isSaving.value = true;
  try {
    const result = await invoke<TranslationLookupResult>('set_custom_resource_translation', {
      category: props.target.category,
      source: props.target.source ?? null,
      projectId: props.target.projectId ?? null,
      slug: props.target.slug ?? null,
      rawName: props.target.rawName ?? props.target.filename,
      zhName: trimmed,
      instanceId: props.target.instanceId,
      relPath: props.target.relPath,
    });
    toast.success(t('instances.resourceNaming.customZhSaved'));
    emit('saved', result);
    emit('update:open', false);
  } catch (err) {
    toast.error(getErrorMessage(err));
  } finally {
    isSaving.value = false;
  }
}
</script>

<template>
  <DialogContent :open="open" @update:open="emit('update:open', $event)" class="max-w-md">
    <div class="space-y-4">
      <div>
        <DialogTitle class="flex items-center gap-2 text-base font-semibold">
          <Languages class="w-4 h-4 text-primary" />
          {{ t('instances.resourceNaming.editTranslationTitle') }}
        </DialogTitle>
        <DialogDescription class="text-xs text-muted-foreground mt-1 break-all">
          {{ target?.rawName || target?.filename }}
        </DialogDescription>
      </div>

      <div class="space-y-2">
        <label for="translation-edit-zh-input" class="text-xs font-medium text-foreground block">
          {{ t('instances.resourceNaming.customZhLabel') }}
        </label>
        <DInput
          id="translation-edit-zh-input"
          v-model="zhInput"
          :placeholder="t('instances.resourceNaming.customZhPlaceholder')"
          @keydown.enter="handleSave"
        />
        <p class="text-[11px] text-muted-foreground">
          {{ t('instances.resourceNaming.customZhHint') }}
        </p>
      </div>

      <div class="flex justify-end gap-2 pt-2">
        <DButton variant="outline" size="sm" @click="emit('update:open', false)" :disabled="isSaving">
          {{ t('common.cancel') }}
        </DButton>
        <DButton variant="primary" size="sm" :disabled="!zhInput.trim() || isSaving" @click="handleSave">
          <Loader2 v-if="isSaving" class="w-3.5 h-3.5 mr-1.5 animate-spin" />
          {{ t('common.save') }}
        </DButton>
      </div>
    </div>
  </DialogContent>
</template>
