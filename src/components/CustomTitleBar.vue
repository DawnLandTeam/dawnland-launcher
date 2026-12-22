<script setup lang="ts">
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Minus, X, Bell, Megaphone } from "@lucide/vue";
import { useI18n } from "vue-i18n";
import { notificationStore } from "../composables/useNotificationStore";
import { announcementStore } from "../composables/useAnnouncementStore";
import { createLogger } from "../utils/logger";
import DTooltip from "./ui/DTooltip.vue";

const logger = createLogger("CustomTitleBar");
const { t } = useI18n();

const appWindow = getCurrentWindow();

function handleToggleAnnouncements(): void {
  notificationStore.closeCenter();
  announcementStore.toggleCenter();
}

function handleToggleNotifications(): void {
  announcementStore.closeCenter();
  notificationStore.toggleCenter();
}

async function minimize(): Promise<void> {
  await appWindow.minimize();
}

async function toggleMaximize(): Promise<void> {
  await appWindow.toggleMaximize();
}

async function close(): Promise<void> {
  await appWindow.close();
}

let isMouseDown = false;

function onMouseDown(e: MouseEvent) {
  if (e.button === 0) {
    isMouseDown = true;
  }
}

function onMouseUp() {
  isMouseDown = false;
}

function onMouseLeave() {
  isMouseDown = false;
}

async function onMouseMove(): Promise<void> {
  if (isMouseDown) {
    isMouseDown = false; // Prevent multiple calls
    try {
      await appWindow.startDragging();
    } catch (error) {
      logger.error("Drag error:", error);
    }
  }
}
</script>

<template>
  <header
    class="region-drag relative z-[99999] flex h-8 shrink-0 select-none items-center justify-between px-3 w-full bg-white/10 dark:bg-black/20 backdrop-blur-md border-b border-white/20 dark:border-white/10 transition-colors"
    @mousedown="onMouseDown"
    @mouseup="onMouseUp"
    @mouseleave="onMouseLeave"
    @mousemove="onMouseMove"
    @dblclick="toggleMaximize"
  >
    <!-- Left: App title - prevent events to allow drag on parent -->
    <div
      class="text-xs font-medium pointer-events-none select-none text-neutral-800 dark:text-zinc-300"
    >
      Dawnland Launcher
    </div>

    <!-- Right: Window controls - enable pointer events for button clicks and prevent drag -->
    <div class="region-no-drag flex items-center pointer-events-auto" @mousedown.stop @dblclick.stop>
      <DTooltip
        :content="t('titlebar.announcements')"
        placement="bottom"
        :delay="50"
        :disabled="announcementStore.isCenterOpen.value"
      >
        <button
          type="button"
          class="announcement-toggle group relative inline-flex h-8 w-10 cursor-pointer items-center justify-center transition-colors duration-150 text-neutral-800 hover:bg-black/20 hover:text-black active:bg-black/30 dark:text-zinc-300 dark:hover:bg-white/20 dark:hover:text-white dark:active:bg-white/30 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-black/30 dark:focus-visible:ring-white/40"
          :class="announcementStore.isCenterOpen.value ? 'bg-black/15 text-black dark:bg-white/15 dark:text-white' : ''"
          :aria-label="t('titlebar.announcements')"
          @click="handleToggleAnnouncements"
        >
          <Megaphone :size="14" class="transition-transform duration-100 group-active:scale-90" />
          <span
            v-if="announcementStore.hasUnread.value"
            class="absolute top-2 right-2.5 flex h-1.5 w-1.5"
          >
            <span class="animate-ping absolute inline-flex h-full w-full rounded-full bg-red-400 opacity-75"></span>
            <span class="relative inline-flex rounded-full h-1.5 w-1.5 bg-red-500"></span>
          </span>
        </button>
      </DTooltip>
      <DTooltip
        :content="t('titlebar.notifications')"
        placement="bottom"
        :delay="50"
        :disabled="notificationStore.isCenterOpen.value"
      >
        <button
          type="button"
          class="notification-toggle group relative inline-flex h-8 w-10 cursor-pointer items-center justify-center transition-colors duration-150 text-neutral-800 hover:bg-black/20 hover:text-black active:bg-black/30 dark:text-zinc-300 dark:hover:bg-white/20 dark:hover:text-white dark:active:bg-white/30 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-black/30 dark:focus-visible:ring-white/40"
          :class="notificationStore.isCenterOpen.value ? 'bg-black/15 text-black dark:bg-white/15 dark:text-white' : ''"
          :aria-label="t('titlebar.notifications')"
          @click="handleToggleNotifications"
        >
          <Bell :size="14" class="transition-transform duration-100 group-active:scale-90" />
          <span 
            v-if="notificationStore.unreadCount.value > 0" 
            class="absolute top-2 right-2.5 flex h-1.5 w-1.5"
          >
            <span class="animate-ping absolute inline-flex h-full w-full rounded-full bg-red-400 opacity-75"></span>
            <span class="relative inline-flex rounded-full h-1.5 w-1.5 bg-red-500"></span>
          </span>
        </button>
      </DTooltip>
      <DTooltip :content="t('titlebar.minimize')" placement="bottom" :delay="50">
        <button
          type="button"
          class="group inline-flex h-8 w-10 cursor-pointer items-center justify-center transition-colors duration-150 text-neutral-800 hover:bg-black/20 hover:text-black active:bg-black/30 dark:text-zinc-300 dark:hover:bg-white/20 dark:hover:text-white dark:active:bg-white/30 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-black/30 dark:focus-visible:ring-white/40"
          :aria-label="t('titlebar.minimize')"
          @click="minimize"
        >
          <Minus :size="14" class="transition-transform duration-100 group-active:scale-90" />
        </button>
      </DTooltip>
      <DTooltip :content="t('titlebar.close')" placement="bottom" :delay="50">
        <button
          type="button"
          class="group inline-flex h-8 w-10 cursor-pointer items-center justify-center transition-colors duration-150 text-neutral-800 hover:bg-red-600 hover:text-white active:bg-red-700 dark:text-zinc-300 dark:hover:bg-red-600 dark:hover:text-white dark:active:bg-red-700 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-red-500/50"
          :aria-label="t('titlebar.close')"
          @click="close"
        >
          <X :size="14" class="transition-transform duration-100 group-active:scale-90" />
        </button>
      </DTooltip>
    </div>
  </header>
</template>
