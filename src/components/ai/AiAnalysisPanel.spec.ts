import { describe, it, expect, vi, beforeEach } from 'vitest';
import { mount, flushPromises } from '@vue/test-utils';
import AiAnalysisPanel from './AiAnalysisPanel.vue';
import i18n from '../../i18n';

const mockInvoke = vi.hoisted(() => vi.fn());
const mockPush = vi.hoisted(() => vi.fn());
const mockRetryTask = vi.hoisted(() => vi.fn());
const mockToastSuccess = vi.hoisted(() => vi.fn());
const mockToastError = vi.hoisted(() => vi.fn());
const listeners = new Map<string, (e: { payload: string }) => void>();
const mockListen = vi.hoisted(() =>
  vi.fn(async (event: string, cb: (e: { payload: string }) => void) => {
    listeners.set(event, cb);
    return () => listeners.delete(event);
  }),
);

vi.mock('@tauri-apps/api/core', () => ({ invoke: mockInvoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: mockListen }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('vue-router', () => ({
  useRouter: () => ({ push: mockPush }),
}));
vi.mock('../../composables/useTaskStore', () => ({
  useTaskStore: () => ({ retryTask: mockRetryTask }),
}));
vi.mock('../../composables/useToast', () => ({
  toast: {
    success: mockToastSuccess,
    error: mockToastError,
    info: vi.fn(),
  },
}));

describe('AiAnalysisPanel', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    listeners.clear();
    i18n.global.locale.value = 'zh-CN';
    mockInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'load_launcher_settings') {
        return {
          experimental: { enableEmbeddedLlm: false },
          aiConfig: {
            providerType: 'remoteApi',
            remoteBaseUrl: 'https://api.example.com/v1',
            remoteApiKey: 'sk-test',
          },
        };
      }
      if (cmd === 'analyze_crash') {
        listeners.get('ai-analysis-chunk')?.({ payload: 'Analyzing...' });
        return JSON.stringify({
          cause: 'Missing Fabric API',
          solution: 'Install Fabric API',
          actions: [
            { type: 'search-mod', payload: 'fabric-api', label: 'Search' },
            { type: 'switch-java', payload: '', label: 'Java' },
          ],
        });
      }
      if (cmd === 'disable_mod_by_name') {
        return ['bad-mod.jar'];
      }
      return undefined;
    });
  });

  it('runs AI analysis, parses structured JSON result, and navigates on action click', async () => {
    const wrapper = mount(AiAnalysisPanel, {
      props: {
        logContext: 'java.lang.NoClassDefFoundError',
        contextType: 'crash',
        versionId: 'Inst1',
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const button = wrapper.find('button');
    await button.trigger('click');
    await flushPromises();

    expect(mockInvoke).toHaveBeenCalledWith(
      'analyze_crash',
      expect.objectContaining({
        crashLog: 'java.lang.NoClassDefFoundError',
        context_type: 'crash',
      }),
    );
    expect(wrapper.text()).toContain('Missing Fabric API');
    expect(wrapper.text()).toContain('Install Fabric API');
    expect(listeners.has('ai-analysis-chunk')).toBe(false);
    expect(listeners.has('ai-analysis-error')).toBe(false);

    const buttons = wrapper.findAll('button');
    const searchBtn = buttons.find((b) => b.text().includes('fabric-api'));
    expect(searchBtn).toBeDefined();
    await searchBtn!.trigger('click');
    expect(mockPush).toHaveBeenCalledWith({
      path: '/downloads',
      query: { q: 'fabric-api', tab: 'mod', instanceId: 'Inst1' },
    });
  });

  it('shows unconfigured state when remote API credentials are missing', async () => {
    mockInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'load_launcher_settings') {
        return {
          experimental: { enableEmbeddedLlm: false },
          aiConfig: { providerType: 'remoteApi', remoteBaseUrl: '', remoteApiKey: '' },
        };
      }
      return undefined;
    });

    const wrapper = mount(AiAnalysisPanel, {
      props: {
        logContext: 'Crash dump',
        contextType: 'crash',
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const goBtn = wrapper.findAll('button').find((b) => b.text().length > 0);
    expect(goBtn).toBeDefined();
    await goBtn!.trigger('click');
    expect(mockPush).toHaveBeenCalledWith({ path: '/settings', query: { tab: 'ai' } });
  });

  it('handles analyze_crash failure gracefully and cleans up listeners', async () => {
    mockInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'load_launcher_settings') {
        return {
          experimental: { enableEmbeddedLlm: true },
          aiConfig: { providerType: 'embeddedLlm' },
        };
      }
      if (cmd === 'analyze_crash') {
        throw new Error('backend timeout');
      }
      return undefined;
    });

    const wrapper = mount(AiAnalysisPanel, {
      props: {
        logContext: 'Error log',
        contextType: 'task',
        taskId: 'task-1',
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    await wrapper.find('button').trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('backend timeout');
    expect(listeners.has('ai-analysis-chunk')).toBe(false);
    expect(listeners.has('ai-analysis-error')).toBe(false);
  });

  it('reports error when logContext is empty', async () => {
    const wrapper = mount(AiAnalysisPanel, {
      props: {
        logContext: '',
        contextType: 'crash',
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();
    await wrapper.find('button').trigger('click');
    await flushPromises();
    expect(mockInvoke).not.toHaveBeenCalledWith('analyze_crash', expect.anything());
  });
});
