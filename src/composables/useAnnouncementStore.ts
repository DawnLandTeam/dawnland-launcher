import { computed, ref } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { createLogger } from '../utils/logger';
import { getErrorMessage } from '../utils/error';

const logger = createLogger('AnnouncementStore');

const MAX_STORED_READ_ANNOUNCEMENTS = 100;

interface LauncherAnnouncementResponse {
  announcements?: unknown;
}

function normalizeAnnouncements(raw: unknown): string[] {
  if (!Array.isArray(raw)) {
    return [];
  }
  const seen = new Set<string>();
  const normalized: string[] = [];
  for (const item of raw) {
    if (typeof item !== 'string') continue;
    const trimmed = item.trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    normalized.push(trimmed);
  }
  return normalized;
}

// Global singleton state
const announcements = ref<string[]>([]);
const isCenterOpen = ref(false);
const isLoading = ref(false);
const error = ref<string | null>(null);
const readTexts = ref<string[]>([]);
const hasLoadedReadState = ref(false);
const sessionUnreadTexts = ref<Set<string>>(new Set());

let activeFetchPromise: Promise<string[]> | null = null;
let activeReadLoadPromise: Promise<string[]> | null = null;

export function useAnnouncementStore() {
  const readSet = computed(() => new Set(readTexts.value));
  const unreadAnnouncements = computed(() =>
    announcements.value.filter((text) => !readSet.value.has(text)),
  );
  const unreadCount = computed(() => unreadAnnouncements.value.length);
  const hasUnread = computed(() => unreadCount.value > 0);

  const isNewlyReadInSession = (text: string): boolean => {
    return sessionUnreadTexts.value.has(text);
  };

  const loadReadState = async (): Promise<string[]> => {
    if (hasLoadedReadState.value) {
      return readTexts.value;
    }
    if (activeReadLoadPromise) {
      return activeReadLoadPromise;
    }

    activeReadLoadPromise = (async () => {
      try {
        const persisted = await invoke<unknown>('get_read_announcements');
        const loaded = normalizeAnnouncements(persisted);
        const merged = normalizeAnnouncements([...loaded, ...readTexts.value]).slice(
          -MAX_STORED_READ_ANNOUNCEMENTS,
        );
        readTexts.value = merged;
        hasLoadedReadState.value = true;
        return merged;
      } catch (err) {
        logger.warn('Failed to load read announcements from disk:', err);
        hasLoadedReadState.value = true;
        return readTexts.value;
      } finally {
        activeReadLoadPromise = null;
      }
    })();

    return activeReadLoadPromise;
  };

  const markAllAsRead = () => {
    if (announcements.value.length === 0) {
      return;
    }
    const existingSet = new Set(readTexts.value);
    const additions = announcements.value.filter((text) => !existingSet.has(text));
    if (additions.length === 0) {
      return;
    }

    // Optimistically update UI state so the unread dot clears immediately
    readTexts.value = [...readTexts.value, ...additions].slice(-MAX_STORED_READ_ANNOUNCEMENTS);

    void invoke<unknown>('mark_announcements_read', { announcements: additions })
      .then((persisted) => {
        const normalized = normalizeAnnouncements(persisted);
        readTexts.value = normalizeAnnouncements([...normalized, ...readTexts.value]).slice(
          -MAX_STORED_READ_ANNOUNCEMENTS,
        );
      })
      .catch((err) => {
        logger.warn('Failed to persist read announcements:', err);
      });
  };

  const fetchAnnouncements = async (): Promise<string[]> => {
    if (activeFetchPromise) {
      return activeFetchPromise;
    }

    isLoading.value = true;
    error.value = null;

    activeFetchPromise = (async () => {
      try {
        const [, data] = await Promise.all([
          hasLoadedReadState.value ? Promise.resolve(readTexts.value) : loadReadState(),
          invoke<LauncherAnnouncementResponse>('fetch_launcher_announcement'),
        ]);
        const nextList = normalizeAnnouncements(data?.announcements);
        announcements.value = nextList;

        if (isCenterOpen.value) {
          const currentRead = new Set(readTexts.value);
          const newlyArrivedUnread = nextList.filter((text) => !currentRead.has(text));
          if (newlyArrivedUnread.length > 0) {
            const nextSession = new Set(sessionUnreadTexts.value);
            for (const text of newlyArrivedUnread) {
              nextSession.add(text);
            }
            sessionUnreadTexts.value = nextSession;
            markAllAsRead();
          }
        }

        return nextList;
      } catch (err) {
        logger.error('Failed to fetch launcher announcements:', err);
        error.value = getErrorMessage(err);
        return announcements.value;
      } finally {
        isLoading.value = false;
        activeFetchPromise = null;
      }
    })();

    return activeFetchPromise;
  };

  const openCenter = () => {
    sessionUnreadTexts.value = new Set(unreadAnnouncements.value);
    isCenterOpen.value = true;
    markAllAsRead();
  };

  const closeCenter = () => {
    isCenterOpen.value = false;
    sessionUnreadTexts.value = new Set();
  };

  const toggleCenter = () => {
    if (isCenterOpen.value) {
      closeCenter();
    } else {
      openCenter();
    }
  };

  return {
    announcements,
    isCenterOpen,
    isLoading,
    error,
    unreadAnnouncements,
    unreadCount,
    hasUnread,
    isNewlyReadInSession,
    loadReadState,
    markAllAsRead,
    fetchAnnouncements,
    openCenter,
    closeCenter,
    toggleCenter,
  };
}

export function __resetAnnouncementStoreForTesting(): void {
  announcements.value = [];
  isCenterOpen.value = false;
  isLoading.value = false;
  error.value = null;
  readTexts.value = [];
  hasLoadedReadState.value = false;
  sessionUnreadTexts.value = new Set();
  activeFetchPromise = null;
  activeReadLoadPromise = null;
}

export const announcementStore = useAnnouncementStore();
