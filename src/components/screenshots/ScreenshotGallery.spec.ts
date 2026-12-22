import { describe, it, expect, vi, beforeEach } from 'vitest';
import { mount, flushPromises } from '@vue/test-utils';
import { ref } from 'vue';
import ScreenshotGallery from './ScreenshotGallery.vue';
import i18n from '../../i18n';
import type { ScreenshotItem } from '../../types/screenshot';
import { __clearScreenshotThumbCacheForTesting } from '../../composables/useScreenshots';

const mockInvoke = vi.fn();
const mockSetScreenshotAsBackground = vi.fn();
const mockToastSuccess = vi.fn();
const mockToastError = vi.fn();

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
  convertFileSrc: (p: string) => `asset://localhost/${encodeURIComponent(p)}`,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

vi.mock('../../composables/useInstances', () => ({
  useInstances: () => ({
    instances: ref([
      {
        id: 'SurvivalPack',
        name: 'Survival Pack',
        mcVersion: '1.21.1',
        loaderType: 'Fabric',
        status: 'ready',
        iconPath: 'C:/icons/survival.png',
      },
      {
        id: 'CreativeWorld',
        name: 'Creative World',
        mcVersion: '1.20.4',
        loaderType: 'Vanilla',
        status: 'ready',
        iconPath: null,
      },
    ]),
    fetchInstances: vi.fn().mockResolvedValue([]),
  }),
}));

vi.mock('../../composables/useBackgroundSettings', () => ({
  useBackgroundSettings: () => ({
    setScreenshotAsBackground: (...args: unknown[]) => mockSetScreenshotAsBackground(...args),
    isUpdating: ref(false),
  }),
}));

vi.mock('../../composables/useToast', () => ({
  toast: {
    success: (...args: unknown[]) => mockToastSuccess(...args),
    error: (...args: unknown[]) => mockToastError(...args),
    info: vi.fn(),
    warning: vi.fn(),
  },
}));

const sampleScreenshots: ScreenshotItem[] = [
  {
    id: 'SurvivalPack/2026-12-13_12.00.00.png',
    instanceId: 'SurvivalPack',
    filename: '2026-12-13_12.00.00.png',
    filePath: 'C:/mc/versions/SurvivalPack/screenshots/2026-12-13_12.00.00.png',
    thumbnailPath: 'C:/thumbs/a.jpg',
    width: 1920,
    height: 1080,
    size: 1_500_000,
    modifiedAt: 1700000003000,
    takenAt: 1700000003000,
    isFavorite: true,
  },
  {
    id: 'CreativeWorld/2026-12-12_09.30.00.png',
    instanceId: 'CreativeWorld',
    filename: '2026-12-12_09.30.00.png',
    filePath: 'C:/mc/versions/CreativeWorld/screenshots/2026-12-12_09.30.00.png',
    thumbnailPath: 'C:/thumbs/b.jpg',
    width: 2560,
    height: 1440,
    size: 2_800_000,
    modifiedAt: 1700000002000,
    takenAt: 1700000002000,
    isFavorite: false,
  },
];

describe('ScreenshotGallery', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    __clearScreenshotThumbCacheForTesting();
    i18n.global.locale.value = 'zh-CN';

    mockInvoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'list_screenshots') {
        const inst = args?.instanceId as string | null | undefined;
        if (inst) {
          return Promise.resolve(sampleScreenshots.filter((s) => s.instanceId === inst));
        }
        return Promise.resolve([...sampleScreenshots]);
      }
      if (cmd === 'set_screenshot_favorite') {
        return Promise.resolve(Boolean(args?.favorite));
      }
      if (cmd === 'delete_screenshots') {
        const items = (args?.items as Array<{ instanceId: string; filename: string }>) ?? [];
        return Promise.resolve({ deleted: items, failed: [] });
      }
      return Promise.resolve(null);
    });
    mockSetScreenshotAsBackground.mockResolvedValue({ mode: 'custom' });
  });

  function mountGallery(instanceId?: string | null) {
    return mount(ScreenshotGallery, {
      props: instanceId ? { instanceId } : {},
      global: {
        plugins: [i18n],
        stubs: {
          Teleport: true,
        },
      },
    });
  }

  it('renders global mode with instance badges, instance filter, favorites filter, and search', async () => {
    const wrapper = mountGallery();
    await flushPromises();

    expect(mockInvoke).toHaveBeenCalledWith('list_screenshots', { instanceId: null });

    const cards = wrapper.findAll('[data-testid="screenshot-card"]');
    expect(cards).toHaveLength(2);

    const badges = wrapper.findAll('[data-testid="screenshot-instance-badge"]');
    expect(badges).toHaveLength(2);
    expect(badges[0]?.text()).toContain('Survival Pack');
    expect(badges[1]?.text()).toContain('Creative World');

    // Toggle favorites-only filter
    await wrapper.find('[data-testid="screenshots-favorites-filter"]').trigger('click');
    await flushPromises();
    expect(wrapper.findAll('[data-testid="screenshot-card"]')).toHaveLength(1);
    expect(wrapper.text()).toContain('2026-12-13_12.00.00.png');

    // Turn off favorites filter and search by filename
    await wrapper.find('[data-testid="screenshots-favorites-filter"]').trigger('click');
    const searchInput = wrapper.find('input[placeholder*="搜索截图"]');
    await searchInput.setValue('09.30.00');
    await flushPromises();
    expect(wrapper.findAll('[data-testid="screenshot-card"]')).toHaveLength(1);
    expect(wrapper.text()).toContain('2026-12-12_09.30.00.png');
  });

  it('hides instance filter and instance badges in single-instance mode', async () => {
    const wrapper = mountGallery('SurvivalPack');
    await flushPromises();

    expect(mockInvoke).toHaveBeenCalledWith('list_screenshots', { instanceId: 'SurvivalPack' });
    expect(wrapper.findAll('[data-testid="screenshot-card"]')).toHaveLength(1);
    expect(wrapper.findAll('[data-testid="screenshot-instance-badge"]')).toHaveLength(0);
    expect(wrapper.find('[data-testid="screenshots-open-folder"]').exists()).toBe(true);
  });

  it('opens lightbox, navigates via keyboard, toggles favorite, and sets background', async () => {
    const wrapper = mountGallery();
    await flushPromises();

    // Open first card
    await wrapper.findAll('[data-testid="screenshot-card"]')[0]!.trigger('click');
    await flushPromises();

    const lightbox = wrapper.find('[data-testid="screenshot-lightbox"]');
    expect(lightbox.exists()).toBe(true);
    expect(lightbox.text()).toContain('2026-12-13_12.00.00.png');

    // Navigate right with ArrowRight
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight' }));
    await flushPromises();
    expect(wrapper.find('[data-testid="screenshot-lightbox"]').text()).toContain(
      '2026-12-12_09.30.00.png',
    );

    // Toggle favorite on second image (false -> true)
    await wrapper.find('[data-testid="lightbox-favorite-btn"]').trigger('click');
    await flushPromises();
    expect(mockInvoke).toHaveBeenCalledWith('set_screenshot_favorite', {
      instanceId: 'CreativeWorld',
      filename: '2026-12-12_09.30.00.png',
      favorite: true,
    });

    // Set as launcher background
    await wrapper.find('[data-testid="lightbox-background-btn"]').trigger('click');
    await flushPromises();
    expect(mockSetScreenshotAsBackground).toHaveBeenCalledWith(
      'CreativeWorld',
      '2026-12-12_09.30.00.png',
    );

    // Close via Escape
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    await flushPromises();
    expect(wrapper.find('[data-testid="screenshot-lightbox"]').exists()).toBe(false);
  });

  it('supports multi-select batch deletion to trash after confirmation', async () => {
    const wrapper = mountGallery();
    await flushPromises();

    await wrapper.find('[data-testid="screenshots-multiselect-toggle"]').trigger('click');
    await flushPromises();

    const cards = wrapper.findAll('[data-testid="screenshot-card"]');
    await cards[0]!.trigger('click');
    await cards[1]!.trigger('click');
    await flushPromises();

    expect(wrapper.find('[data-testid="screenshots-batch-bar"]').text()).toContain('2');

    await wrapper.find('[data-testid="screenshots-batch-delete"]').trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('回收站');
    await wrapper.find('[data-testid="screenshots-confirm-delete-btn"]').trigger('click');
    await flushPromises();

    expect(mockInvoke).toHaveBeenCalledWith('delete_screenshots', {
      items: [
        { instanceId: 'SurvivalPack', filename: '2026-12-13_12.00.00.png' },
        { instanceId: 'CreativeWorld', filename: '2026-12-12_09.30.00.png' },
      ],
    });
    expect(wrapper.findAll('[data-testid="screenshot-card"]')).toHaveLength(0);
  });
});
