import { describe, it, expect, vi, beforeEach } from 'vitest';
import { mount, flushPromises } from '@vue/test-utils';
import { reactive, ref } from 'vue';
import DownloadsView from './DownloadsView.vue';
import i18n from '../i18n';

const mockRoute = reactive<{ query: Record<string, string | undefined> }>({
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

vi.mock('../utils/analytics', () => ({
  trackEvent: vi.fn(),
}));

vi.mock('../composables/useTaskStore', () => ({
  useTaskStore: () => ({
    tasks: ref([]),
  }),
}));

vi.mock('../composables/useModpackInstallState', () => ({
  useModpackInstallState: () => ({
    hasActiveDownloadsModpackTask: () => false,
  }),
}));

vi.mock('../composables/useInstanceInstallState', () => ({
  useInstanceInstallState: () => ({
    hasActiveInstanceInstallTask: () => false,
  }),
}));

describe('DownloadsView - 7-Tab Flat Sidebar Layout', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    sessionStorage.clear();
    mockRoute.query = {};
    i18n.global.locale.value = 'zh-CN';
  });

  function mountDownloads() {
    return mount(DownloadsView, {
      global: {
        plugins: [i18n],
        stubs: {
          InstanceInstallTab: { template: '<div data-testid="tab-instance" />' },
          ModpackInstallTab: { template: '<div data-testid="tab-modpack" />' },
          ModsInstallTab: { template: '<div data-testid="tab-mod" />' },
          ResourcepackInstallTab: { template: '<div data-testid="tab-resourcepack" />' },
          ShaderpackInstallTab: { template: '<div data-testid="tab-shader" />' },
          WorldInstallTab: { template: '<div data-testid="tab-world" />' },
          DatapackInstallTab: { template: '<div data-testid="tab-datapack" />' },
        },
      },
    });
  }

  it('renders all 7 sidebar tabs directly and switches resource tabs on click', async () => {
    const wrapper = mountDownloads();
    await flushPromises();

    const sidebarTabs = wrapper.findAll('[role="tab"]').map((tab) => tab.text().trim());
    expect(sidebarTabs).toHaveLength(7);
    expect(sidebarTabs.some((t) => t.includes('资源包'))).toBe(true);
    expect(sidebarTabs.some((t) => t.includes('光影'))).toBe(true);
    expect(sidebarTabs.some((t) => t.includes('世界'))).toBe(true);
    expect(sidebarTabs.some((t) => t.includes('数据包'))).toBe(true);

    const shaderTab = wrapper.findAll('[role="tab"]').find((tab) => tab.text().includes('光影'));
    expect(shaderTab).toBeDefined();
    await shaderTab!.trigger('click');
    await flushPromises();

    expect(wrapper.find('[data-testid="tab-shader"]').exists()).toBe(true);
  });

  it('routes ?tab=shader and ?tab=datapack directly to their corresponding tabs', async () => {
    mockRoute.query = { tab: 'shader' };
    const wrapper = mountDownloads();
    await flushPromises();

    expect(wrapper.find('[data-testid="tab-shader"]').exists()).toBe(true);

    mockRoute.query = { tab: 'datapack' };
    await flushPromises();

    expect(wrapper.find('[data-testid="tab-datapack"]').exists()).toBe(true);
  });
});
