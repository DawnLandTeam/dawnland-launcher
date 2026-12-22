<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { Loader2, Pencil } from '@lucide/vue';
import { Dialog, DialogDescription, DialogTitle } from '../ui/dialog';
import DInput from '../ui/DInput.vue';
import DButton from '../ui/DButton.vue';
import type { ScreenshotItem } from '../../types/screenshot';

const props = defineProps<{
  open: boolean;
  item: ScreenshotItem | null;
  submitting?: boolean;
  serverError?: string | null;
}>();

const emit = defineEmits<{
  'update:open': [value: boolean];
  submit: [newStem: string];
}>();

const { t } = useI18n();
const stemInput = ref('');
const validationError = ref<string | null>(null);
const formRef = ref<HTMLFormElement | null>(null);

const fileParts = computed(() => {
  const filename = props.item?.filename ?? '';
  const lastDot = filename.lastIndexOf('.');
  if (lastDot <= 0) {
    return { stem: filename, ext: '' };
  }
  return {
    stem: filename.slice(0, lastDot),
    ext: filename.slice(lastDot),
  };
});

const displayedError = computed(() => validationError.value || props.serverError || null);

watch(
  () => props.open,
  async (isOpen) => {
    if (isOpen && props.item) {
      stemInput.value = fileParts.value.stem;
      validationError.value = null;
      await nextTick();
      const inputEl = formRef.value?.querySelector('input');
      if (inputEl) {
        inputEl.focus();
        inputEl.select();
      }
    }
  },
  { immediate: true },
);

function handleOpenChange(val: boolean) {
  if (!val && props.submitting) return;
  emit('update:open', val);
}

function handleInput(val: string) {
  stemInput.value = val;
  if (validationError.value) {
    validationError.value = null;
  }
}

function handleSubmit() {
  if (props.submitting || !props.item) return;

  const trimmed = stemInput.value.trim();
  if (!trimmed) {
    validationError.value = t('screenshots.renameDialog.emptyError');
    return;
  }

  if (/[\\/:*?"<>|]/.test(trimmed)) {
    validationError.value = t('screenshots.renameDialog.invalidCharsError');
    return;
  }

  if (trimmed === fileParts.value.stem) {
    emit('update:open', false);
    return;
  }

  emit('submit', trimmed);
}
</script>

<template>
  <Dialog :open="open" class="max-w-md" @update:open="handleOpenChange">
    <form ref="formRef" class="space-y-4" @submit.prevent="handleSubmit">
      <div class="space-y-1.5 pr-6">
        <DialogTitle class="flex items-center gap-2">
          <Pencil class="h-4 w-4 text-emerald-500" />
          {{ t('screenshots.renameDialog.title') }}
        </DialogTitle>
        <DialogDescription>
          {{ t('screenshots.renameDialog.description') }}
        </DialogDescription>
      </div>

      <div class="space-y-2">
        <div class="flex items-center gap-2">
          <DInput
            :model-value="stemInput"
            :disabled="submitting"
            :placeholder="t('screenshots.renameDialog.placeholder')"
            class="flex-1"
            @update:model-value="handleInput"
          />
          <span
            v-if="fileParts.ext"
            class="inline-flex h-10 items-center rounded-md border border-neutral-300 dark:border-zinc-700 bg-neutral-100 dark:bg-zinc-800 px-3 text-sm font-mono text-muted-foreground select-none"
          >
            {{ fileParts.ext }}
          </span>
        </div>

        <p v-if="displayedError" class="text-xs text-red-500 dark:text-red-400">
          {{ displayedError }}
        </p>
      </div>

      <div class="flex justify-end gap-2 pt-2">
        <DButton
          type="button"
          variant="outline"
          :disabled="submitting"
          @click="handleOpenChange(false)"
        >
          {{ t('common.cancel') }}
        </DButton>
        <DButton type="submit" variant="primary" :disabled="submitting">
          <Loader2 v-if="submitting" class="mr-2 h-4 w-4 animate-spin" />
          {{ t('common.confirm') }}
        </DButton>
      </div>
    </form>
  </Dialog>
</template>
