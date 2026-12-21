import { describe, it, expect, vi, beforeEach } from 'vitest';
import { useTaskStore } from './useTaskStore';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { notificationStore } from './useNotificationStore';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn()
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn()
}));

vi.mock('../i18n', () => ({
  default: {
    global: {
      t: (key: string, args?: any) => args ? `${key} ${JSON.stringify(args)}` : key
    }
  }
}));

describe('useTaskStore composable', () => {
  let progressCallback: any;
  let deleteCallback: any;

  beforeEach(() => {
    vi.clearAllMocks();
    notificationStore.notifications.value = [];
  });

  it('initializes tasks and sets up listeners', async () => {
    const mockHistory = [{ id: '1', status: 'Pending', task_type: { Generic: { name: 'Test' } } }];
    vi.mocked(invoke).mockResolvedValueOnce(mockHistory);
    
    vi.mocked(listen).mockImplementation(async (event: string, cb: any) => {
      if (event === 'task-progress-update') progressCallback = cb;
      if (event === 'task-deleted') deleteCallback = cb;
      return () => {};
    });

    const store = useTaskStore();
    // Since it's a module, tasks might not be empty if tests run out of order, 
    // but vitest runs sequentially by default within a file.
    store.tasks.value = [];
    await store.init();

    expect(invoke).toHaveBeenCalledWith('get_task_history');
    expect(listen).toHaveBeenCalledWith('task-progress-update', expect.any(Function));
    expect(listen).toHaveBeenCalledWith('task-deleted', expect.any(Function));
    
    expect(store.tasks.value).toEqual(mockHistory);
    expect(store.activeTaskCount.value).toBe(1);
    
    expect(progressCallback).toBeDefined();
    expect(deleteCallback).toBeDefined();
  });

  it('updates task state and notifications when progress update event is fired', async () => {
    const store = useTaskStore();
    store.tasks.value = []; // Reset state

    // Fire new task event
    const newTask = { id: 'task-1', status: 'Running', task_type: { Generic: { name: 'Download' } } };
    progressCallback({ payload: newTask });

    expect(store.tasks.value[0]).toEqual(newTask);
    expect(notificationStore.notifications.value).toHaveLength(1);
    expect(notificationStore.notifications.value[0].title).toContain('task.startedTitle');

    // Fire task completed event
    const completedTask = { ...newTask, status: 'Completed' };
    progressCallback({ payload: completedTask });

    expect(store.tasks.value[0].status).toBe('Completed');
    expect(store.activeTasks.value).toHaveLength(0);
    // Notification store gets updated
    expect(notificationStore.notifications.value[0].title).toContain('task.completedTitle');
    expect(notificationStore.notifications.value[0].type).toBe('success');
  });

  it('handles task cancellation', async () => {
    const store = useTaskStore();
    const result = await store.cancelTask('task-1');
    
    expect(invoke).toHaveBeenCalledWith('cancel_task', { taskId: 'task-1' });
    expect(result).toBe(true);
  });

  it('returns false when task cancellation fails', async () => {
    const store = useTaskStore();
    vi.mocked(invoke).mockRejectedValueOnce(new Error('Backend rejection'));
    const result = await store.cancelTask('task-fail');
    
    expect(invoke).toHaveBeenCalledWith('cancel_task', { taskId: 'task-fail' });
    expect(result).toBe(false);
  });

  it('removes tasks when task-deleted event fires', async () => {
    const store = useTaskStore();
    store.tasks.value = [{ id: 'task-1', status: 'Completed', task_type: { Generic: { name: 'Test' } } }] as any;
    
    expect(store.tasks.value).toHaveLength(1);
    
    // Simulate delete event
    deleteCallback({ payload: 'task-1' });
    
    expect(store.tasks.value).toHaveLength(0);
  });

  it('updates task state when task fails', async () => {
    const store = useTaskStore();
    store.tasks.value = [];
    
    // Add task
    progressCallback({ payload: { id: 'task-fail', status: 'Running', task_type: { Generic: { name: 'Fail' } } } });
    expect(store.tasks.value).toHaveLength(1);
    
    // Fail task
    progressCallback({ payload: { id: 'task-fail', status: 'Failed', error: 'some error', task_type: { Generic: { name: 'Fail' } } } });
    
    expect(store.tasks.value[0].status).toBe('Failed');
    expect(notificationStore.notifications.value[0].type).toBe('error');
    expect(notificationStore.notifications.value[0].title).toContain('task.failedTitle');
    expect(notificationStore.notifications.value[0].description).toBe('some error');
  });

  it('updates task state when task is cancelled', async () => {
    const store = useTaskStore();
    store.tasks.value = [];
    progressCallback({ payload: { id: 'task-cancel', status: 'Running', task_type: { Generic: { name: 'Cancel' } } } });
    progressCallback({ payload: { id: 'task-cancel', status: 'Cancelled', task_type: { Generic: { name: 'Cancel' } } } });
    
    expect(store.tasks.value[0].status).toBe('Cancelled');
    expect(notificationStore.notifications.value[0].type).toBe('info');
    expect(notificationStore.notifications.value[0].title).toContain('task.cancelledTitle');
  });

  it('updates silently when task is running', async () => {
    const store = useTaskStore();
    store.tasks.value = [];
    // First, add the task as Running (creates the task and started notification)
    progressCallback({ payload: { id: 'task-run', status: 'Running', task_type: { Generic: { name: 'Run' } } } });
    
    const notifLength = notificationStore.notifications.value.length;
    
    // Second, fire the progress update with Running again (triggers silent update)
    progressCallback({ payload: { id: 'task-run', status: 'Running', task_type: { Generic: { name: 'Run' } } } });
    expect(store.tasks.value[0].status).toBe('Running');
    expect(notificationStore.notifications.value).toHaveLength(notifLength);
    expect(notificationStore.notifications.value[0].title).toContain('task.runningTitle');
  });

  it('handles clearHistory', async () => {
    const store = useTaskStore();
    store.tasks.value = [
      { id: '1', status: 'Completed', task_type: { Generic: { name: '1' } } },
      { id: '2', status: 'Running', task_type: { Generic: { name: '2' } } }
    ] as any;
    
    await store.clearHistory();
    expect(invoke).toHaveBeenCalledWith('clear_task_history');
    expect(store.tasks.value).toHaveLength(1);
    expect(store.tasks.value[0].id).toBe('2');
  });

  it('treats Cancelling as active task and preserves it during clearHistory', async () => {
    const store = useTaskStore();
    store.tasks.value = [
      { id: '1', status: 'Completed', task_type: { Generic: { name: '1' } } },
      { id: '2', status: 'Cancelling', task_type: { Generic: { name: '2' } } }
    ] as any;

    expect(store.activeTasks.value).toHaveLength(1);
    expect(store.activeTasks.value[0].id).toBe('2');

    await store.clearHistory();
    expect(invoke).toHaveBeenCalledWith('clear_task_history');
    expect(store.tasks.value).toHaveLength(1);
    expect(store.tasks.value[0].id).toBe('2');
  });

  it('blocks retryTask when task is Cancelling', async () => {
    const store = useTaskStore();
    store.tasks.value = [{ id: 'task-cancelling', status: 'Cancelling', task_type: { Generic: { name: 'Cancelling' } } }] as any;

    await store.retryTask('task-cancelling');
    expect(invoke).not.toHaveBeenCalledWith('retry_task', expect.anything());
    expect(store.tasks.value).toHaveLength(1);
  });

  it('handles forceCancelTask', async () => {
    const store = useTaskStore();
    const result = await store.forceCancelTask('task-force');
    expect(invoke).toHaveBeenCalledWith('force_cancel_task', { taskId: 'task-force' });
    expect(result).toBe(true);
  });

  it('handles retryTask', async () => {
    const store = useTaskStore();
    store.tasks.value = [{ id: 'task-retry', status: 'Failed', task_type: { Generic: { name: 'Retry' } } }] as any;
    
    await store.retryTask('task-retry');
    expect(invoke).toHaveBeenCalledWith('retry_task', { taskId: 'task-retry' });
    expect(store.tasks.value).toHaveLength(0);
  });

  it('handles UI toggles', async () => {
    const store = useTaskStore();
    
    store.isTaskDetailOpen.value = false;
    store.selectedTaskId.value = null;
    
    store.openTaskDetail('detail-1');
    expect(store.isTaskDetailOpen.value).toBe(true);
    expect(store.selectedTaskId.value).toBe('detail-1');
    
    store.closeTaskDetail();
    expect(store.isTaskDetailOpen.value).toBe(false);
    expect(store.selectedTaskId.value).toBeNull();
  });

  it('handles toggleTaskCenter', async () => {
    const store = useTaskStore();
    store.isTaskCenterOpen.value = false;
    store.isTaskDetailOpen.value = true;
    store.tasks.value = [
      { id: 'auto-clear-id', status: 'Completed', auto_clear: true, task_type: { Generic: { name: 'AutoClear' } } }
    ] as any;
    
    await store.toggleTaskCenter();
    expect(store.isTaskCenterOpen.value).toBe(true);
    
    await store.toggleTaskCenter();
    expect(store.isTaskCenterOpen.value).toBe(false);
    expect(store.isTaskDetailOpen.value).toBe(false);
    expect(invoke).toHaveBeenCalledWith('delete_task', { taskId: 'auto-clear-id' });
  });

  it('emits asset refresh event when InstallDatapack completes', async () => {
    const store = useTaskStore();
    store.tasks.value = [];

    const eventSpy = vi.fn();
    globalThis.addEventListener('instance-assets-updated', eventSpy);

    const task = {
      id: 'task-datapack',
      status: 'Completed',
      task_type: { InstallDatapack: { instance_id: 'inst-1', pack_name: 'dp1', project_id: 'p1', source: 's', download_url: 'u', file_id: 'f' } }
    };
    progressCallback({ payload: task });

    expect(eventSpy).toHaveBeenCalled();
    const emittedDetail = eventSpy.mock.calls[0][0].detail;
    expect(emittedDetail).toEqual({ instanceId: 'inst-1', kinds: ['Datapack'] });

    globalThis.removeEventListener('instance-assets-updated', eventSpy);
  });

  it('emits asset refresh event when InstallWorld completes', async () => {
    const store = useTaskStore();
    store.tasks.value = [];

    const eventSpy = vi.fn();
    globalThis.addEventListener('instance-assets-updated', eventSpy);

    const task = {
      id: 'task-world',
      status: 'Completed',
      task_type: { InstallWorld: { instance_id: 'inst-2', pack_name: 'w1', project_id: 'p1', source: 's', download_url: 'u', file_id: 'f' } }
    };
    progressCallback({ payload: task });

    expect(eventSpy).toHaveBeenCalled();
    const emittedDetail = eventSpy.mock.calls[0][0].detail;
    expect(emittedDetail).toEqual({ instanceId: 'inst-2', kinds: ['World'] });

    globalThis.removeEventListener('instance-assets-updated', eventSpy);
  });

  it('emits asset refresh event when InstallPreset fails after partial progress', async () => {
    const store = useTaskStore();
    store.tasks.value = [];

    const eventSpy = vi.fn();
    globalThis.addEventListener('instance-assets-updated', eventSpy);

    const task = {
      id: 'task-preset-fail',
      status: 'Failed',
      task_type: { InstallPreset: { instance_id: 'inst-preset', preset_name: 'MyPreset', asset_type: 'mods' } },
      progress: {
        current: 50,
        total: 100,
        step: 1,
        total_steps: 2,
        sub_tasks: [
          { key: 'm1', name: 'mod 1', status: 'Completed', current: 100, total: 100, weight: 50 },
          { key: 'm2', name: 'mod 2', status: 'Failed', current: 0, total: 100, weight: 50 }
        ]
      }
    };
    progressCallback({ payload: task });

    expect(eventSpy).toHaveBeenCalled();
    const emittedDetail = eventSpy.mock.calls[0][0].detail;
    expect(emittedDetail).toEqual({ instanceId: 'inst-preset', kinds: ['Mod'] });

    globalThis.removeEventListener('instance-assets-updated', eventSpy);
  });

  it('does not emit asset refresh when InstallPreset fails without any progress', async () => {
    const store = useTaskStore();
    store.tasks.value = [];

    const eventSpy = vi.fn();
    globalThis.addEventListener('instance-assets-updated', eventSpy);

    const task = {
      id: 'task-preset-fail-zero',
      status: 'Failed',
      task_type: { InstallPreset: { instance_id: 'inst-preset', preset_name: 'MyPreset', asset_type: 'mods' } },
      progress: {
        current: 0,
        total: 100,
        step: 0,
        total_steps: 2,
        sub_tasks: [
          { key: 'm1', name: 'mod 1', status: 'Pending', current: 0, total: 100, weight: 50 }
        ]
      }
    };
    progressCallback({ payload: task });

    expect(eventSpy).not.toHaveBeenCalled();

    globalThis.removeEventListener('instance-assets-updated', eventSpy);
  });

  it('covers preset asset kinds, Cancelling updates, Cancelled preset refresh, and forceCancelTask error', async () => {
    const store = useTaskStore();
    store.tasks.value = [];

    const emitted: Array<{ instanceId: string; kinds: string[] }> = [];
    const listener = (e: Event) => {
      emitted.push((e as CustomEvent<{ instanceId: string; kinds: string[] }>).detail);
    };
    globalThis.addEventListener('instance-assets-updated', listener);

    try {
      progressCallback({
        payload: {
          id: 'preset-shader',
          status: 'Completed',
          task_type: { InstallPreset: { instance_id: 'i1', preset_name: 'S', asset_type: 'shaderpacks' } },
        },
      });
      progressCallback({
        payload: {
          id: 'preset-res',
          status: 'Completed',
          task_type: { InstallPreset: { instance_id: 'i2', preset_name: 'R', asset_type: 'resourcepacks' } },
        },
      });
      progressCallback({
        payload: {
          id: 'task-cancelling-trans',
          status: 'Running',
          task_type: { Generic: { name: 'G' } },
        },
      });
      progressCallback({
        payload: {
          id: 'task-cancelling-trans',
          status: 'Cancelling',
          task_type: { Generic: { name: 'G' } },
        },
      });
      progressCallback({
        payload: {
          id: 'preset-cancel',
          status: 'Running',
          task_type: { InstallPreset: { instance_id: 'i3', preset_name: 'P', asset_type: 'mods' } },
        },
      });
      progressCallback({
        payload: {
          id: 'preset-cancel',
          status: 'Cancelled',
          progress: { current: 10, total: 100, step: 1, total_steps: 2, sub_tasks: [] },
          task_type: { InstallPreset: { instance_id: 'i3', preset_name: 'P', asset_type: 'mods' } },
        },
      });
      // New task arriving already Failed with preset progress
      progressCallback({
        payload: {
          id: 'preset-new-fail',
          status: 'Failed',
          progress: { current: 20, total: 100, step: 1, total_steps: 2, sub_tasks: [] },
          task_type: { InstallPreset: { instance_id: 'i4', preset_name: 'P2', asset_type: 'mods' } },
        },
      });
      expect(emitted).toEqual([
        { instanceId: 'i1', kinds: ['ShaderPack'] },
        { instanceId: 'i2', kinds: ['ResourcePack'] },
        { instanceId: 'i3', kinds: ['Mod'] },
        { instanceId: 'i4', kinds: ['Mod'] },
      ]);

      vi.mocked(invoke).mockRejectedValueOnce(new Error('force cancel rejected'));
      expect(await store.forceCancelTask('task-force-fail')).toBe(false);
    } finally {
      globalThis.removeEventListener('instance-assets-updated', listener);
    }
  });

  it('merges live progress updates and deletions arriving during init', async () => {
    vi.resetModules();
    const { invoke: freshInvoke } = await import('@tauri-apps/api/core');
    const { listen: freshListen } = await import('@tauri-apps/api/event');
    const { useTaskStore: useFreshTaskStore } = await import('./useTaskStore');

    let onProgress: ((e: { payload: unknown }) => void) | undefined;
    let onDelete: ((e: { payload: string }) => void) | undefined;
    let onInstancesChanged: (() => void) | undefined;

    vi.mocked(freshListen).mockImplementation(async (event: string, cb: unknown) => {
      if (event === 'task-progress-update') onProgress = cb as (e: { payload: unknown }) => void;
      if (event === 'task-deleted') onDelete = cb as (e: { payload: string }) => void;
      if (event === 'instances-changed') onInstancesChanged = cb as () => void;
      return () => {};
    });

    let resolveHistory: (value: unknown) => void = () => {};
    vi.mocked(freshInvoke).mockImplementationOnce(
      () => new Promise((resolve) => { resolveHistory = resolve; }),
    );

    const freshStore = useFreshTaskStore();
    const initPromise = freshStore.init();
    await vi.waitFor(() => {
      expect(onInstancesChanged).toBeDefined();
      expect(vi.mocked(freshInvoke)).toHaveBeenCalledWith('get_task_history');
    });

    // Simulate live events while get_task_history is in flight
    onProgress?.({
      payload: { id: 'newer', status: 'Completed', updated_at: 200, task_type: { Generic: { name: 'Newer' } } },
    });
    onProgress?.({
      payload: { id: 'older', status: 'Running', updated_at: 10, task_type: { Generic: { name: 'Older' } } },
    });
    onProgress?.({
      payload: { id: 'live-only', status: 'Running', updated_at: 50, task_type: { Generic: { name: 'LiveOnly' } } },
    });
    onDelete?.({ payload: 'deleted-during-init' });

    const instancesSpy = vi.fn();
    globalThis.addEventListener('instances-changed', instancesSpy);
    try {
      onInstancesChanged?.();
      expect(instancesSpy).toHaveBeenCalledTimes(1);
    } finally {
      globalThis.removeEventListener('instances-changed', instancesSpy);
    }

    resolveHistory([
      { id: 'newer', status: 'Running', updated_at: 100, task_type: { Generic: { name: 'Newer' } } },
      { id: 'older', status: 'Completed', updated_at: 99, task_type: { Generic: { name: 'Older' } } },
      { id: 'deleted-during-init', status: 'Failed', updated_at: 10, task_type: { Generic: { name: 'Del' } } },
      { id: 'hist-only', status: 'Completed', updated_at: 5, task_type: { Generic: { name: 'HistOnly' } } },
    ]);
    await initPromise;

    const byId = new Map(freshStore.tasks.value.map((t) => [t.id, t]));
    expect(byId.get('newer')?.status).toBe('Completed');
    expect(byId.get('older')?.status).toBe('Completed');
    expect(byId.has('deleted-during-init')).toBe(false);
    expect(byId.has('live-only')).toBe(true);
    expect(byId.has('hist-only')).toBe(true);
  });
});
