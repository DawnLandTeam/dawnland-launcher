import { describe, it, expect, vi, beforeEach } from 'vitest';
import { mount, flushPromises } from '@vue/test-utils';
import InstancePresetModal from './InstancePresetModal.vue';
import i18n from '../../i18n';
import { invoke } from '@tauri-apps/api/core';

const mockPush = vi.fn();

vi.mock('vue-router', () => ({
  useRouter: () => ({
    push: mockPush,
  }),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

vi.mock('../../composables/useToast', () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
  },
}));

describe('InstancePresetModal - Online JSON Presets Only', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    i18n.global.locale.value = 'zh-CN';
  });

  function mountModal(category: 'mods' | 'shaders' | 'resourcepacks' = 'mods') {
    return mount(InstancePresetModal, {
      props: {
        open: true,
        instanceId: 'FabricPack',
        category,
      },
      global: {
        plugins: [i18n],
        stubs: {
          DialogContent: {
            props: ['open'],
            template: '<div v-if="open"><slot /></div>',
          },
          DialogTitle: {
            template: '<h2><slot /></h2>',
          },
          AlertDialog: {
            props: ['open'],
            template: '<div v-if="open"><slot /></div>',
          },
          AlertDialogTitle: { template: '<h3><slot /></h3>' },
          AlertDialogDescription: { template: '<p><slot /></p>' },
          PresetResolveDialog: {
            props: ['open', 'presetName', 'assetType'],
            template: '<div v-if="open" data-testid="resolve-dialog">{{ presetName }}</div>',
          },
          PresetEditorDialog: true,
        },
      },
    });
  }

  it('loads JSON presets via get_asset_presets, omits global_assets folder UI, and navigates to Download Center from empty state', async () => {
    vi.mocked(invoke).mockResolvedValue([]);

    const wrapper = mountModal('shaders');
    await flushPromises();

    expect(invoke).toHaveBeenCalledWith('get_asset_presets', { assetType: 'shaderpacks' });
    expect(invoke).not.toHaveBeenCalledWith('get_custom_assets', expect.anything());
    expect(wrapper.text()).not.toContain('global_assets');
    expect(wrapper.text()).not.toContain('打开文件夹');

    const cta = wrapper.find('[data-testid="preset-goto-downloads-btn"]');
    expect(cta.exists()).toBe(true);
    await cta.trigger('click');

    expect(wrapper.emitted('update:open')).toEqual([[false]]);
    expect(mockPush).toHaveBeenCalledWith({
      path: '/downloads',
      query: { tab: 'shader' },
    });
  });

  it('resolves selected JSON preset against current instance version and loader', async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'get_asset_presets') {
        return [{ filename: 'EssentialMods.json', isDir: false, size: 256 }];
      }
      if (cmd === 'resolve_preset_for_instance') {
        return {
          resolved_mods: [{ project_id: 'sodium', project_name: 'Sodium', filename: 'sodium.jar' }],
          failed_mods: [],
        };
      }
      return undefined;
    });

    const wrapper = mountModal('mods');
    await flushPromises();

    expect(wrapper.text()).toContain('EssentialMods');
    expect(wrapper.text()).toContain('在线预设 · 自动匹配版本与加载器');

    await wrapper.find('[data-testid="preset-apply-btn"]').trigger('click');
    await flushPromises();

    expect(invoke).toHaveBeenCalledWith('resolve_preset_for_instance', {
      versionId: 'FabricPack',
      assetType: 'mod_groups',
      presetName: 'EssentialMods.json',
    });
    expect(wrapper.find('[data-testid="resolve-dialog"]').exists()).toBe(true);
  });
});
