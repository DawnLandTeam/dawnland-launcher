export type TaskType = 
  | { InstallVanilla: { version_id: string; version_json_url: string; custom_instance_name?: string; is_dependency?: boolean } }
  | { InstallForge: { mc_version: string; loader_version: string; loader_type: string; custom_instance_name: string; is_dependency?: boolean } }
  | { InstallFabric: { mc_version: string; fabric_version: string; custom_instance_name: string; is_dependency?: boolean } }
  | { InstallModpack: { zip_path: string; instance_name: string; is_update: boolean; project_id?: string | null; server_id?: string | null; pack_version_id?: string | null; pack_file_name?: string | null } }
  | { InstallOnlineModpack: { url: string; instance_name: string; is_update: boolean; project_id?: string | null; server_id?: string | null; pack_version_id?: string | null; pack_file_name?: string | null } }
  | { InstallMod: { source: string; project_id: string; mod_name: string; instance_id: string; target_dir: string; download_url: string; file_id: string; keep_both: boolean; fail_on_duplicate?: boolean } }
  | { InstallResourcepack: { source: string; project_id: string; pack_name: string; instance_id?: string | null; target_dir?: string | null; download_url: string; file_id: string; } }
  | { InstallShaderpack: { source: string; project_id: string; pack_name: string; instance_id?: string | null; target_dir?: string | null; download_url: string; file_id: string; } }
  | { InstallWorld: { source: string; project_id: string; pack_name: string; instance_id?: string | null; target_dir?: string | null; download_url: string; file_id: string; } }
  | { InstallDatapack: { source: string; project_id: string; pack_name: string; instance_id?: string | null; target_dir?: string | null; download_url: string; file_id: string; } }
  | { InstallPreset: { preset_name: string; asset_type?: string; instance_id: string; } }
  | { InstallLoaderToInstance: { instance_id: string; mc_version: string; loader_type: string; loader_version: string } }
  | { SwitchInstanceLoaderVersion: { instance_id: string; mc_version: string; loader_type: string; old_loader_version?: string | null; new_loader_version: string } }
  | { UninstallInstanceLoader: { instance_id: string; mc_version: string; old_loader_type: string; mod_handling_mode?: string | null } }
  | { Generic: { name: string } };

export type TaskStatus = 
  | 'Pending'
  | 'Running'
  | 'Paused'
  | 'Cancelling'
  | 'Completed'
  | 'Failed'
  | 'Cancelled';

export function isTaskActive(status: TaskStatus): boolean {
  return status === 'Pending' || status === 'Running' || status === 'Paused' || status === 'Cancelling';
}

export function isTaskCancelling(status: TaskStatus): boolean {
  return status === 'Cancelling';
}

export function isTaskTerminal(status: TaskStatus): boolean {
  return status === 'Completed' || status === 'Failed' || status === 'Cancelled';
}

export interface TaskProgress {
  current: number;
  total: number;
  step: number;
  total_steps: number;
  detail: string;
  speed: number;
  remaining_files: number;
  sub_tasks: SubTaskState[];
}

export interface SubTaskState {
  key: string;
  name: string;
  status: TaskStatus;
  current: number;
  total: number;
  weight: number;
}

export interface TaskState {
  id: string;
  task_type: TaskType;
  status: TaskStatus;
  progress: TaskProgress;
  error: string | null;
  created_at: number;
  updated_at: number;
  auto_clear: boolean;
}

import i18n from '../i18n';

export function getTaskName(taskType: TaskType): string {
  const t = i18n.global.t;
  if ('InstallVanilla' in taskType) return t('task.installVanilla', { version: taskType.InstallVanilla.custom_instance_name || taskType.InstallVanilla.version_id });
  if ('InstallForge' in taskType) return t('task.installLoader', { loader: taskType.InstallForge.loader_type, version: taskType.InstallForge.mc_version });
  if ('InstallFabric' in taskType) return t('task.installLoader', { loader: 'Fabric', version: taskType.InstallFabric.mc_version });
  if ('InstallModpack' in taskType) return t('task.installModpack', { name: taskType.InstallModpack.instance_name });
  if ('InstallOnlineModpack' in taskType) return t('task.downloadModpack', { name: taskType.InstallOnlineModpack.instance_name });
  if ('InstallMod' in taskType) return t('task.installMod', { name: taskType.InstallMod.mod_name });
  if ('InstallResourcepack' in taskType) return t('task.installResourcepack', { name: taskType.InstallResourcepack.pack_name });
  if ('InstallShaderpack' in taskType) return t('task.installShaderpack', { name: taskType.InstallShaderpack.pack_name });
  if ('InstallWorld' in taskType) return t('task.installWorld', { name: taskType.InstallWorld.pack_name });
  if ('InstallDatapack' in taskType) return t('task.installDatapack', { name: taskType.InstallDatapack.pack_name });
  if ('InstallPreset' in taskType) return t('task.installPreset', { name: taskType.InstallPreset.preset_name });
  if ('InstallLoaderToInstance' in taskType) return t('task.installLoaderToInstance', { loader: taskType.InstallLoaderToInstance.loader_type, version: taskType.InstallLoaderToInstance.loader_version, instance: taskType.InstallLoaderToInstance.instance_id });
  if ('SwitchInstanceLoaderVersion' in taskType) return t('task.switchInstanceLoaderVersion', { loader: taskType.SwitchInstanceLoaderVersion.loader_type, version: taskType.SwitchInstanceLoaderVersion.new_loader_version, instance: taskType.SwitchInstanceLoaderVersion.instance_id });
  if ('UninstallInstanceLoader' in taskType) return t('task.uninstallInstanceLoader', { loader: taskType.UninstallInstanceLoader.old_loader_type, instance: taskType.UninstallInstanceLoader.instance_id });
  if ('Generic' in taskType) return taskType.Generic.name;
  return t('task.unknown');
}

export interface TaskTargetRoute {
  path: string;
  query?: Record<string, string>;
}

export interface TaskDetailRouteContext {
  isModpackTaskDismissed?: (taskId: string) => boolean;
  isTrackedDownloadsModpackTask?: (taskId: string) => boolean;
  isTrackedInstanceUpdateTask?: (instanceName: string, taskId: string) => boolean;
  isInstanceTaskDismissed?: (taskId: string) => boolean;
  isTrackedInstanceInstallTask?: (taskId: string) => boolean;
}

export function isModpackTask(taskType: TaskType): boolean {
  return 'InstallModpack' in taskType || 'InstallOnlineModpack' in taskType;
}

export function isModpackUpdateTask(taskType: TaskType): boolean {
  if ('InstallModpack' in taskType) {
    return taskType.InstallModpack.is_update;
  }
  if ('InstallOnlineModpack' in taskType) {
    return taskType.InstallOnlineModpack.is_update;
  }
  return false;
}

export function getModpackTaskInstanceName(taskType: TaskType): string | null {
  if ('InstallModpack' in taskType) {
    return taskType.InstallModpack.instance_name;
  }
  if ('InstallOnlineModpack' in taskType) {
    return taskType.InstallOnlineModpack.instance_name;
  }
  return null;
}

export function isInstanceInstallTask(taskType: TaskType): boolean {
  return 'InstallVanilla' in taskType || 'InstallForge' in taskType || 'InstallFabric' in taskType;
}

export function isDependencyInstanceInstallTask(taskType: TaskType): boolean {
  if ('InstallVanilla' in taskType) {
    return Boolean(taskType.InstallVanilla.is_dependency);
  }
  if ('InstallForge' in taskType) {
    return Boolean(taskType.InstallForge.is_dependency);
  }
  if ('InstallFabric' in taskType) {
    return Boolean(taskType.InstallFabric.is_dependency);
  }
  return false;
}

function getModpackTargetRoute(taskType: TaskType): TaskTargetRoute | null {
  const instanceName = getModpackTaskInstanceName(taskType);
  if (!instanceName) return null;

  if (isModpackUpdateTask(taskType)) {
    return {
      path: `/instances/${encodeURIComponent(instanceName)}`,
      query: { tab: 'update_modpack' }
    };
  }
  return {
    path: '/downloads',
    query: { tab: 'modpack' }
  };
}

type TaskDetailSummary = Pick<TaskState, 'id' | 'status' | 'task_type'>;

function isActiveOrTracked(status: TaskStatus, isTracked: boolean): boolean {
  return isTaskActive(status) || (isTaskTerminal(status) && isTracked);
}

function resolveModpackDetailRoute(
  task: TaskDetailSummary,
  context: TaskDetailRouteContext,
): TaskTargetRoute | null {
  const { task_type: taskType, status, id } = task;
  if (context.isModpackTaskDismissed?.(id)) {
    return null;
  }
  const instanceName = getModpackTaskInstanceName(taskType);
  if (!instanceName) return null;

  const isTracked = isModpackUpdateTask(taskType)
    ? Boolean(context.isTrackedInstanceUpdateTask?.(instanceName, id))
    : Boolean(context.isTrackedDownloadsModpackTask?.(id));

  return isActiveOrTracked(status, isTracked) ? getModpackTargetRoute(taskType) : null;
}

function resolveInstanceInstallDetailRoute(
  task: TaskDetailSummary,
  context: TaskDetailRouteContext,
): TaskTargetRoute | null {
  const { task_type: taskType, status, id } = task;
  if (isDependencyInstanceInstallTask(taskType) || context.isInstanceTaskDismissed?.(id)) {
    return null;
  }
  const isTracked = Boolean(context.isTrackedInstanceInstallTask?.(id));
  if (!isActiveOrTracked(status, isTracked)) {
    return null;
  }
  return {
    path: '/downloads',
    query: { tab: 'instance', task_id: id },
  };
}

/**
 * Resolves the target route only for tasks that have an in-app task detail view
 * and are currently active or still restorable (not dismissed).
 */
export function getTaskDetailRoute(
  task: TaskDetailSummary,
  context: TaskDetailRouteContext = {},
): TaskTargetRoute | null {
  if (isModpackTask(task.task_type)) {
    return resolveModpackDetailRoute(task, context);
  }
  if (isInstanceInstallTask(task.task_type)) {
    return resolveInstanceInstallDetailRoute(task, context);
  }
  return null;
}

function buildInstanceTabRoute(instanceId: string, tab: string): TaskTargetRoute {
  return {
    path: `/instances/${encodeURIComponent(instanceId)}`,
    query: { tab },
  };
}

function resolveInstanceScopedTaskRoute(taskType: TaskType): TaskTargetRoute | null {
  if ('InstallMod' in taskType) {
    return buildInstanceTabRoute(taskType.InstallMod.instance_id, 'mods');
  }
  const assetRoutes: Array<{ active: boolean; instanceId?: string | null; tab: string }> = [
    { active: 'InstallResourcepack' in taskType, instanceId: 'InstallResourcepack' in taskType ? taskType.InstallResourcepack.instance_id : null, tab: 'resourcepacks' },
    { active: 'InstallShaderpack' in taskType, instanceId: 'InstallShaderpack' in taskType ? taskType.InstallShaderpack.instance_id : null, tab: 'shaders' },
    { active: 'InstallDatapack' in taskType, instanceId: 'InstallDatapack' in taskType ? taskType.InstallDatapack.instance_id : null, tab: 'datapacks' },
    { active: 'InstallWorld' in taskType, instanceId: 'InstallWorld' in taskType ? taskType.InstallWorld.instance_id : null, tab: 'worlds' },
    { active: 'InstallLoaderToInstance' in taskType, instanceId: 'InstallLoaderToInstance' in taskType ? taskType.InstallLoaderToInstance.instance_id : null, tab: 'settings' },
    { active: 'SwitchInstanceLoaderVersion' in taskType, instanceId: 'SwitchInstanceLoaderVersion' in taskType ? taskType.SwitchInstanceLoaderVersion.instance_id : null, tab: 'settings' },
    { active: 'UninstallInstanceLoader' in taskType, instanceId: 'UninstallInstanceLoader' in taskType ? taskType.UninstallInstanceLoader.instance_id : null, tab: 'settings' },
  ];
  const matched = assetRoutes.find((entry) => entry.active && entry.instanceId);
  return matched?.instanceId ? buildInstanceTabRoute(matched.instanceId, matched.tab) : null;
}

export function getTaskTargetRoute(taskType: TaskType): TaskTargetRoute | null {
  if (isModpackTask(taskType)) {
    return getModpackTargetRoute(taskType);
  }
  if ('InstallVanilla' in taskType) {
    return {
      path: '/downloads',
      query: { tab: 'instance', install_version: taskType.InstallVanilla.version_id },
    };
  }
  if ('InstallForge' in taskType) {
    return {
      path: '/downloads',
      query: { tab: 'instance', install_version: taskType.InstallForge.mc_version, install_loader: 'forge' },
    };
  }
  if ('InstallFabric' in taskType) {
    return {
      path: '/downloads',
      query: { tab: 'instance', install_version: taskType.InstallFabric.mc_version, install_loader: 'fabric' },
    };
  }
  return resolveInstanceScopedTaskRoute(taskType);
}

export function formatTaskErrorMessage(
  error: string | null | undefined,
  t: (key: string, defaultMsg?: string) => string
): string {
  if (!error) return "";
  if (error === 'Task cancelled' || error.includes('cancelled by user')) {
    return t('task.cancelledError', 'Task was cancelled');
  }
  if (error.includes('GAME_IS_RUNNING')) {
    return t('modpack.instanceRunningWarning', 'The instance is currently running. Please close the game first.');
  }
  return error;
}
