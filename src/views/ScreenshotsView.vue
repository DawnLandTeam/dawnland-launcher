<script setup lang="ts">
import { Image as ImageIcon } from '@lucide/vue';
import { useI18n } from 'vue-i18n';
import ScreenshotGallery from '../components/screenshots/ScreenshotGallery.vue';

const { t } = useI18n();
</script>

<template>
  <div class="flex h-full flex-col p-6 gap-4 overflow-hidden">
    <div class="flex items-center justify-between gap-4 shrink-0">
      <div class="flex items-center gap-3">
        <div class="flex h-10 w-10 items-center justify-center rounded-xl bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 border border-emerald-500/20">
          <ImageIcon class="h-5 w-5" />
        </div>
        <div>
          <h1 class="text-xl font-bold tracking-tight text-foreground">
            {{ t('screenshots.pageTitle') }}
          </h1>
          <p class="text-xs text-muted-foreground">
            {{ t('screenshots.pageSubtitle') }}
          </p>
        </div>
      </div>
    </div>

    <div class="flex-1 min-h-0 flex flex-col rounded-xl bg-white/60 dark:bg-zinc-900/60 backdrop-blur-md border border-neutral-200/50 dark:border-zinc-800/50 shadow-sm p-5">
      <ScreenshotGallery />
    </div>
  </div>
</template>
