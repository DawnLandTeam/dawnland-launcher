import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils';
import { reactive, ref } from 'vue';
import InstanceManagementView from './InstanceManagementView.vue';
import i18n from '../i18n';

const mockRoute = reactive<{
  params: { id: string };
  query: Record<string, string | undefined>;
}>({
  params: { id: 'FabricPack' },
  query: {},
});
const mockReplace = vi.fn();

vi.mock('vue-router', () => ({
  useRouter: () => ({
    push: vi.fn(),
    replace: mockReplace,
  }),
  useRoute: () => mockRoute,
}));

vi.mock('../composables/useInstances', () => ({
  useInstances: () => ({
    instances: ref([
      {
        id: 'FabricPack',
        name: 'FabricPack',
        mcVersion: '1.20.1',
        loaderType: 'Fabric',
        loaderVersion: '0.16.10',
        status: 'ready',
      },
    ]),
    fetchInstances: vi.fn().mockResolvedValue([]),
  }),
}));

vi.mock('../composables/useInstanceIconUpdates', () => ({
  useInstanceIconUpdates: vi.fn(),
}));

vi.mock('../composables/useTaskStore', () => ({
  useTaskStore: () => ({
    tasks: ref([]),
  }),
}));

vi.mock('../composables/useModpackInstallState', () => ({
  useModpackInstallState: () => ({
    hasOngoingInstanceUpdateTask: () => false,
  }),
}));

vi.mock('../composables/useTaskStatusReload', () => ({
  useTaskStatusReload: vi.fn(),
}));

vi.mock('../composables/useLaunchState', () => ({
  runningInstances: ref(new Set<string>()),
  launchingInstances: ref(new Set<string>()),
  jvmSpawnedInstances: ref(new Set<string>()),
}));

describe('InstanceManagementView - 6-Tab Slimming & Legacy Redirects', () => {
  let activeWrapper: VueWrapper | null = null;

  beforeEach(() => {
    vi.clearAllMocks();
    mockRoute.params = { id: 'FabricPack' };
    mockRoute.query = {};
    i18n.global.locale.value = 'zh-CN';
  });

  afterEach(() => {
    activeWrapper?.unmount();
    activeWrapper = null;
  });

  function mountView() {
    activeWrapper = mount(InstanceManagementView, {
      global: {
        plugins: [i18n],
        stubs: {
          InstanceIcon: true,
          InstanceExportModal: true,
          InstanceRenameModal: true,
          InstanceSettingsTab: { template: '<div data-testid="inst-settings" />' },
          InstanceModsTab: { template: '<div data-testid="inst-mods" />' },
          InstanceResourcepacksTab: { template: '<div data-testid="inst-resourcepacks" />' },
          InstanceShadersTab: { template: '<div data-testid="inst-shaders" />' },
          InstanceWorldsTab: {
            props: ['initialSubTab', 'initialWorld'],
            template: '<div data-testid="inst-worlds" :data-subtab="initialSubTab" :data-world="initialWorld" />',
          },
          InstanceScreenshotsTab: { template: '<div data-testid="inst-screenshots" />' },
          CrashHistoryPanel: { template: '<div data-testid="inst-crash" />' },
          ModpackInstallTab: { template: '<div data-testid="inst-modpack" />' },
        },
      },
    });
    return activeWrapper;
  }

  it('renders 7 core sidebar tabs including screenshots without statistics, datapacks, or custom asset tabs', async () => {
    const wrapper = mountView();
    await flushPromises();

    const tabs = wrapper.findAll('[role="tab"]').map((tab) => tab.text().trim());
    expect(tabs).toHaveLength(7);
    expect(tabs.some((t) => t.includes('实例设置'))).toBe(true);
    expect(tabs.some((t) => t.includes('模组'))).toBe(true);
    expect(tabs.some((t) => t.includes('资源包'))).toBe(true);
    expect(tabs.some((t) => t.includes('光影'))).toBe(true);
    expect(tabs.some((t) => t.includes('世界'))).toBe(true);
    expect(tabs.some((t) => t.includes('截图'))).toBe(true);
    expect(tabs.some((t) => t.includes('崩溃历史'))).toBe(true);
    expect(tabs.some((t) => t.includes('统计'))).toBe(false);
    expect(tabs.some((t) => t.includes('数据包'))).toBe(false);
  });

  it('renders InstanceScreenshotsTab when ?tab=screenshots is active', async () => {
    mockRoute.query = { tab: 'screenshots' };
    const wrapper = mountView();
    await flushPromises();
    expect(wrapper.find('[data-testid="inst-screenshots"]').exists()).toBe(true);
  });

  it('maps legacy ?tab= queries to the consolidated tabs', async () => {
    mockRoute.query = { tab: 'statistics' };
    const wrapper = mountView();
    await flushPromises();
    expect(wrapper.find('[data-testid="inst-settings"]').exists()).toBe(true);

    mockRoute.query = { tab: 'datapacks', world: 'MyWorld' };
    await flushPromises();
    const worlds = wrapper.find('[data-testid="inst-worlds"]');
    expect(worlds.exists()).toBe(true);
    expect(worlds.attributes('data-subtab')).toBe('datapacks');
    expect(worlds.attributes('data-world')).toBe('MyWorld');

    mockRoute.query = { tab: 'mod_group' };
    await flushPromises();
    expect(wrapper.find('[data-testid="inst-mods"]').exists()).toBe(true);

    mockRoute.query = { tab: 'custom_shaders' };
    await flushPromises();
    expect(wrapper.find('[data-testid="inst-shaders"]').exists()).toBe(true);

    mockRoute.query = { tab: 'custom_resourcepacks' };
    await flushPromises();
    expect(wrapper.find('[data-testid="inst-resourcepacks"]').exists()).toBe(true);
  });
});
