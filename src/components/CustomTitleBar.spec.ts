import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { mount, type VueWrapper } from '@vue/test-utils';
import { invoke } from '@tauri-apps/api/core';
import CustomTitleBar from './CustomTitleBar.vue';
import DTooltip from './ui/DTooltip.vue';
import i18n from '../i18n';
import {
  announcementStore,
  __resetAnnouncementStoreForTesting,
} from '../composables/useAnnouncementStore';
import { notificationStore } from '../composables/useNotificationStore';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    minimize: vi.fn().mockResolvedValue(undefined),
    toggleMaximize: vi.fn().mockResolvedValue(undefined),
    close: vi.fn().mockResolvedValue(undefined),
    startDragging: vi.fn().mockResolvedValue(undefined),
  }),
}));

describe('CustomTitleBar', () => {
  const wrappers: VueWrapper[] = [];

  beforeEach(() => {
    vi.clearAllMocks();
    __resetAnnouncementStoreForTesting();
    notificationStore.notifications.value = [];
    notificationStore.closeCenter();
    i18n.global.locale.value = 'zh-CN';
  });

  afterEach(() => {
    while (wrappers.length > 0) {
      wrappers.pop()?.unmount();
    }
    document.body.innerHTML = '';
  });

  function mountTitleBar() {
    const wrapper = mount(CustomTitleBar, {
      attachTo: document.body,
      global: {
        plugins: [i18n],
      },
    });
    wrappers.push(wrapper);
    return wrapper;
  }

  it('uses theme-readable foreground classes without hardcoded #a3a3a3 inline styles', () => {
    const wrapper = mountTitleBar();
    const html = wrapper.html();

    expect(html).not.toContain('#a3a3a3');
    expect(html).not.toContain('a3a3a3');
    expect(wrapper.find('header').classes()).toContain('bg-white/10');
    expect(wrapper.find('header').classes()).toContain('border-white/20');
    expect(wrapper.find('button.announcement-toggle').classes()).toContain('text-neutral-800');
    expect(wrapper.text()).toContain('Dawnland Launcher');
  });

  it('wraps all four action buttons with DTooltip', () => {
    const wrapper = mountTitleBar();
    const tooltips = wrapper.findAllComponents(DTooltip);
    expect(tooltips).toHaveLength(4);
    expect(tooltips.every((t) => t.props('placement') === 'bottom')).toBe(true);
  });

  it('shows red unread dot on announcement button and opens center mutually exclusively with notifications', async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'get_read_announcements') {
        return [];
      }
      if (cmd === 'fetch_launcher_announcement') {
        return { announcements: ['Important update!'] };
      }
      if (cmd === 'mark_announcements_read') {
        return ['Important update!'];
      }
      return undefined;
    });
    await announcementStore.fetchAnnouncements();

    const wrapper = mountTitleBar();
    const announcementBtn = wrapper.find('button.announcement-toggle');
    const notificationBtn = wrapper.find('button.notification-toggle');

    expect(announcementBtn.exists()).toBe(true);
    expect(announcementBtn.find('.bg-red-500').exists()).toBe(true);

    // Clicking announcement button opens AnnouncementCenter and marks read
    await announcementBtn.trigger('click');
    expect(announcementStore.isCenterOpen.value).toBe(true);
    expect(notificationStore.isCenterOpen.value).toBe(false);
    expect(announcementStore.hasUnread.value).toBe(false);
    expect(announcementBtn.find('.bg-red-500').exists()).toBe(false);

    // Clicking notification button closes AnnouncementCenter and opens NotificationCenter
    await notificationBtn.trigger('click');
    expect(notificationStore.isCenterOpen.value).toBe(true);
    expect(announcementStore.isCenterOpen.value).toBe(false);
  });
});
