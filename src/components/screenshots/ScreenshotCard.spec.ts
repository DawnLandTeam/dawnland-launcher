import { describe, it, expect, vi, beforeEach } from 'vitest';
import { mount } from '@vue/test-utils';
import ScreenshotCard from './ScreenshotCard.vue';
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
  size: 1024,
  modifiedAt: 1700000000000,
  takenAt: 1700000000000,
  isFavorite: false,
};

describe('ScreenshotCard', () => {
  beforeEach(() => {
    i18n.global.locale.value = 'zh-CN';
  });

  it('emits open on click, Enter, and Space, and toggle-select in selectionMode', async () => {
    const wrapper = mount(ScreenshotCard, {
      props: {
        item: sampleItem,
        instanceName: 'Survival',
        showInstanceBadge: true,
        selectionMode: false,
        selected: false,
        thumbnailPath: '/thumbs/shot.jpg',
      },
      global: { plugins: [i18n] },
    });

    const card = wrapper.find('[data-testid="screenshot-card"]');
    await card.trigger('click');
    await card.trigger('keydown.enter');
    await card.trigger('keydown.space');
    expect(wrapper.emitted('open')).toHaveLength(3);

    await wrapper.setProps({ selectionMode: true, selected: true });
    await card.trigger('click');
    expect(wrapper.emitted('toggle-select')).toHaveLength(1);
  });

  it('requests thumbnail when missing and falls back cleanly on image error', async () => {
    const wrapper = mount(ScreenshotCard, {
      props: {
        item: { ...sampleItem, thumbnailPath: null },
        showInstanceBadge: false,
        selectionMode: false,
        selected: false,
        thumbnailPath: null,
      },
      global: { plugins: [i18n] },
    });

    expect(wrapper.emitted('request-thumbnail')).toHaveLength(1);
    const img = wrapper.find('img');
    await img.trigger('error');
    expect(wrapper.find('img').exists()).toBe(false);
  });
});
