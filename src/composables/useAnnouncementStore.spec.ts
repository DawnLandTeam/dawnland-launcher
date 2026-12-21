import { describe, it, expect, vi, beforeEach } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import {
  useAnnouncementStore,
  __resetAnnouncementStoreForTesting,
} from './useAnnouncementStore';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

describe('useAnnouncementStore', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    __resetAnnouncementStoreForTesting();
  });

  it('fetches and normalizes announcements while marking unread items when disk read list is empty', async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'get_read_announcements') {
        return [];
      }
      if (cmd === 'fetch_launcher_announcement') {
        return {
          announcements: ['  First notice  ', '', 'First notice', 'Second notice'],
        };
      }
      return undefined;
    });

    const store = useAnnouncementStore();
    await store.fetchAnnouncements();

    expect(invoke).toHaveBeenCalledWith('get_read_announcements');
    expect(invoke).toHaveBeenCalledWith('fetch_launcher_announcement');
    expect(store.announcements.value).toEqual(['First notice', 'Second notice']);
    expect(store.hasUnread.value).toBe(true);
    expect(store.unreadCount.value).toBe(2);
  });

  it('loads persisted read announcements from backend and persists newly read items via mark_announcements_read', async () => {
    let persistedDisk: string[] = ['Existing notice'];
    let remoteAnnouncements: string[] = ['Existing notice', 'Unread notice'];

    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === 'get_read_announcements') {
        return [...persistedDisk];
      }
      if (cmd === 'fetch_launcher_announcement') {
        return { announcements: [...remoteAnnouncements] };
      }
      if (cmd === 'mark_announcements_read') {
        const payload = args as { announcements?: string[] } | undefined;
        persistedDisk = Array.from(
          new Set([...persistedDisk, ...(payload?.announcements ?? [])]),
        );
        return [...persistedDisk];
      }
      return undefined;
    });

    const store = useAnnouncementStore();
    await store.fetchAnnouncements();

    // Only the new item is unread; already-persisted item does not trigger unread
    expect(store.hasUnread.value).toBe(true);
    expect(store.unreadAnnouncements.value).toEqual(['Unread notice']);

    // Opening center marks unread items read, snapshots session highlight, and persists to .dawnland
    store.openCenter();
    await Promise.resolve();

    expect(store.isCenterOpen.value).toBe(true);
    expect(store.hasUnread.value).toBe(false);
    expect(store.isNewlyReadInSession('Unread notice')).toBe(true);
    expect(store.isNewlyReadInSession('Existing notice')).toBe(false);
    expect(invoke).toHaveBeenCalledWith('mark_announcements_read', {
      announcements: ['Unread notice'],
    });

    // Closing center clears session highlight
    store.closeCenter();
    expect(store.isCenterOpen.value).toBe(false);
    expect(store.isNewlyReadInSession('Unread notice')).toBe(false);

    // Fetching again with a new item flags only the new item
    remoteAnnouncements = ['Existing notice', 'Unread notice', 'Brand new notice'];
    await store.fetchAnnouncements();

    expect(store.hasUnread.value).toBe(true);
    expect(store.unreadAnnouncements.value).toEqual(['Brand new notice']);
  });

  it('retains existing announcements and sets error when fetch fails', async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'get_read_announcements') {
        return [];
      }
      if (cmd === 'fetch_launcher_announcement') {
        return { announcements: ['Cached notice'] };
      }
      if (cmd === 'mark_announcements_read') {
        return ['Cached notice'];
      }
      return undefined;
    });

    const store = useAnnouncementStore();
    await store.fetchAnnouncements();
    store.openCenter();
    store.closeCenter();

    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'fetch_launcher_announcement') {
        throw new Error('Network unavailable');
      }
      return [];
    });
    await store.fetchAnnouncements();

    expect(store.announcements.value).toEqual(['Cached notice']);
    expect(store.error.value).toBe('Network unavailable');
    expect(store.hasUnread.value).toBe(false);
  });

  it('handles non-array responses, concurrent calls, toggleCenter, and persistence errors', async () => {
    let resolveRead: (v: unknown) => void = () => {};
    let resolveFetch: (v: unknown) => void = () => {};

    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === 'get_read_announcements') {
        return new Promise((resolve) => { resolveRead = resolve; });
      }
      if (cmd === 'fetch_launcher_announcement') {
        return new Promise((resolve) => { resolveFetch = resolve; });
      }
      if (cmd === 'mark_announcements_read') {
        return Promise.reject(new Error('disk readonly'));
      }
      return Promise.resolve(undefined);
    });

    const store = useAnnouncementStore();
    // No-op when announcements list is empty
    store.markAllAsRead();
    // Toggle open while empty
    store.toggleCenter();
    expect(store.isCenterOpen.value).toBe(true);

    // Concurrent loadReadState & fetchAnnouncements reuse active promises
    const r1 = store.loadReadState();
    const r2 = store.loadReadState();
    const f1 = store.fetchAnnouncements();
    const f2 = store.fetchAnnouncements();

    resolveRead('invalid-not-array');
    resolveFetch({ announcements: [42, 'Fresh while open'] });
    await Promise.all([r1, r2, f1, f2]);
    await Promise.resolve();

    expect(
      vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === 'get_read_announcements'),
    ).toHaveLength(1);
    expect(
      vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === 'fetch_launcher_announcement'),
    ).toHaveLength(1);

    expect(store.announcements.value).toEqual(['Fresh while open']);
    expect(store.isNewlyReadInSession('Fresh while open')).toBe(true);
    expect(store.hasUnread.value).toBe(false);

    // Already-loaded read state short-circuits
    expect(await store.loadReadState()).toContain('Fresh while open');
    // Calling markAllAsRead again is a no-op when nothing new
    store.markAllAsRead();
    // Toggle closes center
    store.toggleCenter();
    expect(store.isCenterOpen.value).toBe(false);
  });

  it('falls back gracefully when loading persisted read announcements fails', async () => {
    vi.mocked(invoke).mockRejectedValueOnce(new Error('io failed'));
    const store = useAnnouncementStore();
    expect(await store.loadReadState()).toEqual([]);
  });
});
