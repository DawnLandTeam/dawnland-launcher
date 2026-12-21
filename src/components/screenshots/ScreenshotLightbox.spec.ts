import { describe, it, expect, vi, beforeEach } from 'vitest';
import { mount } from '@vue/test-utils';
import ScreenshotLightbox from './ScreenshotLightbox.vue';
import i18n from '../../i18n';
import type { ScreenshotItem } from '../../types/screenshot';

vi.mock('@tauri-apps/api/core', () => ({
  convertFileSrc: (p: string) => `asset://localhost/${encodeURIComponent(p)}`,
}));

const sampleItem: ScreenshotItem = {
  id: 'Inst1/shot.png',
  instanceId: 'Inst1',
  filename: 'shot.png',
  filePath: '/mc/versions/Inst1/screenshots/shot.png',
  thumbnailPath: '/thumbs/shot.jpg',
  width: 1920,
  height: 1080,
  size: 2048,
  modifiedAt: 1700000000000,
  takenAt: 1700000000000,
  isFavorite: false,
};

describe('ScreenshotLightbox', () => {
  beforeEach(() => {
    i18n.global.locale.value = 'zh-CN';
  });

  it('renders open dialog, emits close on Escape, and supports prev/next navigation', async () => {
    const wrapper = mount(ScreenshotLightbox, {
      props: {
        open: true,
        item: sampleItem,
        currentIndex: 1,
        totalCount: 3,
        instanceName: 'Survival',
        showInstanceBadge: true,
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
      attachTo: document.body,
    });

    const dialog = wrapper.find('dialog');
    expect(dialog.exists()).toBe(true);
    expect(wrapper.text()).toContain('shot.png');
    expect(wrapper.text()).toContain('Survival');

    await dialog.trigger('keydown', { key: 'Escape' });
    expect(wrapper.emitted('close')).toBeTruthy();

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft' }));
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight' }));
    expect(wrapper.emitted('prev')).toBeTruthy();
    expect(wrapper.emitted('next')).toBeTruthy();

    await wrapper.setProps({ suspendHotkeys: true });
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft' }));
    expect(wrapper.emitted('prev')).toHaveLength(1);

    wrapper.unmount();
  });

  it('handles zoom controls and image load failure fallback', async () => {
    const wrapper = mount(ScreenshotLightbox, {
      props: {
        open: true,
        item: sampleItem,
        currentIndex: 0,
        totalCount: 1,
        showInstanceBadge: false,
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });

    const img = wrapper.find('img');
    expect(img.exists()).toBe(true);
    await img.trigger('error');
    expect(wrapper.find('img').exists()).toBe(false);

    // Wheel zoom in & out
    const stage = wrapper.find('dialog');
    await stage.trigger('wheel', { deltaY: -100 });
    await stage.trigger('wheel', { deltaY: 100 });

    wrapper.unmount();
  });
});
