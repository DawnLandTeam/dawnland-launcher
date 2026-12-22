<script setup lang="ts">
import { Image as ImageIcon } from '@lucide/vue';
import { useI18n } from 'vue-i18n';
import ScreenshotGallery from '../screenshots/ScreenshotGallery.vue';

defineProps<{
  instanceId: string;
}>();

const { t } = useI18n();
</script>

<template>
  <div class="flex-1 h-full w-full flex flex-col min-h-0 bg-white/40 dark:bg-zinc-900/40">
    <div class="px-6 py-4 border-b border-neutral-200/50 dark:border-zinc-800/50 flex-shrink-0 flex items-center justify-between">
      <h3 class="text-lg font-semibold flex items-center gap-2">
        <ImageIcon class="w-5 h-5 text-primary" />
        {{ t('instances.screenshots') }}
      </h3>
    </div>

    <div class="flex-1 min-h-0 flex flex-col p-6">
      <ScreenshotGallery :instance-id="instanceId" />
    </div>
  </div>
</template>
