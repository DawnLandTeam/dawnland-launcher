import { describe, it, expect, beforeEach } from 'vitest';
import { mount, flushPromises } from '@vue/test-utils';
import ScreenshotRenameModal from './ScreenshotRenameModal.vue';
import i18n from '../../i18n';
import type { ScreenshotItem } from '../../types/screenshot';

const sampleItem: ScreenshotItem = {
  id: 'Inst1/shot.png',
  instanceId: 'Inst1',
  filename: 'shot.png',
  filePath: '/mc/versions/Inst1/screenshots/shot.png',
  thumbnailPath: null,
  width: 1920,
  height: 1080,
  size: 1024,
  modifiedAt: 1700000000000,
  takenAt: 1700000000000,
  isFavorite: false,
};

describe('ScreenshotRenameModal', () => {
  beforeEach(() => {
    i18n.global.locale.value = 'zh-CN';
  });

  it('validates empty and invalid chars, closes on unchanged stem, and emits submit on new stem', async () => {
    const wrapper = mount(ScreenshotRenameModal, {
      props: {
        open: true,
        item: sampleItem,
      },
      global: {
        plugins: [i18n],
        stubs: {
          Teleport: true,
          Dialog: {
            props: ['open'],
            template: '<div v-if="open"><slot /></div>',
          },
          DialogTitle: { template: '<h2><slot /></h2>' },
          DialogDescription: { template: '<p><slot /></p>' },
        },
      },
    });
    await flushPromises();

    const input = wrapper.find('input');
    expect((input.element as HTMLInputElement).value).toBe('shot');

    // Empty error
    await input.setValue('   ');
    await wrapper.find('form').trigger('submit');
    expect(wrapper.emitted('submit')).toBeFalsy();
    expect(wrapper.text()).toContain(i18n.global.t('screenshots.renameDialog.emptyError'));

    // Invalid chars error
    await input.setValue('bad:name');
    await wrapper.find('form').trigger('submit');
    expect(wrapper.text()).toContain(i18n.global.t('screenshots.renameDialog.invalidCharsError'));

    // Unchanged stem closes modal without submit
    await input.setValue('shot');
    await wrapper.find('form').trigger('submit');
    expect(wrapper.emitted('update:open')?.[0]).toEqual([false]);
    expect(wrapper.emitted('submit')).toBeFalsy();

    // New valid stem emits submit
    await input.setValue('sunset_view');
    await wrapper.find('form').trigger('submit');
    expect(wrapper.emitted('submit')?.[0]).toEqual(['sunset_view']);
  });
});
