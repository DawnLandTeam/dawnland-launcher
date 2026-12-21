<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { convertFileSrc } from '@tauri-apps/api/core';
import { useI18n } from 'vue-i18n';
import { Check, Copy, FolderOpen, Star, Trash2 } from '@lucide/vue';
import type { ScreenshotItem } from '../../types/screenshot';
import InstanceIcon from '../InstanceIcon.vue';
import DTooltip from '../ui/DTooltip.vue';

const props = defineProps<{
  item: ScreenshotItem;
  instanceName?: string;
  instanceIconPath?: string | null;
  showInstanceBadge: boolean;
  selectionMode: boolean;
  selected: boolean;
  thumbnailPath: string | null;
}>();

const emit = defineEmits<{
  open: [item: ScreenshotItem];
  'toggle-select': [item: ScreenshotItem];
  'toggle-favorite': [item: ScreenshotItem];
  copy: [item: ScreenshotItem];
  reveal: [item: ScreenshotItem];
  delete: [item: ScreenshotItem];
  'request-thumbnail': [item: ScreenshotItem];
}>();

const { t } = useI18n();
const cardRef = ref<HTMLElement | null>(null);
const thumbFailed = ref(false);
const fullFailed = ref(false);
let observer: IntersectionObserver | null = null;
let requestedThumb = false;

function toAssetUrl(path: string): string {
  return typeof convertFileSrc === 'function' ? convertFileSrc(path) : path;
}

const resolvedSrc = computed(() => {
  if (props.thumbnailPath && !thumbFailed.value) {
    return toAssetUrl(props.thumbnailPath);
  }
  if (!fullFailed.value) {
    return toAssetUrl(props.item.filePath);
  }
  return '';
});

watch(
  () => [props.item.id, props.thumbnailPath, props.item.modifiedAt, props.item.size],
  () => {
    thumbFailed.value = false;
    fullFailed.value = false;
  },
);

function maybeRequestThumb() {
  if (!requestedThumb && !props.thumbnailPath) {
    requestedThumb = true;
    emit('request-thumbnail', props.item);
  }
}

onMounted(() => {
  if (props.thumbnailPath) {
    return;
  }
  if (typeof IntersectionObserver !== 'undefined' && cardRef.value) {
    observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          maybeRequestThumb();
          observer?.disconnect();
          observer = null;
        }
      },
      { rootMargin: '200px' },
    );
    observer.observe(cardRef.value);
  } else {
    maybeRequestThumb();
  }
});

onUnmounted(() => {
  observer?.disconnect();
  observer = null;
});

function handleImageError() {
  if (props.thumbnailPath && !thumbFailed.value) {
    thumbFailed.value = true;
    return;
  }
  fullFailed.value = true;
}

function handleCardClick() {
  if (props.selectionMode) {
    emit('toggle-select', props.item);
    return;
  }
  emit('open', props.item);
}

const formattedDate = computed(() => {
  const date = new Date(props.item.takenAt || props.item.modifiedAt);
  if (Number.isNaN(date.getTime())) return '';
  return date.toLocaleString(undefined, {
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
  });
});

const resolutionLabel = computed(() => {
  if (props.item.width && props.item.height) {
    return `${props.item.width} × ${props.item.height}`;
  }
  return '';
});
</script>

<template>
  <div
    ref="cardRef"
    class="group relative flex flex-col overflow-hidden rounded-xl border bg-white/80 dark:bg-zinc-900/80 backdrop-blur-sm shadow-sm transition-all duration-200 hover:shadow-md select-none"
    :class="[
      selected
        ? 'border-emerald-500 ring-2 ring-emerald-500/40'
        : 'border-neutral-200/70 dark:border-zinc-800/80 hover:border-emerald-500/50',
    ]"
  >
    <!-- Thumbnail Preview Area -->
    <div class="relative aspect-video w-full overflow-hidden bg-neutral-200/70 dark:bg-zinc-800/80">
      <button
        type="button"
        data-testid="screenshot-card"
        :aria-label="item.filename"
        class="block h-full w-full text-left cursor-pointer focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-emerald-500"
        @click="handleCardClick"
      >
        <img
          v-if="resolvedSrc"
          :src="resolvedSrc"
          :alt="item.filename"
          loading="lazy"
          draggable="false"
          class="h-full w-full object-cover transition-transform duration-300 group-hover:scale-[1.03]"
          @error="handleImageError"
        />
        <span
          v-else
          class="flex h-full w-full items-center justify-center text-xs text-muted-foreground"
        >
          {{ t('screenshots.imageUnavailable') }}
        </span>

        <!-- Subtle gradient scrim for legible overlay controls -->
        <span
          class="pointer-events-none absolute inset-0 bg-gradient-to-t from-black/55 via-transparent to-black/30 opacity-0 transition-opacity duration-200 group-hover:opacity-100"
        />
      </button>

      <!-- Top-left selection checkbox -->
      <button
        type="button"
        data-testid="screenshot-select-btn"
        :aria-label="selected ? t('common.deselectAll') : t('screenshots.selectItem')"
        class="absolute left-2 top-2 z-10 flex h-6 w-6 items-center justify-center rounded-md border transition-all"
        :class="[
          selected
            ? 'border-emerald-400 bg-emerald-500 text-white opacity-100 shadow-sm'
            : selectionMode
              ? 'border-white/70 bg-black/45 text-transparent opacity-100 hover:border-emerald-400'
              : 'border-white/70 bg-black/45 text-transparent opacity-0 group-hover:opacity-100 hover:border-emerald-400',
        ]"
        @click.stop="emit('toggle-select', item)"
      >
        <Check class="h-3.5 w-3.5" />
      </button>

      <!-- Top-right favorite star button -->
      <DTooltip
        :content="item.isFavorite ? t('screenshots.unfavorite') : t('screenshots.favorite')"
        placement="top"
      >
        <button
          type="button"
          data-testid="screenshot-favorite-btn"
          :aria-label="item.isFavorite ? t('screenshots.unfavorite') : t('screenshots.favorite')"
          class="absolute right-2 top-2 z-10 flex h-7 w-7 items-center justify-center rounded-full backdrop-blur-md transition-all"
          :class="[
            item.isFavorite
              ? 'bg-amber-500/90 text-white opacity-100 shadow-sm hover:bg-amber-500'
              : 'bg-black/45 text-white/85 opacity-0 group-hover:opacity-100 hover:bg-black/65 hover:text-amber-300',
          ]"
          @click.stop="emit('toggle-favorite', item)"
        >
          <Star class="h-3.5 w-3.5" :class="{ 'fill-current': item.isFavorite }" />
        </button>
      </DTooltip>

      <!-- Bottom-left instance badge (Global mode) -->
      <div
        v-if="showInstanceBadge"
        data-testid="screenshot-instance-badge"
        class="absolute bottom-2 left-2 z-10 flex max-w-[68%] items-center gap-1.5 rounded-md bg-black/65 px-2 py-0.5 text-[11px] font-medium text-white backdrop-blur-md shadow-sm"
        :title="instanceName || item.instanceId"
      >
        <InstanceIcon
          :icon-path="instanceIconPath"
          :alt="instanceName || item.instanceId"
          class="h-3.5 w-3.5 shrink-0 rounded-sm"
        />
        <span class="truncate">{{ instanceName || item.instanceId }}</span>
      </div>

      <!-- Bottom-right quick action buttons on hover -->
      <div
        v-if="!selectionMode"
        class="absolute bottom-2 right-2 z-10 flex items-center gap-1 opacity-0 transition-opacity duration-200 group-hover:opacity-100"
      >
        <DTooltip :content="t('screenshots.copyToClipboard')" placement="top">
          <button
            type="button"
            data-testid="screenshot-copy-btn"
            :aria-label="t('screenshots.copyToClipboard')"
            class="flex h-7 w-7 items-center justify-center rounded-md bg-black/60 text-white backdrop-blur-md transition-colors hover:bg-emerald-600"
            @click.stop="emit('copy', item)"
          >
            <Copy class="h-3.5 w-3.5" />
          </button>
        </DTooltip>
        <DTooltip :content="t('screenshots.revealInFolder')" placement="top">
          <button
            type="button"
            data-testid="screenshot-reveal-btn"
            :aria-label="t('screenshots.revealInFolder')"
            class="flex h-7 w-7 items-center justify-center rounded-md bg-black/60 text-white backdrop-blur-md transition-colors hover:bg-emerald-600"
            @click.stop="emit('reveal', item)"
          >
            <FolderOpen class="h-3.5 w-3.5" />
          </button>
        </DTooltip>
        <DTooltip :content="t('screenshots.moveToTrash')" placement="top">
          <button
            type="button"
            data-testid="screenshot-delete-btn"
            :aria-label="t('screenshots.moveToTrash')"
            class="flex h-7 w-7 items-center justify-center rounded-md bg-black/60 text-white backdrop-blur-md transition-colors hover:bg-red-600"
            @click.stop="emit('delete', item)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </DTooltip>
      </div>
    </div>

    <!-- Card Metadata Footer -->
    <div class="flex flex-col gap-0.5 px-3 py-2">
      <div class="truncate text-xs font-medium text-foreground" :title="item.filename">
        {{ item.filename }}
      </div>
      <div class="flex items-center justify-between gap-2 text-[11px] text-muted-foreground">
        <span class="truncate">{{ formattedDate }}</span>
        <span v-if="resolutionLabel" class="shrink-0 font-mono text-[10px]">
          {{ resolutionLabel }}
        </span>
      </div>
    </div>
  </div>
</template>
