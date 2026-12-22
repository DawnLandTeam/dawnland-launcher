import { ref, computed } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { TaskState } from '../types/task';
import { getTaskName } from '../types/task';
import { notificationStore } from './useNotificationStore';
import { emitInstanceAssetsUpdated } from './useFileDrop';
import i18n from '../i18n';
import { createLogger } from '../utils/logger';

const logger = createLogger('useTaskStore');

// Global state
const tasks = ref<TaskState[]>([]);
const isInitialized = ref(false);
const isTaskCenterOpen = ref(false);
const isTaskDetailOpen = ref(false);
const selectedTaskId = ref<string | null>(null);
let initPromise: Promise<void> | null = null;

function resolvePresetAssetKind(assetType: unknown): 'ShaderPack' | 'ResourcePack' | 'Mod' {
  if (assetType === 'shaderpacks') {
    return 'ShaderPack';
  }
  if (assetType === 'resourcepacks') {
    return 'ResourcePack';
  }
  return 'Mod';
}

function refreshTaskAssets(task: TaskState) {
  const tt = task.task_type;
  if ('InstallShaderpack' in tt && tt.InstallShaderpack.instance_id) {
    emitInstanceAssetsUpdated(tt.InstallShaderpack.instance_id, ['ShaderPack']);
  } else if ('InstallResourcepack' in tt && tt.InstallResourcepack.instance_id) {
    emitInstanceAssetsUpdated(tt.InstallResourcepack.instance_id, ['ResourcePack']);
  } else if ('InstallMod' in tt && tt.InstallMod.instance_id) {
    emitInstanceAssetsUpdated(tt.InstallMod.instance_id, ['Mod']);
  } else if ('InstallDatapack' in tt && tt.InstallDatapack.instance_id) {
    emitInstanceAssetsUpdated(tt.InstallDatapack.instance_id, ['Datapack']);
  } else if ('InstallWorld' in tt && tt.InstallWorld.instance_id) {
    emitInstanceAssetsUpdated(tt.InstallWorld.instance_id, ['World']);
  } else if ('InstallPreset' in tt && tt.InstallPreset.instance_id) {
    const assetType = (tt.InstallPreset as { asset_type?: unknown }).asset_type;
    emitInstanceAssetsUpdated(tt.InstallPreset.instance_id, [resolvePresetAssetKind(assetType)]);
  }
}

function shouldRefreshFailedPreset(task: TaskState): boolean {
  const tt = task.task_type;
  if (!('InstallPreset' in tt) || !tt.InstallPreset.instance_id) {
    return false;
  }
  const subTasks = task.progress?.sub_tasks;
  if (Array.isArray(subTasks) && subTasks.length > 0) {
    return subTasks.some(st => st.status === 'Completed');
  }
  return (task.progress?.current ?? 0) > 0 || (task.progress?.step ?? 0) > 0;
}

function notifyExistingTaskStatusChange(updatedTask: TaskState): void {
  const taskName = getTaskName(updatedTask.task_type);
  if (updatedTask.status === 'Failed') {
    const title = i18n.global.t('task.failedTitle', { name: taskName });
    const desc = updatedTask.error || i18n.global.t('task.failedDesc');
    notificationStore.updateNotification(updatedTask.id, {
      title,
      description: desc,
      type: 'error',
      isPopup: true,
      status: 'unread',
      transient: false
    });
    if (shouldRefreshFailedPreset(updatedTask)) {
      refreshTaskAssets(updatedTask);
    }
    return;
  }
  if (updatedTask.status === 'Completed') {
    const title = i18n.global.t('task.completedTitle', { name: taskName }) || `Completed: ${taskName}`;
    const desc = i18n.global.t('task.completedDesc');
    const isTransient = 'InstallMod' in updatedTask.task_type || 'InstallResourcepack' in updatedTask.task_type;
    notificationStore.updateNotification(updatedTask.id, {
      title,
      description: desc,
      type: 'success',
      isPopup: true,
      status: 'unread',
      transient: isTransient
    });
    refreshTaskAssets(updatedTask);
    return;
  }
  if (updatedTask.status === 'Cancelled') {
    const title = i18n.global.t('task.cancelledTitle', { name: taskName }) || 'Task Cancelled';
    notificationStore.updateNotification(updatedTask.id, {
      title,
      description: '',
      type: 'info',
      isPopup: true,
      status: 'unread',
      transient: false
    });
    if (shouldRefreshFailedPreset(updatedTask)) {
      refreshTaskAssets(updatedTask);
    }
    return;
  }
  if (updatedTask.status === 'Cancelling') {
    const title = i18n.global.t('task.cancellingTitle', { name: taskName }) || `Cancelling: ${taskName}`;
    notificationStore.updateNotification(updatedTask.id, {
      title,
      description: i18n.global.t('task.cancellingDesc', 'Safely terminating task processes...'),
      type: 'info',
      isPopup: false,
      status: 'read'
    });
  }
}

function handleNewTaskNotification(updatedTask: TaskState): void {
  const taskName = getTaskName(updatedTask.task_type);
  if (updatedTask.status === 'Completed') {
    const title = i18n.global.t('task.completedTitle', { name: taskName }) || `Completed: ${taskName}`;
    const desc = i18n.global.t('task.completedDesc');
    const isTransient = 'InstallMod' in updatedTask.task_type || 'InstallResourcepack' in updatedTask.task_type;
    notificationStore.addNotification({
      id: updatedTask.id,
      title,
      description: desc,
      type: 'success',
      isPopup: true,
      duration: 3000,
      transient: isTransient
    });
    refreshTaskAssets(updatedTask);
    return;
  }
  if (updatedTask.status === 'Failed') {
    const title = i18n.global.t('task.failedTitle', { name: taskName });
    const desc = updatedTask.error || i18n.global.t('task.failedDesc');
    notificationStore.addNotification({
      id: updatedTask.id,
      title,
      description: desc,
      type: 'error',
      isPopup: true,
      duration: 3000,
      transient: false
    });
    if (shouldRefreshFailedPreset(updatedTask)) {
      refreshTaskAssets(updatedTask);
    }
    return;
  }
  const title = i18n.global.t('task.startedTitle', { name: taskName }) || `Task Started: ${taskName}`;
  notificationStore.addNotification({
    id: updatedTask.id,
    title,
    description: '',
    type: 'info',
    isPopup: true,
    duration: 3000,
    transient: false
  });
}

function applyTaskProgressUpdate(updatedTask: TaskState): void {
  const index = tasks.value.findIndex(t => t.id === updatedTask.id);
  if (index === -1) {
    tasks.value.unshift(updatedTask);
    globalThis.dispatchEvent(new CustomEvent('task-added', { detail: updatedTask }));
    handleNewTaskNotification(updatedTask);
    return;
  }

  const oldStatus = tasks.value[index].status;
  tasks.value[index] = updatedTask;

  if (oldStatus !== updatedTask.status) {
    globalThis.dispatchEvent(new CustomEvent('task-status-changed', { detail: updatedTask }));
    notifyExistingTaskStatusChange(updatedTask);
  } else if (updatedTask.status === 'Running') {
    notificationStore.updateNotification(updatedTask.id, {
      title: i18n.global.t('task.runningTitle', { name: getTaskName(updatedTask.task_type) }) || `Running: ${getTaskName(updatedTask.task_type)}`,
      description: '',
      type: 'info'
    });
  }
}

function removeDeletedTask(deletedId: string, deletedDuringInit: Set<string>): void {
  deletedDuringInit.add(deletedId);
  tasks.value = tasks.value.filter(t => t.id !== deletedId);
}

function mergeTaskHistory(history: TaskState[], deletedDuringInit: Set<string>): void {
  if (tasks.value.length === 0) {
    tasks.value = history.filter(t => !deletedDuringInit.has(t.id));
    return;
  }
  const currentTasksMap = new Map(tasks.value.map(t => [t.id, t]));
  const merged: TaskState[] = [];
  for (const histTask of history) {
    if (deletedDuringInit.has(histTask.id)) {
      continue;
    }
    const current = currentTasksMap.get(histTask.id);
    if (current) {
      merged.push(current.updated_at >= histTask.updated_at ? current : histTask);
      currentTasksMap.delete(histTask.id);
    } else {
      merged.push(histTask);
    }
  }
  for (const remaining of currentTasksMap.values()) {
    merged.unshift(remaining);
  }
  tasks.value = merged;
}

async function forceCancelTask(id: string): Promise<boolean> {
  try {
    await invoke('force_cancel_task', { taskId: id });
    return true;
  } catch (e) {
    logger.withTask(id).error('Failed to force cancel task:', e);
    return false;
  }
}

// Init task history from backend
async function init() {
  if (isInitialized.value) return;
  if (initPromise !== null) return initPromise;

  initPromise = (async () => {
    try {
      const deletedDuringInit = new Set<string>();

      // Register listeners before fetching task history to prevent missing completions
      await listen<TaskState>('task-progress-update', (event) => {
        applyTaskProgressUpdate(event.payload);
      });

      // Listen for task deletions
      await listen<string>('task-deleted', (event) => {
        removeDeletedTask(event.payload, deletedDuringInit);
      });

      // Listen for instance state or config changes after tasks end
      await listen('instances-changed', () => {
        globalThis.dispatchEvent(new CustomEvent('instances-changed'));
      });

      const history = await invoke<TaskState[]>('get_task_history');
      mergeTaskHistory(history, deletedDuringInit);

      isInitialized.value = true;
    } catch (e) {
      logger.error('Failed to initialize task store:', e);
    } finally {
      initPromise = null;
    }
  })();

  return initPromise;
}

export function useTaskStore() {

  const activeTasks = computed(() => {
    return tasks.value.filter(t => t.status === 'Pending' || t.status === 'Running' || t.status === 'Paused' || t.status === 'Cancelling');
  });

  const hasActiveTasks = computed(() => activeTasks.value.length > 0);

  // Computed properties for UI stats
  const activeTaskCount = computed(() => activeTasks.value.length);

  const processingCancels = new Set<string>();

  async function cancelTask(id: string): Promise<boolean> {
    if (processingCancels.has(id)) return false;
    const task = tasks.value.find(t => t.id === id);
    if (task?.status === 'Cancelling') return true;
    
    try {
      processingCancels.add(id);
      await invoke('cancel_task', { taskId: id });
      return true;
    } catch (e) {
      logger.withTask(id).error('Failed to cancel task:', e);
      return false;
    } finally {
      processingCancels.delete(id);
    }
  }

  async function clearHistory() {
    try {
      await invoke('clear_task_history');
      tasks.value = tasks.value.filter(t => t.status === 'Pending' || t.status === 'Running' || t.status === 'Paused' || t.status === 'Cancelling');
    } catch (e) {
      logger.error('Failed to clear task history:', e);
    }
  }

  const processingRetries = new Set<string>();

  async function retryTask(id: string) {
    if (processingRetries.has(id)) return;
    const task = tasks.value.find(t => t.id === id);
    if (task && (task.status === 'Pending' || task.status === 'Running' || task.status === 'Cancelling' || task.status === 'Paused')) {
      logger.withTask(id).warn('Cannot retry an active or cancelling task:', id);
      return;
    }
    
    try {
      processingRetries.add(id);
      await invoke('retry_task', { taskId: id });
      // Remove the old task from frontend state so it gets replaced cleanly
      tasks.value = tasks.value.filter(t => t.id !== id);
    } catch (e) {
      logger.withTask(id).error('Failed to retry task:', e);
    } finally {
      processingRetries.delete(id);
    }
  }

  async function toggleTaskCenter() {
    isTaskCenterOpen.value = !isTaskCenterOpen.value;
    if (!isTaskCenterOpen.value) {
      closeTaskDetail();
      
      const tasksToClear = tasks.value.filter(t => t.auto_clear && t.status === 'Completed');
      await Promise.all(
        tasksToClear.map(async (t) => {
          try {
            await invoke('delete_task', { taskId: t.id });
          } catch (e) {
            logger.withTask(t.id).error('Failed to auto-clear task', e);
          }
        }),
      );
    }
  }

  function openTaskDetail(id: string) {
    selectedTaskId.value = id;
    isTaskDetailOpen.value = true;
  }

  function closeTaskDetail() {
    selectedTaskId.value = null;
    isTaskDetailOpen.value = false;
  }

  return {
    tasks,
    activeTasks,
    hasActiveTasks,
    activeTaskCount,
    isTaskCenterOpen,
    isTaskDetailOpen,
    selectedTaskId,
    init,
    cancelTask,
    forceCancelTask,
    retryTask,
    clearHistory,
    toggleTaskCenter,
    openTaskDetail,
    closeTaskDetail,
  };
}
