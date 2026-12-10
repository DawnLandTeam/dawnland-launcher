<script setup lang="ts">
import { computed, ref } from 'vue';
import { onClickOutside } from '@vueuse/core';
import { useI18n } from 'vue-i18n';
import { AlertCircle, Loader2, Megaphone, RefreshCw, X } from '@lucide/vue';
import { announcementStore } from '../composables/useAnnouncementStore';
import DTooltip from './ui/DTooltip.vue';

const { t } = useI18n();

const announcements = computed(() => announcementStore.announcements.value);
const isLoading = computed(() => announcementStore.isLoading.value);
const error = computed(() => announcementStore.error.value);
const centerRef = ref<HTMLElement | null>(null);

onClickOutside(
  centerRef,
  () => {
    if (announcementStore.isCenterOpen.value) {
      announcementStore.closeCenter();
    }
  },
  {
    ignore: ['.announcement-toggle'],
  },
);

async function handleRefresh(): Promise<void> {
  if (isLoading.value) return;
  await announcementStore.fetchAnnouncements();
}
</script>

<template>
  <Transition
    enter-active-class="transition-all duration-300 ease-out"
    enter-from-class="opacity-0 -translate-y-4 scale-95"
    enter-to-class="opacity-100 translate-y-0 scale-100"
    leave-active-class="transition-all duration-200 ease-in"
    leave-from-class="opacity-100 translate-y-0 scale-100"
    leave-to-class="opacity-0 -translate-y-4 scale-95"
  >
    <div
      v-if="announcementStore.isCenterOpen.value"
      ref="centerRef"
      class="fixed right-4 top-10 z-[100] flex max-h-[60vh] w-80 flex-col rounded-2xl border border-black/10 bg-white/80 shadow-2xl backdrop-blur-xl dark:border-white/10 dark:bg-zinc-900/80"
    >
      <!-- Header -->
      <div class="flex shrink-0 items-center justify-between border-b border-black/10 p-4 dark:border-white/10">
        <div class="flex items-center gap-2">
          <Megaphone class="h-4 w-4 text-neutral-700 dark:text-neutral-200" />
          <h3 class="font-semibold text-neutral-800 dark:text-neutral-200">
            {{ t('announcements.title') }}
          </h3>
        </div>
        <div class="flex items-center gap-1">
          <DTooltip :content="t('announcements.refresh')" placement="bottom">
            <button
              type="button"
              :disabled="isLoading"
              :aria-label="t('announcements.refresh')"
              class="rounded-lg p-1.5 text-neutral-500 transition-colors hover:bg-black/10 hover:text-neutral-800 disabled:cursor-not-allowed disabled:opacity-50 dark:text-neutral-400 dark:hover:bg-white/10 dark:hover:text-neutral-200"
              @click="handleRefresh"
            >
              <RefreshCw class="h-4 w-4" :class="{ 'animate-spin': isLoading }" />
            </button>
          </DTooltip>
          <DTooltip :content="t('common.close')" placement="bottom">
            <button
              type="button"
              :aria-label="t('common.close')"
              class="rounded-lg p-1.5 text-neutral-500 transition-colors hover:bg-black/10 hover:text-neutral-800 dark:text-neutral-400 dark:hover:bg-white/10 dark:hover:text-neutral-200"
              @click="announcementStore.closeCenter()"
            >
              <X class="h-4 w-4" />
            </button>
          </DTooltip>
        </div>
      </div>

      <!-- Body -->
      <div class="custom-scrollbar flex-1 space-y-2.5 overflow-y-auto p-3">
        <!-- Inline warning if refresh failed while cached items exist -->
        <div
          v-if="error && announcements.length > 0"
          class="flex items-center gap-2 rounded-xl border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-300"
        >
          <AlertCircle class="h-4 w-4 shrink-0" />
          <span class="flex-1">{{ t('announcements.loadFailed') }}</span>
        </div>

        <!-- Initial loading state -->
        <div
          v-if="isLoading && announcements.length === 0"
          class="flex items-center justify-center py-8 text-neutral-500 dark:text-neutral-400"
        >
          <Loader2 class="h-5 w-5 animate-spin" />
        </div>

        <!-- Error state when no cached announcements -->
        <div
          v-else-if="error && announcements.length === 0"
          class="flex flex-col items-center gap-3 py-8 text-center text-sm text-neutral-600 dark:text-neutral-400"
        >
          <AlertCircle class="h-6 w-6 text-red-500" />
          <p>{{ t('announcements.loadFailed') }}</p>
          <button
            type="button"
            class="rounded-lg border border-black/10 bg-black/5 px-3 py-1.5 text-xs font-medium text-neutral-800 transition-colors hover:bg-black/10 dark:border-white/10 dark:bg-white/5 dark:text-neutral-200 dark:hover:bg-white/10"
            @click="handleRefresh"
          >
            {{ t('announcements.refresh') }}
          </button>
        </div>

        <!-- Empty state -->
        <div
          v-else-if="announcements.length === 0"
          class="py-8 text-center text-sm text-neutral-500 dark:text-neutral-400"
        >
          {{ t('announcements.empty') }}
        </div>

        <!-- Announcement items -->
        <template v-else>
          <div
            v-for="(item, index) in announcements"
            :key="`${index}-${item}`"
            class="relative rounded-xl border border-black/10 bg-black/5 p-3 text-sm leading-relaxed text-neutral-800 whitespace-pre-line break-words dark:border-white/10 dark:bg-white/5 dark:text-neutral-200"
          >
            <span
              v-if="announcementStore.isNewlyReadInSession(item)"
              class="absolute -top-1 -left-1 h-2.5 w-2.5 rounded-full border-2 border-white bg-red-500 dark:border-zinc-900"
              aria-hidden="true"
            ></span>
            <p>{{ item }}</p>
          </div>
        </template>
      </div>
    </div>
  </Transition>
</template>
