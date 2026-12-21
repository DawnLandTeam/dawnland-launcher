<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import { convertFileSrc } from '@tauri-apps/api/core';
import { useI18n } from 'vue-i18n';
import {
  ChevronLeft,
  ChevronRight,
  Copy,
  Download,
  FolderOpen,
  Image as ImageIcon,
  Loader2,
  Pencil,
  RotateCcw,
  Star,
  Trash2,
  X,
  ZoomIn,
  ZoomOut,
} from '@lucide/vue';
import type { ScreenshotItem } from '../../types/screenshot';
import InstanceIcon from '../InstanceIcon.vue';
import DButton from '../ui/DButton.vue';
import DTooltip from '../ui/DTooltip.vue';

const props = defineProps<{
  open: boolean;
  item: ScreenshotItem | null;
  currentIndex: number;
  totalCount: number;
  instanceName?: string;
  instanceIconPath?: string | null;
  showInstanceBadge: boolean;
  settingBackground?: boolean;
  suspendHotkeys?: boolean;
}>();

const emit = defineEmits<{
  close: [];
  prev: [];
  next: [];
  'toggle-favorite': [item: ScreenshotItem];
  copy: [item: ScreenshotItem];
  'set-background': [item: ScreenshotItem];
  rename: [item: ScreenshotItem];
  export: [item: ScreenshotItem];
  reveal: [item: ScreenshotItem];
  delete: [item: ScreenshotItem];
}>();

const { t } = useI18n();
const zoom = ref(1);
const panX = ref(0);
const panY = ref(0);
const isPanning = ref(false);
const panStart = ref({ x: 0, y: 0, originX: 0, originY: 0 });
const imageFailed = ref(false);

const MIN_ZOOM = 0.5;
const MAX_ZOOM = 4;

const imageSrc = computed(() => {
  if (!props.item) return '';
  return typeof convertFileSrc === 'function'
    ? convertFileSrc(props.item.filePath)
    : props.item.filePath;
});

function resetView() {
  zoom.value = 1;
  panX.value = 0;
  panY.value = 0;
  isPanning.value = false;
}

watch(
  () => [props.open, props.item?.id],
  () => {
    resetView();
    imageFailed.value = false;
  },
);

function zoomIn() {
  zoom.value = Math.min(MAX_ZOOM, Number((zoom.value + 0.25).toFixed(2)));
}

function zoomOut() {
  const next = Math.max(MIN_ZOOM, Number((zoom.value - 0.25).toFixed(2)));
  zoom.value = next;
  if (next <= 1) {
    panX.value = 0;
    panY.value = 0;
  }
}

function handleWheel(event: WheelEvent) {
  if (!props.open || props.suspendHotkeys) return;
  event.preventDefault();
  if (event.deltaY < 0) {
    zoomIn();
  } else {
    zoomOut();
  }
}

function handlePointerDown(event: PointerEvent) {
  if (zoom.value <= 1) return;
  isPanning.value = true;
  panStart.value = {
    x: event.clientX,
    y: event.clientY,
    originX: panX.value,
    originY: panY.value,
  };
  (event.currentTarget as HTMLElement | null)?.setPointerCapture?.(event.pointerId);
}

function handlePointerMove(event: PointerEvent) {
  if (!isPanning.value) return;
  panX.value = panStart.value.originX + (event.clientX - panStart.value.x);
  panY.value = panStart.value.originY + (event.clientY - panStart.value.y);
}

function handlePointerUp(event: PointerEvent) {
  if (!isPanning.value) return;
  isPanning.value = false;
  (event.currentTarget as HTMLElement | null)?.releasePointerCapture?.(event.pointerId);
}

function handleKeyDown(event: KeyboardEvent) {
  if (!props.open || props.suspendHotkeys) return;
  if (event.key === 'Escape') {
    event.preventDefault();
    emit('close');
  } else if (event.key === 'ArrowLeft') {
    event.preventDefault();
    if (props.currentIndex > 0) emit('prev');
  } else if (event.key === 'ArrowRight') {
    event.preventDefault();
    if (props.currentIndex < props.totalCount - 1) emit('next');
  } else if (event.key === '+' || event.key === '=') {
    event.preventDefault();
    zoomIn();
  } else if (event.key === '-') {
    event.preventDefault();
    zoomOut();
  } else if (event.key === '0') {
    event.preventDefault();
    resetView();
  }
}

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) {
      window.addEventListener('keydown', handleKeyDown);
    } else {
      window.removeEventListener('keydown', handleKeyDown);
    }
  },
  { immediate: true },
);

onUnmounted(() => {
  window.removeEventListener('keydown', handleKeyDown);
});

const formattedSize = computed(() => {
  const bytes = props.item?.size ?? 0;
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
});

const formattedTime = computed(() => {
  if (!props.item) return '';
  const date = new Date(props.item.takenAt || props.item.modifiedAt);
  if (Number.isNaN(date.getTime())) return '';
  return date.toLocaleString();
});

const resolutionText = computed(() => {
  if (props.item?.width && props.item?.height) {
    return `${props.item.width} × ${props.item.height}`;
  }
  return t('common.unknown');
});

const imageTransformStyle = computed(() => ({
  transform: `translate(${panX.value}px, ${panY.value}px) scale(${zoom.value})`,
}));
</script>

<template>
  <Teleport to="body">
    <dialog
      v-if="open && item"
      open
      data-testid="screenshot-lightbox"
      aria-modal="true"
      class="fixed inset-0 z-50 m-0 h-full w-full max-h-none max-w-none border-0 p-0 flex flex-col bg-black/90 text-white backdrop-blur-md select-none"
      @wheel="handleWheel"
    >
      <!-- Top Bar: Title, Instance Badge, Zoom & Close -->
      <div class="flex items-center justify-between gap-4 border-b border-white/10 px-5 py-3 bg-black/40">
        <div class="flex min-w-0 items-center gap-3">
          <div
            v-if="showInstanceBadge"
            class="flex shrink-0 items-center gap-1.5 rounded-md bg-white/10 px-2.5 py-1 text-xs font-medium"
          >
            <InstanceIcon
              :icon-path="instanceIconPath"
              :alt="instanceName || item.instanceId"
              class="h-4 w-4 rounded-sm"
            />
            <span class="max-w-36 truncate">{{ instanceName || item.instanceId }}</span>
          </div>
          <span class="truncate text-sm font-medium" :title="item.filename">
            {{ item.filename }}
          </span>
          <span class="shrink-0 rounded bg-white/10 px-2 py-0.5 text-xs text-zinc-300">
            {{ currentIndex + 1 }} / {{ totalCount }}
          </span>
        </div>

        <div class="flex shrink-0 items-center gap-1.5">
          <DTooltip :content="t('screenshots.lightbox.zoomOut')" placement="bottom">
            <DButton
              variant="ghost"
              size="icon"
              class="h-8 w-8 text-zinc-200 hover:bg-white/15 hover:text-white"
              :disabled="zoom <= MIN_ZOOM"
              :aria-label="t('screenshots.lightbox.zoomOut')"
              @click="zoomOut"
            >
              <ZoomOut class="h-4 w-4" />
            </DButton>
          </DTooltip>
          <span class="w-12 text-center text-xs font-mono text-zinc-300">
            {{ Math.round(zoom * 100) }}%
          </span>
          <DTooltip :content="t('screenshots.lightbox.zoomIn')" placement="bottom">
            <DButton
              variant="ghost"
              size="icon"
              class="h-8 w-8 text-zinc-200 hover:bg-white/15 hover:text-white"
              :disabled="zoom >= MAX_ZOOM"
              :aria-label="t('screenshots.lightbox.zoomIn')"
              @click="zoomIn"
            >
              <ZoomIn class="h-4 w-4" />
            </DButton>
          </DTooltip>
          <DTooltip :content="t('screenshots.lightbox.resetZoom')" placement="bottom">
            <DButton
              variant="ghost"
              size="icon"
              class="h-8 w-8 text-zinc-200 hover:bg-white/15 hover:text-white"
              :disabled="zoom === 1 && panX === 0 && panY === 0"
              :aria-label="t('screenshots.lightbox.resetZoom')"
              @click="resetView"
            >
              <RotateCcw class="h-4 w-4" />
            </DButton>
          </DTooltip>
          <div class="mx-1 h-4 w-px bg-white/15" />
          <DTooltip :content="t('common.close')" placement="bottom">
            <DButton
              variant="ghost"
              size="icon"
              data-testid="lightbox-close-btn"
              class="h-8 w-8 text-zinc-200 hover:bg-white/15 hover:text-white"
              :aria-label="t('common.close')"
              @click="emit('close')"
            >
              <X class="h-5 w-5" />
            </DButton>
          </DTooltip>
        </div>
      </div>

      <!-- Center Viewport with Left/Right Navigation -->
      <div
        class="relative flex flex-1 min-h-0 items-center justify-center overflow-hidden p-6"
        :class="zoom > 1 ? (isPanning ? 'cursor-grabbing' : 'cursor-grab') : 'cursor-default'"
        @click.self="emit('close')"
        @keydown.esc="emit('close')"
        @pointerdown="handlePointerDown"
        @pointermove="handlePointerMove"
        @pointerup="handlePointerUp"
        @pointercancel="handlePointerUp"
      >
        <button
          v-if="currentIndex > 0"
          type="button"
          data-testid="lightbox-prev-btn"
          :aria-label="t('screenshots.lightbox.prev')"
          class="absolute left-4 top-1/2 z-20 -translate-y-1/2 flex h-11 w-11 items-center justify-center rounded-full bg-black/55 text-white/90 backdrop-blur-md transition-all hover:bg-black/80 hover:scale-105"
          @click.stop="emit('prev')"
        >
          <ChevronLeft class="h-6 w-6" />
        </button>

        <img
          v-if="!imageFailed"
          :src="imageSrc"
          :alt="item.filename"
          draggable="false"
          :style="imageTransformStyle"
          class="max-h-full max-w-full object-contain rounded shadow-2xl transition-transform duration-100"
          @error="imageFailed = true"
        />
        <div v-else class="text-sm text-zinc-400">
          {{ t('screenshots.imageUnavailable') }}
        </div>

        <button
          v-if="currentIndex < totalCount - 1"
          type="button"
          data-testid="lightbox-next-btn"
          :aria-label="t('screenshots.lightbox.next')"
          class="absolute right-4 top-1/2 z-20 -translate-y-1/2 flex h-11 w-11 items-center justify-center rounded-full bg-black/55 text-white/90 backdrop-blur-md transition-all hover:bg-black/80 hover:scale-105"
          @click.stop="emit('next')"
        >
          <ChevronRight class="h-6 w-6" />
        </button>
      </div>

      <!-- Bottom Bar: Metadata & Actions -->
      <div class="flex flex-wrap items-center justify-between gap-3 border-t border-white/10 bg-black/50 px-5 py-3">
        <div class="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-zinc-300">
          <span>
            <span class="text-zinc-500">{{ t('screenshots.meta.resolution') }}:</span>
            <span class="ml-1 font-mono">{{ resolutionText }}</span>
          </span>
          <span>
            <span class="text-zinc-500">{{ t('screenshots.meta.size') }}:</span>
            <span class="ml-1 font-mono">{{ formattedSize }}</span>
          </span>
          <span>
            <span class="text-zinc-500">{{ t('screenshots.meta.takenAt') }}:</span>
            <span class="ml-1">{{ formattedTime }}</span>
          </span>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <DButton
            variant="ghost"
            size="sm"
            data-testid="lightbox-favorite-btn"
            :class="[
              'border border-white/15 bg-white/5 hover:bg-white/15 text-white',
              item.isFavorite ? 'border-amber-400/50 bg-amber-500/20 text-amber-300' : '',
            ].join(' ')"
            @click="emit('toggle-favorite', item)"
          >
            <Star class="mr-1.5 h-3.5 w-3.5" :class="{ 'fill-current': item.isFavorite }" />
            {{ item.isFavorite ? t('screenshots.unfavorite') : t('screenshots.favorite') }}
          </DButton>

          <DButton
            variant="ghost"
            size="sm"
            data-testid="lightbox-copy-btn"
            class="border border-white/15 bg-white/5 hover:bg-white/15 text-white"
            @click="emit('copy', item)"
          >
            <Copy class="mr-1.5 h-3.5 w-3.5" />
            {{ t('screenshots.copyToClipboard') }}
          </DButton>

          <DButton
            variant="ghost"
            size="sm"
            data-testid="lightbox-background-btn"
            :disabled="settingBackground"
            class="border border-white/15 bg-white/5 hover:bg-white/15 text-white"
            @click="emit('set-background', item)"
          >
            <Loader2 v-if="settingBackground" class="mr-1.5 h-3.5 w-3.5 animate-spin" />
            <ImageIcon v-else class="mr-1.5 h-3.5 w-3.5" />
            {{ t('screenshots.setAsBackground') }}
          </DButton>

          <DButton
            variant="ghost"
            size="sm"
            data-testid="lightbox-rename-btn"
            class="border border-white/15 bg-white/5 hover:bg-white/15 text-white"
            @click="emit('rename', item)"
          >
            <Pencil class="mr-1.5 h-3.5 w-3.5" />
            {{ t('screenshots.rename') }}
          </DButton>

          <DButton
            variant="ghost"
            size="sm"
            data-testid="lightbox-export-btn"
            class="border border-white/15 bg-white/5 hover:bg-white/15 text-white"
            @click="emit('export', item)"
          >
            <Download class="mr-1.5 h-3.5 w-3.5" />
            {{ t('screenshots.exportSingle') }}
          </DButton>

          <DButton
            variant="ghost"
            size="sm"
            data-testid="lightbox-reveal-btn"
            class="border border-white/15 bg-white/5 hover:bg-white/15 text-white"
            @click="emit('reveal', item)"
          >
            <FolderOpen class="mr-1.5 h-3.5 w-3.5" />
            {{ t('screenshots.revealInFolder') }}
          </DButton>

          <DButton
            variant="danger"
            size="sm"
            data-testid="lightbox-delete-btn"
            @click="emit('delete', item)"
          >
            <Trash2 class="mr-1.5 h-3.5 w-3.5" />
            {{ t('screenshots.moveToTrash') }}
          </DButton>
        </div>
      </div>
    </dialog>
  </Teleport>
</template>
