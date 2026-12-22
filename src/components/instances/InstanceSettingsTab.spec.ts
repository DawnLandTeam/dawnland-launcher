import { describe, it, expect, vi, beforeEach } from 'vitest';
import { mount, flushPromises } from '@vue/test-utils';
import { ref } from 'vue';
import InstanceSettingsTab from './InstanceSettingsTab.vue';
import i18n from '../../i18n';
import { invoke } from '@tauri-apps/api/core';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

vi.mock('../../composables/useInstances', () => ({
  useInstances: () => ({
    fetchInstances: vi.fn().mockResolvedValue([]),
  }),
}));

vi.mock('../../composables/useToast', () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
  },
}));

vi.mock('../../composables/useLaunchState', () => ({
  repairingInstances: ref(new Set<string>()),
  isInstanceActive: () => false,
}));

function mockBackendConfig(configOverride: Record<string, unknown> = {}) {
  vi.mocked(invoke).mockImplementation(async (cmd: string) => {
    switch (cmd) {
      case 'get_system_memory':
        return { totalMb: 16384, recommendedMaxMb: 4096 };
      case 'load_launcher_settings':
        return { globalMaxMemory: 4096 };
      case 'scan_local_javas':
        return [];
      case 'get_instance_config':
        return {
          windowWidth: 1280,
          windowHeight: 720,
          windowBehavior: 'keep',
          showGameLog: false,
          ...configOverride,
        };
      case 'get_jvm_tuning_preview':
        return null;
      case 'save_instance_config':
        return undefined;
      default:
        return undefined;
    }
  });
}

describe('InstanceSettingsTab - Prelaunch Mod Dependency Check Switch', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    i18n.global.locale.value = 'zh-CN';
  });

  it('shows the prelaunch check toggle with translated copy for modded instances and saves changes', async () => {
    mockBackendConfig();

    const wrapper = mount(InstanceSettingsTab, {
      props: {
        instanceId: 'FabricPack',
        instance: {
          id: 'FabricPack',
          name: 'FabricPack',
          mcVersion: '1.20.1',
          loaderType: 'Fabric',
          loaderVersion: '0.16.10',
          status: 'ready',
        },
      },
      global: {
        plugins: [i18n],
        stubs: {
          ModLoaderInstallDialog: true,
          ModLoaderUninstallDialog: true,
        },
      },
    });

    await flushPromises();

    expect(wrapper.text()).toContain('启动前 Mod 前置检测');
    expect(wrapper.text()).not.toContain('instances.settingsDialog.enablePrelaunchCheck');

    i18n.global.locale.value = 'en';
    await flushPromises();
    expect(wrapper.text()).toContain('Pre-launch Mod Dependency Check');
    expect(wrapper.text()).toContain('Scan enabled mods for missing dependencies before launching.');

    const toggle = wrapper.find('#enablePrelaunchCheck');
    expect(toggle.exists()).toBe(true);
    expect((toggle.element as HTMLInputElement).checked).toBe(true);

    await toggle.setValue(false);
    const saveButton = wrapper.findAll('button').find((b) => b.text().includes('Save'));
    expect(saveButton).toBeDefined();
    await saveButton!.trigger('click');
    await flushPromises();

    expect(invoke).toHaveBeenCalledWith(
      'save_instance_config',
      expect.objectContaining({
        versionId: 'FabricPack',
        config: expect.objectContaining({
          enablePrelaunchCheck: false,
        }),
      }),
    );
  });

  it('loads false state when enablePrelaunchCheck is disabled in config', async () => {
    mockBackendConfig({ enablePrelaunchCheck: false });

    const wrapper = mount(InstanceSettingsTab, {
      props: {
        instanceId: 'ForgePack',
        instance: {
          id: 'ForgePack',
          name: 'ForgePack',
          mcVersion: '1.20.1',
          loaderType: 'Forge',
          status: 'ready',
        },
      },
      global: {
        plugins: [i18n],
        stubs: {
          ModLoaderInstallDialog: true,
          ModLoaderUninstallDialog: true,
        },
      },
    });

    await flushPromises();

    const toggle = wrapper.find('#enablePrelaunchCheck');
    expect(toggle.exists()).toBe(true);
    expect((toggle.element as HTMLInputElement).checked).toBe(false);
  });

  it('hides the prelaunch check toggle for Vanilla instances', async () => {
    mockBackendConfig();

    const wrapper = mount(InstanceSettingsTab, {
      props: {
        instanceId: 'Vanilla_1_21',
        instance: {
          id: 'Vanilla_1_21',
          name: 'Vanilla_1_21',
          mcVersion: '1.21.1',
          loaderType: 'Vanilla',
          status: 'ready',
        },
      },
      global: {
        plugins: [i18n],
        stubs: {
          ModLoaderInstallDialog: true,
          ModLoaderUninstallDialog: true,
        },
      },
    });

    await flushPromises();

    expect(wrapper.find('#enablePrelaunchCheck').exists()).toBe(false);
  });
});

describe('InstanceSettingsTab - Extra JVM Args Formatting', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    i18n.global.locale.value = 'en';
  });

  it('escapes backslashes and double quotes when formatting and preserves them on save', async () => {
    const rawArgs = ['-XX:+UseG1GC', String.raw`-Dpath=C:\My Games\"pack"`];
    mockBackendConfig({ jvmArgsExtra: rawArgs });

    const wrapper = mount(InstanceSettingsTab, {
      props: {
        instanceId: 'Vanilla_1_21',
        instance: {
          id: 'Vanilla_1_21',
          name: 'Vanilla_1_21',
          mcVersion: '1.21.1',
          loaderType: 'Vanilla',
          status: 'ready',
        },
      },
      global: {
        plugins: [i18n],
        stubs: {
          ModLoaderInstallDialog: true,
          ModLoaderUninstallDialog: true,
        },
      },
    });

    await flushPromises();

    const textarea = wrapper.find('#instance-jvm-args');
    expect(textarea.exists()).toBe(true);
    expect((textarea.element as HTMLTextAreaElement).value).toBe(
      ['-XX:+UseG1GC', String.raw`"-Dpath=C:\\My Games\\\"pack\""`].join('\n'),
    );

    const saveButton = wrapper.findAll('button').find((b) => b.text().includes('Save'));
    expect(saveButton).toBeDefined();
    await saveButton!.trigger('click');
    await flushPromises();

    expect(invoke).toHaveBeenCalledWith(
      'save_instance_config',
      expect.objectContaining({
        versionId: 'Vanilla_1_21',
        config: expect.objectContaining({
          jvmArgsExtra: rawArgs,
        }),
      }),
    );
  });
});

describe('InstanceSettingsTab - Embedded Statistics Strip', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    i18n.global.locale.value = 'zh-CN';
  });

  it('renders play time, launch count, and last played date in the top summary strip', async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'get_system_memory':
          return { totalMb: 16384, recommendedMaxMb: 4096 };
        case 'load_launcher_settings':
          return { globalMaxMemory: 4096 };
        case 'scan_local_javas':
          return [];
        case 'get_instance_config':
          return {
            windowWidth: 1280,
            windowHeight: 720,
            windowBehavior: 'keep',
            showGameLog: false,
          };
        case 'get_instance_stats':
          return {
            instanceId: 'FabricPack',
            launchCount: 12,
            playTimeSeconds: 5400,
            lastPlayedAt: 1700000000,
          };
        default:
          return undefined;
      }
    });

    const wrapper = mount(InstanceSettingsTab, {
      props: {
        instanceId: 'FabricPack',
        instance: {
          id: 'FabricPack',
          name: 'FabricPack',
          mcVersion: '1.20.1',
          loaderType: 'Fabric',
          status: 'ready',
        },
      },
      global: {
        plugins: [i18n],
        stubs: {
          ModLoaderInstallDialog: true,
          ModLoaderUninstallDialog: true,
        },
      },
    });

    await flushPromises();

    const strip = wrapper.find('[data-testid="instance-stats-strip"]');
    expect(strip.exists()).toBe(true);
    expect(strip.text()).toContain('1h 30m');
    expect(strip.text()).toContain('12');
  });
});
