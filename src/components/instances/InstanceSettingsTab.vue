<script setup lang="ts">
import { ref, computed, watch } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { useI18n } from 'vue-i18n';
import { Save, FolderOpen, Puzzle, Box, Sparkles, Globe, Download, ArrowUpDown, Trash2, Clock, Play, Hash } from '@lucide/vue';
import DInput from '../ui/DInput.vue';
import DSelect from '../ui/DSelect.vue';
import DButton from '../ui/DButton.vue';
import ModLoaderInstallDialog from './ModLoaderInstallDialog.vue';
import ModLoaderUninstallDialog from './ModLoaderUninstallDialog.vue';
import { useInstances } from '../../composables/useInstances';
import { useStatistics, type InstanceStats } from '../../composables/useStatistics';
import { getErrorMessage } from '../../utils/error';
import { repairingInstances, isInstanceActive } from '../../composables/useLaunchState';
import { toast } from '../../composables/useToast';
import { createLogger } from '../../utils/logger';

const logger = createLogger('InstanceSettingsTab');

const props = defineProps<{
  instanceId: string;
  instance?: any;
}>();

const { t } = useI18n();

interface InstanceConfig {
  javaPath?: string;
  maxMemory?: number;
  jvmArgsExtra?: string[];
  jvmTunerMode?: string;
  windowWidth?: number;
  windowHeight?: number;
  windowBehavior?: string;
  showGameLog?: boolean;
  enablePrelaunchCheck?: boolean;
}

interface JvmTuningPreview {
  mode: string;
  enabled: boolean;
  globalEnabled: boolean;
  profile: string;
  args: string[];
  javaMajor: number;
}

interface SystemMemoryInfo {
  totalMb: number;
  recommendedMaxMb: number;
}

const quickFolders = [
  { id: '', labelKey: 'folderInstance', fallback: 'Instance Root', icon: FolderOpen },
  { id: 'mods', labelKey: 'folderMods', fallback: 'Mods', icon: Puzzle },
  { id: 'resourcepacks', labelKey: 'folderResourcepacks', fallback: 'Resourcepacks', icon: Box },
  { id: 'shaderpacks', labelKey: 'folderShaderpacks', fallback: 'Shaderpacks', icon: Sparkles },
  { id: 'saves', labelKey: 'folderSaves', fallback: 'Worlds', icon: Globe },
];

interface JavaInfo {
  path: string;
  majorVersion: number;
  versionString: string;
  vendor: string;
  is64Bit: boolean;
  isOpenJ9: boolean;
  isGraalvm: boolean;
}

const settingsConfig = ref<InstanceConfig>({
  javaPath: '',
  maxMemory: 4096,
  jvmArgsExtra: [],
  jvmTunerMode: 'followGlobal',
  windowWidth: 1280,
  windowHeight: 720,
  windowBehavior: 'keep',
  showGameLog: false,
  enablePrelaunchCheck: true,
});

const useGlobalMemory = ref(true);
const globalMaxMemory = ref(4096);
const systemMemory = ref<SystemMemoryInfo>({
  totalMb: 8192,
  recommendedMaxMb: 4096,
});
const installedJavas = ref<JavaInfo[]>([]);
const isLoadingConfig = ref(false);
const isSavingConfig = ref(false);
const jvmTuningPreview = ref<JvmTuningPreview | null>(null);
const jvmArgsExtraText = ref('');
const { fetchInstanceStats } = useStatistics();
const instanceStats = ref<InstanceStats | null>(null);

function formatStatsPlayTime(seconds: number): string {
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  return `${h}h ${m}m`;
}

const isSettingsInstanceRunning = computed(() => {
  return isInstanceActive(props.instanceId) ||

         repairingInstances.value.has(props.instanceId);
});

const windowBehaviorOptions = computed(() => [
  { label: t('instances.settingsDialog.keepVisible'), value: 'keep' },
  { label: t('instances.settingsDialog.hideLauncher'), value: 'hide' },
  { label: t('instances.settingsDialog.minimizeTaskbar'), value: 'minimize' }
]);

const resolutionPresets = [
  { width: 854, height: 480 },
  { width: 1280, height: 720, isDefault: true },
  { width: 1366, height: 768 },
  { width: 1600, height: 900 },
  { width: 1920, height: 1080 },
  { width: 2560, height: 1440 },
];

const resolutionPresetOptions = computed(() => [
  ...resolutionPresets.map((preset) => ({
    label: preset.isDefault
      ? `${preset.width} × ${preset.height} (${t('instances.settingsDialog.resolutionDefault', 'Default')})`
      : `${preset.width} × ${preset.height}`,
    value: `${preset.width}x${preset.height}`,
  })),
  { label: t('instances.settingsDialog.resolutionCustom', 'Custom'), value: 'custom' },
]);

const MAX_WINDOW_DIMENSION = 4294967295;
const selectedResolutionPreset = ref<string>('1280x720');

function sanitizeWindowDimension(value: unknown, fallback: number): number {
  const num = Number(value);
  if (!Number.isFinite(num) || num <= 0) {
    return fallback;
  }
  return Math.min(Math.round(num), MAX_WINDOW_DIMENSION);
}

function resolveResolutionPreset(w: number, h: number): string {
  const matched = resolutionPresets.find((p) => p.width === w && p.height === h);
  return matched ? `${matched.width}x${matched.height}` : 'custom';
}

function handleResolutionPresetChange(val: string | number) {
  const str = String(val);
  selectedResolutionPreset.value = str;
  if (str === 'custom') return;
  const [wStr, hStr] = str.split('x');
  const w = Number.parseInt(wStr, 10);
  const h = Number.parseInt(hStr, 10);
  if (w > 0 && h > 0) {
    settingsConfig.value.windowWidth = w;
    settingsConfig.value.windowHeight = h;
  }
}

function handleWidthInput(val: string) {
  const num = Number(val);
  settingsConfig.value.windowWidth = Number.isFinite(num) && num > 0
    ? Math.min(Math.round(num), MAX_WINDOW_DIMENSION)
    : 0;
  selectedResolutionPreset.value = 'custom';
}

function handleHeightInput(val: string) {
  const num = Number(val);
  settingsConfig.value.windowHeight = Number.isFinite(num) && num > 0
    ? Math.min(Math.round(num), MAX_WINDOW_DIMENSION)
    : 0;
  selectedResolutionPreset.value = 'custom';
}

const javaPathOptions = computed(() => [
  { label: t('instances.settingsDialog.defaultAuto'), value: '' },
  ...installedJavas.value.map((java) => {
    let runtimeKind = 'HotSpot';
    if (java.isOpenJ9) runtimeKind = 'OpenJ9';
    else if (java.isGraalvm) runtimeKind = 'GraalVM';
    return {
      label: `Java ${java.majorVersion} (${java.vendor}) [${runtimeKind}] - ${java.versionString}`,
      value: java.path,
    };
  })
]);

const jvmTunerModeOptions = computed(() => [
  { label: t('instances.settingsDialog.jvmTunerFollowGlobal', 'Follow global setting'), value: 'followGlobal' },
  { label: t('instances.settingsDialog.jvmTunerOn', 'Force enabled'), value: 'on' },
  { label: t('instances.settingsDialog.jvmTunerOff', 'Force disabled'), value: 'off' },
]);

function jvmTunerProfileLabel(profile: string): string {
  const keyByProfile: Record<string, string> = {
    generationalZgc: 'instances.settingsDialog.jvmTunerProfileGenerationalZgc',
    g1Large: 'instances.settingsDialog.jvmTunerProfileG1Large',
    g1Small: 'instances.settingsDialog.jvmTunerProfileG1Small',
    skipped: 'instances.settingsDialog.jvmTunerProfileSkipped',
  };
  const key = keyByProfile[profile];
  return key ? t(key) : profile;
}

function parseJvmArgs(input: string): string[] {
  const args: string[] = [];
  let current = '';
  let inSingle = false;
  let inDouble = false;
  let hasToken = false;

  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (ch === '\\' && i + 1 < input.length) {
      const next = input[i + 1];
      if (
        (!inSingle && !inDouble && /\s/.test(next)) ||
        (!inSingle && next === '"') ||
        (!inDouble && next === "'") ||
        next === '\\'
      ) {
        current += next;
        hasToken = true;
        i++;
        continue;
      }
    }
    if (ch === '"' && !inSingle) {
      inDouble = !inDouble;
      hasToken = true;
      continue;
    }
    if (ch === "'" && !inDouble) {
      inSingle = !inSingle;
      hasToken = true;
      continue;
    }
    if (!inSingle && !inDouble && /\s/.test(ch)) {
      if (hasToken) {
        args.push(current);
        current = '';
        hasToken = false;
      }
      continue;
    }
    current += ch;
    hasToken = true;
  }

  if (hasToken) {
    args.push(current);
  }
  return args;
}

function formatJvmArgs(args: string[]): string {
  return args
    .map((arg) => {
      if (/[\s"']/.test(arg)) {
        const escaped = arg.replace(/[\\"]/g, String.raw`\$&`);
        return `"${escaped}"`;
      }
      return arg;
    })
    .join('\n');
}

let previewRequestSeq = 0;

async function loadTuningPreview() {
  if (!props.instanceId) return;
  const requestId = ++previewRequestSeq;
  const requestedInstanceId = props.instanceId;
  const requestedMode = settingsConfig.value.jvmTunerMode || 'followGlobal';
  const requestedJavaPath = settingsConfig.value.javaPath || '';
  const requestedUseGlobalMemory = useGlobalMemory.value;
  const requestedMaxMemory = requestedUseGlobalMemory
    ? null
    : (settingsConfig.value.maxMemory || null);
  const requestedExtraArgs = parseJvmArgs(jvmArgsExtraText.value);

  try {
    const preview = await invoke<JvmTuningPreview>('get_jvm_tuning_preview', {
      versionId: requestedInstanceId,
      javaPath: requestedJavaPath,
      maxMemory: requestedMaxMemory,
      useGlobalMemory: requestedUseGlobalMemory,
      jvmTunerMode: requestedMode,
      jvmArgsExtra: requestedExtraArgs,
    });
    if (
      requestId !== previewRequestSeq ||
      props.instanceId !== requestedInstanceId ||
      (settingsConfig.value.jvmTunerMode || 'followGlobal') !== requestedMode
    ) {
      return;
    }
    jvmTuningPreview.value = preview;
  } catch (e) {
    if (requestId !== previewRequestSeq || props.instanceId !== requestedInstanceId) {
      return;
    }
    logger.error('Failed to load JVM tuning preview:', e);
    jvmTuningPreview.value = null;
  }
}

watch(
  [
    () => settingsConfig.value.jvmTunerMode,
    () => settingsConfig.value.javaPath,
    () => settingsConfig.value.maxMemory,
    useGlobalMemory,
    jvmArgsExtraText,
  ],
  () => {
    loadTuningPreview();
  }
);

let loadDataRequestSeq = 0;

function isActiveLoadRequest(requestId: number, requestedInstanceId: string): boolean {
  return requestId === loadDataRequestSeq && props.instanceId === requestedInstanceId;
}

async function loadMemoryAndGlobalSettings(requestId: number, requestedInstanceId: string): Promise<void> {
  try {
    const memInfo = await invoke<SystemMemoryInfo>('get_system_memory');
    if (!isActiveLoadRequest(requestId, requestedInstanceId)) return;
    systemMemory.value = memInfo;
    globalMaxMemory.value = memInfo.recommendedMaxMb;

    const launcherSettings = await invoke<{ globalMaxMemory?: number }>('load_launcher_settings');
    if (!isActiveLoadRequest(requestId, requestedInstanceId)) return;
    if (launcherSettings.globalMaxMemory) {
      globalMaxMemory.value = launcherSettings.globalMaxMemory;
    }
  } catch (e) {
    if (isActiveLoadRequest(requestId, requestedInstanceId)) {
      logger.error('Failed to load system memory:', e);
    }
  }
}

async function loadInstalledJavas(requestId: number, requestedInstanceId: string): Promise<void> {
  try {
    const javas = await invoke<JavaInfo[]>('scan_local_javas');
    if (isActiveLoadRequest(requestId, requestedInstanceId)) {
      installedJavas.value = javas;
    }
  } catch (e) {
    if (isActiveLoadRequest(requestId, requestedInstanceId)) {
      logger.error('Failed to load installed Javas:', e);
    }
  }
}

async function loadInstanceConfigOrDefault(requestId: number, requestedInstanceId: string): Promise<void> {
  try {
    const config = await invoke<InstanceConfig>('get_instance_config', {
      versionId: requestedInstanceId,
    });
    if (!isActiveLoadRequest(requestId, requestedInstanceId)) return;
    useGlobalMemory.value = !config.maxMemory;
    const extraArgs = Array.isArray(config.jvmArgsExtra) ? config.jvmArgsExtra : [];
    jvmArgsExtraText.value = formatJvmArgs(extraArgs);
    const loadedWidth = sanitizeWindowDimension(config.windowWidth, 1280);
    const loadedHeight = sanitizeWindowDimension(config.windowHeight, 720);
    selectedResolutionPreset.value = resolveResolutionPreset(loadedWidth, loadedHeight);
    settingsConfig.value = {
      javaPath: config.javaPath || '',
      maxMemory: config.maxMemory || globalMaxMemory.value,
      jvmArgsExtra: extraArgs,
      jvmTunerMode: config.jvmTunerMode || 'followGlobal',
      windowWidth: loadedWidth,
      windowHeight: loadedHeight,
      windowBehavior: config.windowBehavior || 'keep',
      showGameLog: config.showGameLog === true,
      enablePrelaunchCheck: config.enablePrelaunchCheck !== false,
    };
    await loadTuningPreview();
  } catch (e) {
    if (!isActiveLoadRequest(requestId, requestedInstanceId)) return;
    logger.error('Failed to load instance config:', e);
    useGlobalMemory.value = true;
    jvmArgsExtraText.value = '';
    selectedResolutionPreset.value = '1280x720';
    settingsConfig.value = {
      javaPath: '',
      maxMemory: globalMaxMemory.value,
      jvmArgsExtra: [],
      jvmTunerMode: 'followGlobal',
      windowWidth: 1280,
      windowHeight: 720,
      windowBehavior: 'keep',
      showGameLog: false,
      enablePrelaunchCheck: true,
    };
  }
}

async function loadInstanceStatsSafe(requestId: number, requestedInstanceId: string): Promise<void> {
  try {
    const res = await fetchInstanceStats(requestedInstanceId);
    if (isActiveLoadRequest(requestId, requestedInstanceId)) {
      instanceStats.value = res ?? null;
    }
  } catch {
    if (isActiveLoadRequest(requestId, requestedInstanceId)) {
      instanceStats.value = null;
    }
  }
}

async function loadData() {
  const requestedInstanceId = props.instanceId;
  if (!requestedInstanceId) return;
  const requestId = ++loadDataRequestSeq;
  isLoadingConfig.value = true;

  try {
    await loadMemoryAndGlobalSettings(requestId, requestedInstanceId);
    await loadInstalledJavas(requestId, requestedInstanceId);
    await loadInstanceConfigOrDefault(requestId, requestedInstanceId);
  } finally {
    if (isActiveLoadRequest(requestId, requestedInstanceId)) {
      isLoadingConfig.value = false;
    }
  }
  await loadInstanceStatsSafe(requestId, requestedInstanceId);
}

watch(() => props.instanceId, loadData, { immediate: true });

async function saveSettings() {
  const targetInstanceId = props.instanceId;
  if (!targetInstanceId || isLoadingConfig.value) return;
  isSavingConfig.value = true;
  try {
    const parsedJvmArgs = parseJvmArgs(jvmArgsExtraText.value);
    settingsConfig.value.jvmArgsExtra = parsedJvmArgs;

    const windowWidth = sanitizeWindowDimension(settingsConfig.value.windowWidth, 1280);
    const windowHeight = sanitizeWindowDimension(settingsConfig.value.windowHeight, 720);
    settingsConfig.value.windowWidth = windowWidth;
    settingsConfig.value.windowHeight = windowHeight;

    const config = {
      javaPath: settingsConfig.value.javaPath || null,
      maxMemory: useGlobalMemory.value ? null : (settingsConfig.value.maxMemory || null),
      jvmArgsExtra: parsedJvmArgs.length > 0 ? parsedJvmArgs : null,
      jvmTunerMode: settingsConfig.value.jvmTunerMode || 'followGlobal',
      windowWidth,
      windowHeight,
      windowBehavior: settingsConfig.value.windowBehavior || 'keep',
      showGameLog: settingsConfig.value.showGameLog,
      enablePrelaunchCheck: settingsConfig.value.enablePrelaunchCheck !== false,
    };

    await invoke('save_instance_config', {
      versionId: targetInstanceId,
      config,
    });
    toast.success(t('common.saveSuccess', 'Save successful'));
  } catch (e) {
    logger.error('Failed to save instance config:', e);
    toast.error(t('common.saveFailed', 'Failed to save'), getErrorMessage(e));
  } finally {
    isSavingConfig.value = false;
  }
}

const isSettingGlobalPreset = ref(false);

async function setAsGlobalPreset() {
  if (!props.instanceId) return;
  isSettingGlobalPreset.value = true;
  try {
    await invoke('set_instance_options_as_global', { version_id: props.instanceId });
    toast.success(t('instances.settingsDialog.setAsGlobalPresetSuccess', 'Successfully set as global preset'));
  } catch (e) {
    logger.error('Failed to set global preset:', e);
    toast.error(t('instances.settingsDialog.setAsGlobalPresetFailed', 'Failed to set global preset'), getErrorMessage(e));
  } finally {
    isSettingGlobalPreset.value = false;
  }
}

const { fetchInstances } = useInstances();
const showInstallModal = ref(false);
const installModalMode = ref<'install' | 'switch'>('install');
const showUninstallModal = ref(false);

const isInstanceBusy = computed(() => {
  return isSettingsInstanceRunning.value ||
    props.instance?.status === 'updating' ||
    props.instance?.status === 'installing';
});

const isVanilla = computed(() => {
  const type = props.instance?.loaderType;
  return !type || type.toLowerCase() === 'vanilla';
});

const mcVersion = computed(() => props.instance?.mcVersion || '');
const loaderType = computed(() => props.instance?.loaderType || 'Vanilla');
const loaderVersion = computed(() => props.instance?.loaderVersion || '');

function openInstallLoader() {
  installModalMode.value = 'install';
  showInstallModal.value = true;
}

function openSwitchLoader() {
  installModalMode.value = 'switch';
  showInstallModal.value = true;
}

function openUninstallLoader() {
  showUninstallModal.value = true;
}

async function handleLoaderOperationSuccess() {
  await fetchInstances(true);
}

async function openInstanceSubfolder(subfolder: string) {
  if (!props.instanceId) return;
  try {
    if (subfolder === '') {
      await invoke('open_instance_folder', { versionId: props.instanceId });
    } else {
      await invoke('open_instance_subfolder', { versionId: props.instanceId, subfolder });
    }
  } catch (e) {
    logger.error('Failed to open folder:', e);
    toast.error(t('common.operationFailed', 'Operation failed'), getErrorMessage(e));
  }
}
</script>

<template>
  <div class="h-full flex flex-col min-h-0 bg-white/40 dark:bg-zinc-900/40">
    <div class="px-6 py-4 border-b border-neutral-200/50 dark:border-zinc-800/50 flex-shrink-0 flex items-center justify-between">
      <h3 class="text-lg font-semibold">{{ t('instances.settingsDialog.title') }}</h3>
      <button
        @click="saveSettings"
        :disabled="isSavingConfig || isLoadingConfig || isSettingsInstanceRunning"
        class="flex items-center gap-2 px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-md hover:bg-primary/90 disabled:opacity-50 transition-colors shadow-sm"
      >
        <Save class="h-4 w-4" />
        {{ t('common.save', 'Save') }}
      </button>
    </div>

    <div class="flex-1 overflow-y-auto p-6">
      <div class="max-w-3xl space-y-6">
        <div v-if="isSettingsInstanceRunning" class="p-3 bg-amber-100 dark:bg-amber-900/30 text-amber-800 dark:text-amber-300 rounded-md text-sm flex items-center gap-2">
          <svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="h-4 w-4 shrink-0"><path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3Z"/><path d="M12 9v4"/><path d="M12 17h.01"/></svg>
          {{ t('instances.cannotEditRunning') }}
        </div>

        <!-- Instance Play Statistics Overview -->
        <div
          data-testid="instance-stats-strip"
          class="grid grid-cols-1 sm:grid-cols-3 gap-3"
        >
          <div class="p-3.5 rounded-lg border border-neutral-200/80 dark:border-zinc-800 bg-white/50 dark:bg-zinc-800/40 flex items-center gap-3">
            <div class="w-9 h-9 rounded-lg bg-primary/10 text-primary flex items-center justify-center shrink-0">
              <Clock class="w-4 h-4" />
            </div>
            <div class="min-w-0">
              <p class="text-[11px] text-muted-foreground truncate">{{ t('instances.totalPlayTime', 'Total Play Time') }}</p>
              <p class="text-base font-bold tracking-tight">{{ formatStatsPlayTime(instanceStats?.playTimeSeconds || 0) }}</p>
            </div>
          </div>

          <div class="p-3.5 rounded-lg border border-neutral-200/80 dark:border-zinc-800 bg-white/50 dark:bg-zinc-800/40 flex items-center gap-3">
            <div class="w-9 h-9 rounded-lg bg-emerald-500/10 text-emerald-500 flex items-center justify-center shrink-0">
              <Play class="w-4 h-4" />
            </div>
            <div class="min-w-0">
              <p class="text-[11px] text-muted-foreground truncate">{{ t('instances.launchCount', 'Launch Count') }}</p>
              <p class="text-base font-bold tracking-tight">{{ instanceStats?.launchCount || 0 }} {{ t('instances.times', 'times') }}</p>
            </div>
          </div>

          <div class="p-3.5 rounded-lg border border-neutral-200/80 dark:border-zinc-800 bg-white/50 dark:bg-zinc-800/40 flex items-center gap-3">
            <div class="w-9 h-9 rounded-lg bg-purple-500/10 text-purple-500 flex items-center justify-center shrink-0">
              <Hash class="w-4 h-4" />
            </div>
            <div class="min-w-0">
              <p class="text-[11px] text-muted-foreground truncate">{{ t('instances.lastPlayed', 'Last Played') }}</p>
              <p class="text-sm font-bold tracking-tight truncate">
                {{ instanceStats?.lastPlayedAt ? new Date(instanceStats.lastPlayedAt * 1000).toLocaleDateString() : t('instances.unknown', 'Unknown') }}
              </p>
            </div>
          </div>
        </div>

        <!-- Game Core & Mod Loader -->
        <div class="space-y-4">
          <div>
            <h4 class="text-sm font-medium mb-1">{{ t('instances.loaderManagement.title', 'Game Core & Loader') }}</h4>
            <p class="text-xs text-muted-foreground">{{ t('instances.loaderManagement.subtitle', 'Manage Minecraft base core and mod loader') }}</p>
          </div>

          <div class="p-4 rounded-lg border border-neutral-200/80 dark:border-zinc-800 bg-white/50 dark:bg-zinc-800/40 space-y-4">
            <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-3">
              <div class="flex items-center gap-3">
                <div class="w-10 h-10 rounded-lg bg-neutral-100 dark:bg-zinc-700/60 flex items-center justify-center shrink-0 border border-neutral-200 dark:border-zinc-700">
                  <img
                    v-if="!isVanilla && (loaderType.toLowerCase() === 'fabric' || loaderType.toLowerCase() === 'forge' || loaderType.toLowerCase() === 'neoforge')"
                    :src="'/' + loaderType.toLowerCase() + '.png'"
                    :alt="loaderType"
                    class="w-6 h-6 object-contain"
                  />
                  <Box v-else class="w-5 h-5 text-neutral-500" />
                </div>
                <div>
                  <div class="flex items-center gap-2">
                    <span class="font-semibold text-sm text-neutral-900 dark:text-neutral-100">
                      Minecraft {{ mcVersion }}
                    </span>
                    <span
                      class="px-2 py-0.5 rounded-full text-[11px] font-medium"
                      :class="[
                        isVanilla
                          ? 'bg-neutral-100 dark:bg-zinc-700 text-neutral-700 dark:text-neutral-300'
                          : 'bg-primary/10 text-primary border border-primary/20'
                      ]"
                    >
                      {{ isVanilla ? 'Vanilla' : (loaderType + (loaderVersion ? ' ' + loaderVersion : '')) }}
                    </span>
                  </div>
                  <p class="text-xs text-muted-foreground mt-0.5">
                    {{
                      isVanilla
                        ? t('instances.loaderManagement.vanillaDescription', 'Pure Vanilla Minecraft (No Mod Loader)')
                        : t('instances.loaderManagement.moddedDescription', 'Mod loader installed, supports loading mods for this environment')
                    }}
                  </p>
                </div>
              </div>

              <div class="flex items-center gap-2 shrink-0">
                <DButton
                  v-if="isVanilla"
                  size="sm"
                  variant="primary"
                  @click="openInstallLoader"
                  :disabled="isInstanceBusy"
                >
                  <Download class="w-4 h-4 mr-1.5" />
                  {{ t('instances.loaderManagement.installLoaderBtn', 'Install Mod Loader') }}
                </DButton>

                <template v-else>
                  <DButton
                    size="sm"
                    variant="outline"
                    @click="openSwitchLoader"
                    :disabled="isInstanceBusy"
                  >
                    <ArrowUpDown class="w-4 h-4 mr-1.5" />
                    {{ t('instances.loaderManagement.switchVersionBtn', 'Change Version') }}
                  </DButton>

                  <DButton
                    size="sm"
                    variant="danger"
                    @click="openUninstallLoader"
                    :disabled="isInstanceBusy"
                  >
                    <Trash2 class="w-4 h-4 mr-1.5" />
                    {{ t('instances.loaderManagement.uninstallLoaderBtn', 'Uninstall Loader') }}
                  </DButton>
                </template>
              </div>
            </div>
          </div>
        </div>

        <!-- Quick Folders -->
        <div class="space-y-4">
          <div>
            <h4 class="text-sm font-medium mb-1">{{ t('instances.settingsDialog.openFolders') || 'Open Resource Folders' }}</h4>
            <p class="text-xs text-muted-foreground">{{ t('instances.settingsDialog.openFoldersDesc') || 'Quickly open relevant resource folders for this instance' }}</p>
          </div>
          <div class="flex flex-wrap items-center gap-3">
            <button
              v-for="folder in quickFolders"
              :key="folder.id"
              @click="openInstanceSubfolder(folder.id)"
              class="flex items-center gap-2 px-3 py-1.5 text-sm font-medium border border-neutral-300 dark:border-zinc-700 rounded-md hover:bg-neutral-100 dark:hover:bg-zinc-800 transition-colors"
            >
              <component :is="folder.icon" class="h-4 w-4 text-primary" />
              {{ t(`instances.settingsDialog.${folder.labelKey}`) || folder.fallback }}
            </button>
          </div>
        </div>

        <!-- Java Path -->
        <div class="space-y-2">
          <span class="block text-sm font-medium">{{ t('instances.settingsDialog.javaVersion') }}</span>
          <DSelect
            v-model="settingsConfig.javaPath"
            :options="javaPathOptions"
            class="w-full"
          />
          <p class="text-xs text-muted-foreground">
            {{ t('instances.settingsDialog.javaWarning') }}
          </p>
        </div>

        <!-- Max Memory -->
        <div class="space-y-2">
          <div class="flex items-center justify-between">
            <label for="instance-max-memory" class="text-sm font-medium">{{ t('instances.settingsDialog.maxMemory') }}</label>
            <label class="relative inline-flex items-center cursor-pointer">
              <input type="checkbox" v-model="useGlobalMemory" class="sr-only peer">
              <div class="w-9 h-5 bg-gray-200 peer-focus:outline-none rounded-full peer dark:bg-zinc-700 peer-checked:after:translate-x-full peer-checked:after:border-white dark:peer-checked:after:border-zinc-900 after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white dark:peer-checked:after:bg-zinc-900 after:border-gray-300 after:border after:rounded-full after:h-4 after:w-4 after:transition-all dark:border-gray-600 peer-checked:bg-primary"></div>
              <span class="ml-2 text-sm font-medium text-gray-900 dark:text-gray-300">{{ t('instances.settingsDialog.useGlobalMemory') }}</span>
            </label>
          </div>
          <div v-if="!useGlobalMemory">
            <div class="flex items-center justify-end">
              <span class="text-sm font-mono text-primary">{{ settingsConfig.maxMemory }} MB</span>
            </div>
            <input
              id="instance-max-memory"
              v-model.number="settingsConfig.maxMemory"
              type="range"
              min="512"
              :max="systemMemory.totalMb"
              step="512"
              class="w-full h-2 bg-gray-200 rounded-lg appearance-none cursor-pointer dark:bg-zinc-800 accent-blue-500 mt-2"
            />
            <div class="flex justify-between text-xs text-muted-foreground mt-1">
              <span>512 MB</span>
              <span>{{ t('instances.settingsDialog.systemMemory', { system: systemMemory.totalMb }) }}</span>
            </div>
          </div>
          <div v-else class="text-sm text-muted-foreground bg-muted/50 p-3 rounded-lg flex items-center justify-between mt-2">
            <span>{{ t('instances.settingsDialog.globalMemoryCurrently') }}</span>
            <span class="font-mono text-primary">{{ globalMaxMemory }} MB</span>
          </div>
          <p class="text-xs text-muted-foreground mt-1">
            {{ t('instances.settingsDialog.recommendedMemory', { recommended: systemMemory.recommendedMaxMb }) }}
          </p>
        </div>

        <!-- Extra JVM Args -->
        <div class="space-y-2">
          <label for="instance-jvm-args" class="block text-sm font-medium">{{ t('instances.settingsDialog.jvmArgs') }}</label>
          <textarea
            id="instance-jvm-args"
            v-model="jvmArgsExtraText"
            placeholder="-XX:+UseG1GC&#10;-XX:+ParallelGCThreads=4"
            class="w-full px-3 py-2 bg-white dark:bg-zinc-800 border border-neutral-300 dark:border-zinc-700 rounded-md text-sm font-mono text-neutral-900 dark:text-white placeholder:text-neutral-400 dark:placeholder:text-neutral-500 h-24 resize-none"
          />
        </div>

        <!-- Smart JVM Tuning -->
        <div class="space-y-2">
          <span class="block text-sm font-medium">{{ t('instances.settingsDialog.jvmTuner') }}</span>
          <DSelect
            v-model="settingsConfig.jvmTunerMode"
            :options="jvmTunerModeOptions"
            class="w-full"
          />
          <p class="text-xs text-muted-foreground">
            {{ t('instances.settingsDialog.jvmTunerDesc') }}
          </p>
          <div
            v-if="jvmTuningPreview && jvmTuningPreview.enabled"
            class="mt-1 p-3 rounded-lg bg-muted/50 border border-neutral-200 dark:border-zinc-800 space-y-2"
          >
            <div class="flex items-center justify-between text-sm">
              <span class="text-muted-foreground">{{ t('instances.settingsDialog.jvmTunerProfileTitle') }}</span>
              <span class="font-medium text-primary">{{ jvmTunerProfileLabel(jvmTuningPreview.profile) }}</span>
            </div>
            <div class="flex items-center justify-between text-sm">
              <span class="text-muted-foreground">{{ t('instances.settingsDialog.jvmTunerJavaDetected') }}</span>
              <span class="font-mono">{{ jvmTuningPreview.javaMajor > 0 ? `Java ${jvmTuningPreview.javaMajor}` : t('instances.settingsDialog.jvmTunerJavaUnknown') }}</span>
            </div>
            <div v-if="jvmTuningPreview.args.length">
              <span class="text-xs text-muted-foreground">{{ t('instances.settingsDialog.jvmTunerArgsTitle') }}</span>
              <div class="mt-1 space-y-0.5">
                <code
                  v-for="arg in jvmTuningPreview.args"
                  :key="arg"
                  class="block text-xs font-mono text-neutral-600 dark:text-zinc-400 break-all"
                >{{ arg }}</code>
              </div>
            </div>
          </div>
        </div>

        <!-- Window Resolution -->
        <div class="space-y-2">
          <span class="block text-sm font-medium">{{ t('instances.settingsDialog.resolution') }}</span>
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <DSelect
              :model-value="selectedResolutionPreset"
              @update:model-value="handleResolutionPresetChange"
              :options="resolutionPresetOptions"
              class="w-full"
            />
            <div class="flex items-center gap-2">
              <DInput
                :model-value="settingsConfig.windowWidth"
                @update:model-value="handleWidthInput"
                type="number"
                min="1"
                max="4294967295"
                :placeholder="t('instances.settingsDialog.resolutionWidth', 'Width')"
                class="w-full font-mono"
              />
              <span class="text-sm text-muted-foreground font-mono select-none">×</span>
              <DInput
                :model-value="settingsConfig.windowHeight"
                @update:model-value="handleHeightInput"
                type="number"
                min="1"
                max="4294967295"
                :placeholder="t('instances.settingsDialog.resolutionHeight', 'Height')"
                class="w-full font-mono"
              />
            </div>
          </div>
          <p class="text-xs text-muted-foreground">
            {{ t('instances.settingsDialog.resolutionDesc') }}
          </p>
        </div>

        <!-- Window Behavior -->
        <div class="space-y-2">
          <span class="block text-sm font-medium">{{ t('instances.settingsDialog.windowBehavior') }}</span>
          <DSelect
            v-model="settingsConfig.windowBehavior"
            :options="windowBehaviorOptions"
            class="w-full"
          />
          <p class="text-xs text-muted-foreground">
            {{ t('instances.settingsDialog.windowBehaviorDesc') }}
          </p>
        </div>

        <!-- Show Game Log -->
        <div class="flex items-center gap-3 p-4 border border-neutral-200 dark:border-zinc-800 rounded-lg bg-white/50 dark:bg-zinc-900/50">
          <input
            type="checkbox"
            id="showGameLog"
            v-model="settingsConfig.showGameLog"
            class="w-5 h-5 rounded border-gray-300 text-primary focus:ring-primary"
          />
          <label for="showGameLog" class="flex-1 cursor-pointer">
            <span class="font-medium text-sm">{{ t('instances.settingsDialog.showGameLog') }}</span>
            <p class="text-xs text-muted-foreground mt-0.5">
              {{ t('instances.settingsDialog.showGameLogDesc') }}
            </p>
          </label>
        </div>

        <!-- Pre-launch Mod Dependency Check (Modded instances only) -->
        <div
          v-if="!isVanilla"
          class="flex items-center justify-between gap-4 p-4 border border-neutral-200 dark:border-zinc-800 rounded-lg bg-white/50 dark:bg-zinc-900/50"
        >
          <label for="enablePrelaunchCheck" class="flex-1 cursor-pointer">
            <span class="font-medium text-sm">{{ t('instances.settingsDialog.enablePrelaunchCheck') }}</span>
            <p class="text-xs text-muted-foreground mt-0.5">
              {{ t('instances.settingsDialog.enablePrelaunchCheckDesc') }}
            </p>
          </label>
          <label class="relative inline-flex items-center cursor-pointer shrink-0">
            <span class="sr-only">{{ t('instances.settingsDialog.enablePrelaunchCheck') }}</span>
            <input
              type="checkbox"
              id="enablePrelaunchCheck"
              v-model="settingsConfig.enablePrelaunchCheck"
              :disabled="isSettingsInstanceRunning || isLoadingConfig"
              class="sr-only peer"
            />
            <div class="w-11 h-6 bg-gray-200 peer-focus:outline-none peer-focus:ring-4 peer-focus:ring-primary/30 dark:peer-focus:ring-primary/80 rounded-full peer dark:bg-zinc-700 peer-checked:after:translate-x-full peer-checked:after:border-white dark:peer-checked:after:border-zinc-900 after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white dark:peer-checked:after:bg-zinc-900 after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-primary peer-disabled:opacity-50 peer-disabled:cursor-not-allowed"></div>
          </label>
        </div>
        <!-- Game Settings -->
        <div class="space-y-4 pt-4 border-t border-neutral-200 dark:border-zinc-800">
          <div>
            <h4 class="text-sm font-medium mb-1">{{ t('instances.settingsDialog.gameSettings') }}</h4>
            <p class="text-xs text-muted-foreground">{{ t('instances.settingsDialog.gameSettingsDesc') }}</p>
          </div>
          <div class="flex items-center gap-3">
            <button
              @click="setAsGlobalPreset"
              :disabled="isSettingGlobalPreset"
              class="flex items-center gap-2 px-3 py-1.5 text-sm font-medium border border-neutral-300 dark:border-zinc-700 rounded-md hover:bg-neutral-100 dark:hover:bg-zinc-800 transition-colors"
            >
              <svg v-if="!isSettingGlobalPreset" xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="text-primary"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z"/></svg>
              <svg v-else xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="animate-spin text-primary"><path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/></svg>
              {{ t('instances.settingsDialog.setAsGlobalPreset') }}
            </button>
          </div>
        </div>
      </div>
    </div>
  </div>

  <ModLoaderInstallDialog
    :open="showInstallModal"
    :instance-id="instanceId"
    :mc-version="mcVersion"
    :current-loader-type="loaderType"
    :current-loader-version="loaderVersion"
    :mode="installModalMode"
    @update:open="showInstallModal = $event"
    @success="handleLoaderOperationSuccess"
  />

  <ModLoaderUninstallDialog
    :open="showUninstallModal"
    :instance-id="instanceId"
    :mc-version="mcVersion"
    :current-loader-type="loaderType"
    :current-loader-version="loaderVersion"
    @update:open="showUninstallModal = $event"
    @success="handleLoaderOperationSuccess"
  />
</template>
