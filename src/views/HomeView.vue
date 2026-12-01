<script setup lang="ts">
import { ref, onMounted, computed, onActivated, watch, onUnmounted } from "vue";
import { useStorage } from '@vueuse/core';
import { useRouter, useRoute } from "vue-router";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { confirm } from "@tauri-apps/plugin-dialog";
import { trackEvent, getErrorType } from "../utils/analytics";
import { getErrorMessage } from "../utils/error";
import {
  Play,
  Loader2,
  Settings,
  X,
  Gamepad2,
  ChevronDown,
  MonitorCheck,
  WifiOff,
  Square,
  Globe,
  Plus,
  AlertTriangle
} from "@lucide/vue";
import { DropdownMenu, DropdownMenuItem } from "../components/ui/dropdown-menu";
import DButton from "../components/ui/DButton.vue";
import CrashReportModal from "../components/CrashReportModal.vue";
import InstanceIcon from "../components/InstanceIcon.vue";
import { useI18n } from "vue-i18n";
import { toast } from "../composables/useToast";

import { useTaskStatusReload } from "../composables/useTaskStatusReload";
import { useStatistics } from "../composables/useStatistics";
import { useInstances } from "../composables/useInstances";
import { useInstanceIconUpdates } from "../composables/useInstanceIconUpdates";
import { useFileDrop } from "../composables/useFileDrop";
import { type InstanceItem, isInstanceBusy, getInstanceStatusLabel } from "../types";
import { formatSpeed } from "../utils/format";
import { createLogger } from "../utils/logger";
import { useGameLogStore } from "../composables/useGameLogStore";

const logger = createLogger("HomeView");

interface InstanceState {
  versionId: string;
  status: "running" | "exited" | "repairing" | "repairing_complete";
  exitCode?: number;
  missingCount?: number;
  isOpenJ9?: boolean;
  crashReport?: string;
  intentionallyKilled?: boolean;
}

interface PrelaunchWarning {
  kind: string;
  dependencyId: string;
  requiredBy: string;
}

interface PrelaunchCheckResult {
  warnings: PrelaunchWarning[];
  modCount: number;
}

import { Account, AuthlibAuthResult } from "../types";

// Router for navigation to settings
const router = useRouter();
const route = useRoute();

// State
const installedInstances = ref<InstanceItem[]>([]);
const { t } = useI18n();
const accounts = ref<Account[]>([]);
const selectedInstanceId = useStorage<string>('selectedInstanceId', '');
const { setHomeSelectedInstanceId } = useFileDrop();
const {
  gameLogs,
  instanceLogs,
  init: initGameLogStore,
  setActiveInstanceId: setActiveGameLogInstanceId,
  clearActiveLogs: clearActiveGameLogs,
  renameInstanceLogs,
  getInstanceLogs,
} = useGameLogStore();
watch(selectedInstanceId, (id = "") => {
  setHomeSelectedInstanceId(id);
  setActiveGameLogInstanceId(id);
}, { immediate: true });
const selectedAccountId = useStorage<string>('selectedAccountId', '');

import { launchingInstances, jvmSpawnedInstances, runningInstances, repairingInstances } from '../composables/useLaunchState';

// Running state
const showGameLog = ref(false);
const prelaunchWarnings = ref<PrelaunchWarning[]>([]);
const showPrelaunchWarning = ref(false);
const prelaunchWarningInstanceId = ref("");
const isUpdatingPrelaunchCheck = ref(false);

// Kill tracking state
const intentionallyKilledInstances = ref<Set<string>>(new Set());

// Crash alert state
const showCrashAlert = ref(false);
const crashExitCode = ref(0);
const crashHistoryId = ref<number | null>(null);
const crashVersionId = ref("");
const crashIsOpenJ9 = ref(false);
const crashReportContent = ref<string | null>(null);

// Repair progress state
interface DownloadProgress {
  taskId: string;
  downloaded: number;
  total: number;
  speed: number;
  completed: boolean;
  error?: string;
}
const isRepairing = ref(false);
const repairTotalFiles = ref(0);
const repairCompletedFiles = ref(0);
const repairDownloadSpeed = ref(0);
const repairActiveTasks = ref(new Map<string, DownloadProgress>());
let repairSpeedThrottleTimer: ReturnType<typeof setTimeout> | null = null;
const repairingDependencyName = ref("");
const repairPhase = ref("");

const repairProgressPercentage = computed(() => {
  if (repairTotalFiles.value === 0) return 0;
  return (repairCompletedFiles.value / repairTotalFiles.value) * 100;
});

// ---------------------------------------------------------------------------
const announcements = ref<string[]>([]);

// Computed
// ---------------------------------------------------------------------------
const selectedInstance = computed(() => {
  return (
    installedInstances.value.find((i) => i.id === selectedInstanceId.value) ||
    null
  );
});

const selectedAccount = computed(() => {
  return accounts.value.find((a) => a.id === selectedAccountId.value) || null;
});

const isActionDisabled = computed(() => {
  if (!selectedInstanceId.value || !selectedAccountId.value) return true;
  
  if (isInstanceBusy(selectedInstance.value)) return true;
  
  if (launchingInstances.value.has(selectedInstanceId.value) || 
      repairingInstances.value.has(selectedInstanceId.value)) {
    return true;
  }
  
  return false;
});

const isLaunching = computed(() => {
  const instanceId = selectedInstanceId.value;
  return (
    launchingInstances.value.has(instanceId) ||
    repairingInstances.value.has(instanceId)
  );
});

const isRunning = computed(() => {
  return runningInstances.value.has(selectedInstanceId.value);
});

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

interface InstanceConfigPartial {
  showGameLog?: boolean;
}

interface AppErrorLike {
  code?: string;
  message?: string;
}

const showAuthlibReauth = ref(false);
const authlibReauthUsername = ref("");
const authlibReauthPassword = ref("");
const isReauthingAuthlib = ref(false);
const authlibReauthError = ref<string | null>(null);
const prelaunchWarningAccountId = ref("");
const reauthTargetVersionId = ref("");
const reauthTargetAccountId = ref("");
const reauthTargetAccount = computed(() => {
  if (!reauthTargetAccountId.value) return selectedAccount.value;
  return accounts.value.find((a) => a.id === reauthTargetAccountId.value) || selectedAccount.value;
});
const { fetchInstances } = useInstances();
let taskAddedDebounceTimer: ReturnType<typeof setTimeout> | null = null;
const handleTaskAdded = () => {
  if (taskAddedDebounceTimer) {
    clearTimeout(taskAddedDebounceTimer);
  }
  taskAddedDebounceTimer = setTimeout(() => {
    taskAddedDebounceTimer = null;
    loadInstances();
  }, 250);
};

interface InstanceRenamedDetail {
  oldId: string;
  newId: string;
}

const handleInstanceRenamed = (event: Event) => {
  const customEvent = event as CustomEvent<InstanceRenamedDetail>;
  const { oldId, newId } = customEvent.detail || {};
  if (!oldId || !newId) return;

  if (selectedInstanceId.value === oldId) {
    selectedInstanceId.value = newId;
  }
  renameInstanceLogs(oldId, newId);
  if (crashVersionId.value === oldId) {
    crashVersionId.value = newId;
  }
  loadInstances(true);
};

const { fetchAllStats, getInstanceStats, formatPlayTime, error: statsError } = useStatistics();

useTaskStatusReload(async () => {
  await loadInstances();
  await fetchAllStats();
});

onMounted(async () => {
  globalThis.addEventListener('task-added', handleTaskAdded);
  globalThis.addEventListener('instance-renamed', handleInstanceRenamed);

  await loadInstances();
  await loadAccounts();
  await fetchAllStats();

// Fetch announcement
  try {
    const data = await invoke<{ announcements?: string[] }>("fetch_launcher_announcement");
    if (data?.announcements && data.announcements.length > 0) {
      announcements.value = data.announcements;
    }
  } catch (err) {
    logger.error("Failed to fetch announcement:", err);
  }

  // Listen for accounts changes from other pages (e.g., AccountsView)
  listen("accounts-updated", async () => {
    await loadAccounts();
  });

  // Listen for game logs via unified store (supports single and batched events)
  initGameLogStore((payload) => {
    // Heuristic: detect when Minecraft window is likely appearing
    const line = payload.line || "";
    if (line.includes("Backend library:") || line.includes("LWJGL") || line.includes("Setting user") || line.includes("OpenAL initialized")) {
      // Transition all spawned JVMs to fully running state
      for (const id of launchingInstances.value) {
        if (jvmSpawnedInstances.value.has(id)) {
          runningInstances.value.add(id);
          launchingInstances.value.delete(id);
        }
      }
    }
  });

  // Listen for instance state changes
  listen<InstanceState>("instance-state-changed", (event) => {
    const { versionId, status, exitCode, missingCount, isOpenJ9, crashReport } = event.payload;

    if (status === "running") {
      jvmSpawnedInstances.value.add(versionId);
      const inst = installedInstances.value.find((i) => i.id === versionId);
      if (inst) {
        inst.status = 'running';
      }
      
      // Fallback: If logs don't match, auto-transition after 8 seconds
      setTimeout(() => {
        if (launchingInstances.value.has(versionId)) {
          runningInstances.value.add(versionId);
          launchingInstances.value.delete(versionId);
        }
      }, 8000);

      repairingInstances.value.delete(versionId);
      isRepairing.value = false;
      repairingDependencyName.value = "";
      repairPhase.value = "";
    } else if (status === "exited") {
      jvmSpawnedInstances.value.delete(versionId);
      runningInstances.value.delete(versionId);
      launchingInstances.value.delete(versionId);
      repairingInstances.value.delete(versionId);
      isRepairing.value = false;
      repairingDependencyName.value = "";
      repairPhase.value = "";

      const inst = installedInstances.value.find((i) => i.id === versionId);
      if (inst) {
        inst.status = 'ready';
      }

      // Check if this was an intentional kill
      const wasIntentionallyKilled = intentionallyKilledInstances.value.has(versionId) || Boolean(event.payload.intentionallyKilled);
      intentionallyKilledInstances.value.delete(versionId);

      // Show crash alert only if exit is confirmed abnormal (crash report present, or non-zero numeric exit code)
      const isConfirmedCrash = !wasIntentionallyKilled && (
        Boolean(crashReport) || (typeof exitCode === 'number' && exitCode !== 0)
      );

      if (isConfirmedCrash) {
        crashVersionId.value = versionId;
        crashExitCode.value = typeof exitCode === 'number' ? exitCode : -1;
        crashIsOpenJ9.value = !!isOpenJ9;
        crashReportContent.value = crashReport ?? null;
        crashHistoryId.value = null;
        showCrashAlert.value = true;

        const targetLogs = instanceLogs.value.get(versionId) || [];
        const fallbackSummary = targetLogs.slice(-50).join("\n") || `Process exited with code ${crashExitCode.value}`;

        // Automatically record crash to CrashHistoryDb
        invoke<number>("save_crash_history", {
          input: {
            instanceId: versionId,
            instanceName: inst?.name || versionId,
            exitCode: crashExitCode.value,
            crashSummary: crashReport || fallbackSummary,
            aiCause: null,
            aiSolution: null,
            aiActions: null,
          }
        })
          .then((id) => {
            crashHistoryId.value = id;
          })
          .catch((err) => logger.error("Failed to auto-save crash history:", err));
      }
    } else if (status === "repairing") {
      repairingInstances.value.add(versionId);
      isRepairing.value = true;
      repairTotalFiles.value = missingCount || 0;
      repairCompletedFiles.value = 0;
      repairDownloadSpeed.value = 0;
      repairActiveTasks.value.clear();
    } else if (status === "repairing_complete") {
      repairingInstances.value.delete(versionId);
      isRepairing.value = false;
    }
  });

  // Listen for launch-status (repair events)
  listen("launch-status", (event: any) => {
    const payload = event.payload;
    if (payload.status === "repairing_mods") {
      isRepairing.value = true;
      repairTotalFiles.value = payload.count || 0;
      repairCompletedFiles.value = 0;
      repairDownloadSpeed.value = 0;
      repairActiveTasks.value.clear();
      repairingDependencyName.value = "";
      repairPhase.value = "";
    } else if (payload.status === "repairing_dependency") {
      isRepairing.value = true;
      repairTotalFiles.value = 0;
      repairCompletedFiles.value = 0;
      repairDownloadSpeed.value = 0;
      repairActiveTasks.value.clear();
      repairingDependencyName.value = payload.version || "";
      repairPhase.value = "";
    } else if (payload.status === "repairing_complete") {
      isRepairing.value = false;
      repairingDependencyName.value = "";
    }
  });

  // Listen to install-progress during dependency repair
  listen("install-progress", (event: any) => {
    if (!isRepairing.value || !repairingDependencyName.value) return;
    const payload = event.payload;
    if (payload.phase) {
      repairPhase.value = payload.phase;
    }
    if (payload.phase === "downloading" && payload.totalTasks) {
       repairTotalFiles.value = payload.totalTasks;
    }
  });

  // Listen for download-progress during repair
  listen<DownloadProgress>("download-progress", (event) => {
    if (!isRepairing.value) return;
    
    const progress = event.payload;
    if (progress.completed) {
      repairCompletedFiles.value++;
      repairActiveTasks.value.delete(progress.taskId);
    } else {
      repairActiveTasks.value.set(progress.taskId, progress);
    }

    // Throttle speed calculation to 400ms to avoid high-frequency UI jitter
    if (!repairSpeedThrottleTimer) {
      repairSpeedThrottleTimer = setTimeout(() => {
        repairSpeedThrottleTimer = null;
        if (!isRepairing.value) {
          repairDownloadSpeed.value = 0;
          return;
        }
        let currentSpeed = 0;
        for (const task of repairActiveTasks.value.values()) {
          if (!task.completed) {
            currentSpeed += task.speed;
          }
        }
        repairDownloadSpeed.value = currentSpeed;
      }, 400);
    }
  });
});

onUnmounted(() => {
  if (repairSpeedThrottleTimer) {
    clearTimeout(repairSpeedThrottleTimer);
    repairSpeedThrottleTimer = null;
  }
  if (taskAddedDebounceTimer) {
    clearTimeout(taskAddedDebounceTimer);
    taskAddedDebounceTimer = null;
  }
  globalThis.removeEventListener('task-added', handleTaskAdded);
  globalThis.removeEventListener('instance-renamed', handleInstanceRenamed);
});

// Patch icons cached in the background without rescanning all instances
useInstanceIconUpdates(({ instanceId, iconPath }) => {
  const target = installedInstances.value.find((i) => i.id === instanceId);
  if (target) target.iconPath = iconPath;
});

onActivated(() => {
  // Refresh instances when returning to HomeView
  loadInstances();
  loadAccounts();
});

watch(() => route.query.auto_launch, async (isAutoLaunch) => {
  if (isAutoLaunch === 'true') {
    // Force refresh instances and accounts to ensure we have the latest data before matching
    await loadInstances();
    await loadAccounts();
    
    let matchingInstance = null;
    const serverName = route.query.server_name as string;
    
    // First try matching by serverId, then fallback to instance name (for modpacks)
    if (serverName) {
      const serverId = route.query.server_id as string;
      matchingInstance = installedInstances.value.find(i => {
        if (serverId && i.serverId === serverId) return true;
        return i.name === serverName;
      });
    }
    
    // Fallback: match by version and loader if not found
    if (!matchingInstance) {
      const serverVersion = route.query.server_version as string;
      const serverLoader = route.query.server_loader as string;
      
      matchingInstance = installedInstances.value.find(i => 
        i.mcVersion === serverVersion && 
        (!serverLoader || serverLoader === 'vanilla' || (i.loaderType && i.loaderType.toLowerCase().includes(serverLoader.toLowerCase())))
      );
    }
    
    if (matchingInstance) {
      selectedInstanceId.value = matchingInstance.id;
    } else {
      alert(t('home.noInstanceFound', { name: serverName || 'Unknown' }));
      router.replace({ query: {} });
      return;
    }
    
    // Select matching account
    let matchingAccount = null;
    const authType = route.query.auth_type as string;
    
    if (authType === 'online' || authType === 'microsoft') {
      matchingAccount = accounts.value.find(a => a.accountType === 'microsoft');
    } else if (authType === 'authlib') {
      const authlibApi = route.query.authlib_api as string;
      matchingAccount = accounts.value.find(a => a.accountType === 'authlib' && a.authlibUrl === authlibApi);
    } else {
      matchingAccount = accounts.value.find(a => a.accountType === 'offline');
    }
    
    if (!matchingAccount && accounts.value.length > 0) {
      matchingAccount = accounts.value[0];
    }
    
    if (matchingAccount) {
      selectedAccountId.value = matchingAccount.id;
    } else {
      alert(t('home.noAccountFound'));
      router.replace({ query: {} });
      return;
    }
    
    // Launch (snapshot target instance and account to isolate from concurrent UI selection changes)
    const autoVersionId = selectedInstanceId.value;
    const autoAccountId = selectedAccountId.value;
    const autoAccount = accounts.value.find((a) => a.id === autoAccountId) || null;
    launchingInstances.value.add(autoVersionId);
    clearActiveGameLogs();
    
    try {
      // Event tracking removed: trackEvent("game_launch_started", { instanceId: autoVersionId, auto: true });
      await invoke("launch_instance", {
        versionId: autoVersionId,
        accountUuid: autoAccountId,
        serverIp: (route.query.server_ip as string) || undefined,
        serverPort: Number.parseInt(route.query.server_port as string) || undefined
      });
      trackEvent("Game Launched", { accountType: autoAccount?.accountType || "unknown", auto: true, instanceName: autoVersionId });
    } catch (e) {
      logger.error("Failed to launch auto instance:", e);
      trackEvent("Error Occurred", { context: "auto_launch", error_type: getErrorType(e) });
      launchingInstances.value.delete(autoVersionId);
      repairingInstances.value.delete(autoVersionId);
      isRepairing.value = false;
      await handleLaunchError(e, autoVersionId, autoAccountId);
    }
    
    // Clean up query
    router.replace({ query: {} });
  }
}, { immediate: true });

// ---------------------------------------------------------------------------
// Data loading
// ---------------------------------------------------------------------------
async function loadInstances(force = false) {
  try {
    const instances = await fetchInstances(force);
    installedInstances.value = instances;
    if (instances.length > 0) {
      // Check if previously selected instance still exists
      const exists = instances.some((i) => i.id === selectedInstanceId.value);
      if (!exists) {
        const validInstance = instances.find((i) => !isInstanceBusy(i));
        selectedInstanceId.value = validInstance ? validInstance.id : instances[0].id;
      }
    } else {
      selectedInstanceId.value = "";
    }
  } catch (e) {
    logger.error("Failed to load instances:", e);
  }
}

async function loadAccounts() {
  try {
    accounts.value = await invoke<Account[]>("get_accounts");
    if (accounts.value.length > 0) {
      // Check if previously selected account still exists
      const exists = accounts.value.some((a) => a.id === selectedAccountId.value);
      if (!exists) {
        selectedAccountId.value = accounts.value[0].id;
      }
    } else {
      selectedAccountId.value = "";
    }
  } catch (e) {
    logger.error("Failed to load accounts:", e);
  }
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------
async function handlePrimaryAction() {
  if (isRunning.value) {
    const confirmed = await confirm(
      t('home.stopGameConfirm'),
      { title: t('home.stopGameConfirmTitle'), kind: "warning" }
    );
    if (confirmed) {
      try {
        await invoke("kill_instance", { versionId: selectedInstanceId.value });
        intentionallyKilledInstances.value.add(selectedInstanceId.value);
      } catch (e) {
        logger.error("Failed to kill instance:", e);
        alert(t('home.stopGameFailed', { error: getErrorMessage(e) }));
      }
    }
    return;
  }

  if (!selectedInstanceId.value || !selectedAccountId.value || isActionDisabled.value) {
    return;
  }

  const targetVersionId = selectedInstanceId.value;
  const targetAccountId = selectedAccountId.value;
  // Add to launching set immediately for UI feedback during prelaunch check
  launchingInstances.value.add(targetVersionId);

  // Prelaunch mod dependency check
  try {
    const result = await invoke<PrelaunchCheckResult>("prelaunch_check", {
      versionId: targetVersionId,
    });
    if (result.warnings.length > 0) {
      prelaunchWarnings.value = result.warnings;
      prelaunchWarningInstanceId.value = targetVersionId;
      prelaunchWarningAccountId.value = targetAccountId;
      showPrelaunchWarning.value = true;
      // Remove launching state because we are pausing to ask the user
      launchingInstances.value.delete(targetVersionId);
      return;
    }
  } catch (e) {
    logger.warn("Prelaunch check failed, continuing launch:", e);
  }

  await doLaunch(targetVersionId, targetAccountId);
}

async function doLaunch(versionIdParam?: string, accountIdParam?: string) {
  const targetVersionId = versionIdParam || selectedInstanceId.value;
  const targetAccountId = accountIdParam || selectedAccountId.value;
  if (!targetVersionId || !targetAccountId) return;
  const targetAccount = accounts.value.find((a) => a.id === targetAccountId) || null;

  // Add to launching set immediately for UI feedback
  launchingInstances.value.add(targetVersionId);
  clearActiveGameLogs();

  try {
    const config = await invoke<InstanceConfigPartial>("get_instance_config", { versionId: targetVersionId });
    if (config && config.showGameLog) {
      showGameLog.value = true;
    }
  } catch (e) {
    logger.warn("Failed to get instance config for log display preference:", e);
  }

  try {
    // Event tracking removed: trackEvent("game_launch_started", { instanceId: targetVersionId, auto: false });
    await invoke("launch_instance", {
      versionId: targetVersionId,
      accountUuid: targetAccountId,
    });
    trackEvent("Game Launched", { accountType: targetAccount?.accountType || "unknown", auto: false, instanceName: targetVersionId });
  } catch (e) {
    logger.error("Failed to launch instance:", e);
    trackEvent("Error Occurred", { context: "manual_launch", error_type: getErrorType(e) });
    launchingInstances.value.delete(targetVersionId);
    repairingInstances.value.delete(targetVersionId);
    isRepairing.value = false;
    await handleLaunchError(e, targetVersionId, targetAccountId);
  }
}

function confirmLaunchWithWarnings() {
  if (isUpdatingPrelaunchCheck.value) return;
  const targetVersionId = prelaunchWarningInstanceId.value || selectedInstanceId.value;
  const targetAccountId = prelaunchWarningAccountId.value || selectedAccountId.value;
  showPrelaunchWarning.value = false;
  prelaunchWarnings.value = [];
  prelaunchWarningInstanceId.value = "";
  prelaunchWarningAccountId.value = "";
  doLaunch(targetVersionId, targetAccountId);
}

function cancelLaunchWithWarnings() {
  if (isUpdatingPrelaunchCheck.value) return;
  showPrelaunchWarning.value = false;
  prelaunchWarnings.value = [];
  prelaunchWarningInstanceId.value = "";
  prelaunchWarningAccountId.value = "";
}

async function disablePrelaunchAndLaunch() {
  const targetId = prelaunchWarningInstanceId.value || selectedInstanceId.value;
  const targetAccountId = prelaunchWarningAccountId.value || selectedAccountId.value;
  if (!targetId || isUpdatingPrelaunchCheck.value) return;

  isUpdatingPrelaunchCheck.value = true;
  try {
    await invoke("set_instance_prelaunch_check", {
      versionId: targetId,
      enabled: false,
    });
    showPrelaunchWarning.value = false;
    prelaunchWarnings.value = [];
    prelaunchWarningInstanceId.value = "";
    prelaunchWarningAccountId.value = "";
    await doLaunch(targetId, targetAccountId);
  } catch (e) {
    logger.error("Failed to disable prelaunch check for instance:", e);
    toast.error(t("home.disablePrelaunchFailed"), getErrorMessage(e));
  } finally {
    isUpdatingPrelaunchCheck.value = false;
  }
}

async function triggerMicrosoftReauthAndLaunch(targetVersionId: string, targetAccountId: string) {
  const confirmed = await confirm(
    t('home.sessionExpiredConfirm'),
    { title: t('home.sessionExpiredConfirmTitle'), kind: "warning" }
  );
  if (!confirmed) return;

  try {
    const newAccount = await invoke<Account>("login_microsoft_oauth");
    await loadAccounts();
    if (selectedAccountId.value === targetAccountId || !selectedAccountId.value) {
      selectedAccountId.value = newAccount.id;
    }
    await doLaunch(targetVersionId, newAccount.id);
  } catch (loginErr) {
    logger.error("Re-login failed:", loginErr);
  }
}

async function handleLaunchError(e: unknown, failedVersionId?: string, failedAccountId?: string) {
  const errorObj = (typeof e === "object" && e !== null ? e : null) as AppErrorLike | null;
  const targetVersionId = failedVersionId || selectedInstanceId.value;
  const targetAccountId = failedAccountId || selectedAccountId.value;
  const targetAccount = accounts.value.find((a) => a.id === targetAccountId) ?? selectedAccount.value;

  if (errorObj?.code === "NO_COMPATIBLE_JAVA") {
    const versionMatch = /\d+/.exec(errorObj.message || '');
    const version = versionMatch ? versionMatch[0] : '17';
    alert(t('home.noCompatibleJava', { version }));
    return;
  }

  if (errorObj?.code === "AUTHLIB_REAUTH_REQUIRED") {
    reauthTargetVersionId.value = targetVersionId;
    reauthTargetAccountId.value = targetAccountId;
    authlibReauthUsername.value = targetAccount?.authlibEmail || "";
    authlibReauthPassword.value = "";
    authlibReauthError.value = null;
    showAuthlibReauth.value = true;
    return;
  }

  const errorStr = getErrorMessage(e);
  if (errorObj?.code === "MICROSOFT_REAUTH_REQUIRED" || errorStr.includes("login session has expired") || errorStr.includes("REAUTH_REQUIRED")) {
    await triggerMicrosoftReauthAndLaunch(targetVersionId, targetAccountId);
    return;
  }

  alert(t('home.launchFailed', { error: errorStr }));
}

function findMatchingSavedAuthlibAccount(savedAccounts: Account[], targetAccount: Account): Account | undefined {
  return savedAccounts.find(
    (a) => a.accountType === 'authlib' && a.username === targetAccount.username && a.authlibUrl === targetAccount.authlibUrl
  );
}

async function submitAuthlibReauth() {
  const targetAccountId = reauthTargetAccountId.value || selectedAccountId.value;
  const targetVersionId = reauthTargetVersionId.value || selectedInstanceId.value;
  const targetAccount = accounts.value.find((a) => a.id === targetAccountId) ?? selectedAccount.value;
  if (!targetAccount || targetAccount.accountType !== 'authlib' || !authlibReauthPassword.value || !authlibReauthUsername.value) return;

  isReauthingAuthlib.value = true;
  authlibReauthError.value = null;
  try {
    const authResult = await invoke<AuthlibAuthResult>("authenticate_authlib_user", {
      url: targetAccount.authlibUrl || "",
      username: authlibReauthUsername.value,
      password: authlibReauthPassword.value
    });
    
    const profiles = authResult.availableProfiles ?? [];
    const matchingProfile = profiles.find(p => p.name.toLowerCase() === targetAccount.username.toLowerCase());
    if (!matchingProfile) {
      throw new Error("Profile not found in response");
    }

    const savedAccounts = await invoke<Account[]>("save_authlib_accounts", {
      url: targetAccount.authlibUrl || "",
      selectedProfiles: [matchingProfile],
      accessToken: authResult.accessToken,
      clientToken: authResult.clientToken,
      authlibServerName: authResult.authlibServerName,
      authlibEmail: authlibReauthUsername.value.trim(),
      initialSelectedProfile: authResult.selectedProfile ?? null,
      authlibPassword: authlibReauthPassword.value,
    });

    await loadAccounts();
    const match = findMatchingSavedAuthlibAccount(savedAccounts || [], targetAccount);
    const launchAccountId = match?.id ?? targetAccount.id;
    if (match && selectedAccountId.value === targetAccount.id) {
      selectedAccountId.value = match.id;
    }
    
    showAuthlibReauth.value = false;
    authlibReauthPassword.value = "";
    reauthTargetAccountId.value = "";
    reauthTargetVersionId.value = "";
    await doLaunch(targetVersionId, launchAccountId);
  } catch (err) {
    authlibReauthError.value = getErrorMessage(err);
  } finally {
    isReauthingAuthlib.value = false;
  }
}

function openInstanceSettings() {
  if (!selectedInstanceId.value) return;
  router.push({
    path: "/instances",
    query: { manage: selectedInstanceId.value },
  });
}

// ---------------------------------------------------------------------------
// UI helpers
// ---------------------------------------------------------------------------
function formatLoaderType(loaderType: string): string {
  switch (loaderType.toLowerCase()) {
    case "fabric":
      return "Fabric";
    case "forge":
      return "Forge";
    case "neoforge":
      return "NeoForge";
    default:
      return "Vanilla";
  }
}

function loaderBadgeClass(loaderType: string): string {
  switch (loaderType.toLowerCase()) {
    case "fabric":
      return "bg-indigo-100 text-indigo-700 dark:bg-indigo-900/40 dark:text-indigo-300";
    case "forge":
      return "bg-blue-100 text-blue-700 dark:bg-blue-900/40 dark:text-blue-300";
    case "neoforge":
      return "bg-orange-100 text-orange-700 dark:bg-orange-900/40 dark:text-orange-300";
    default:
      return "bg-emerald-100 text-emerald-700 dark:bg-emerald-900/40 dark:text-emerald-300";
  }
}

// Removed duplicate getInstanceStats
</script>

<template>
  <div class="relative flex h-full flex-col overflow-hidden">

    <!-- Marquee Notice Bar -->
    <div class="relative z-10 w-full overflow-hidden bg-gradient-to-r from-blue-600/80 via-purple-600/80 to-pink-600/80 py-2 backdrop-blur-sm border-b border-white/10 shadow-sm">
      <div class="whitespace-nowrap" :class="{'animate-marquee': announcements.length > 1}">
        <span class="inline-block px-8 text-white font-medium">
          <template v-if="announcements.length === 0">
            {{ $t('home.marquee') }}
          </template>
          <template v-else>
            <span v-for="(announcement, index) in announcements" :key="index">
              {{ announcement }}
              <span v-if="index < announcements.length - 1"> · </span>
            </span>
            <!-- Duplicate for seamless looping only if there are multiple announcements -->
            <span v-if="announcements.length > 1">
              <span v-for="(announcement, index) in announcements" :key="'dup-'+index">
                · {{ announcement }}
              </span>
            </span>
          </template>
        </span>
      </div>
    </div>

    <!-- Main Content Area -->
    <div class="relative z-10 flex-1 flex flex-col p-4 md:p-8 overflow-hidden">
      <!-- Main Dashboard -->
      <div class="flex-1 flex flex-col items-center justify-center max-w-7xl mx-auto w-full">
        
        <div class="w-full max-w-lg flex flex-col items-center justify-center shrink-0">
          <!-- Header Content -->
          <div class="text-center space-y-2 mb-8">
            <h1 class="text-6xl font-extrabold tracking-tight text-white drop-shadow-2xl">Dawnland</h1>
            <p class="text-xl text-white/90 drop-shadow-md">{{ $t('home.subtitle') }}</p>
          </div>

          <!-- Empty State (No Instances) -->
          <div v-if="installedInstances.length === 0" class="w-full flex flex-col items-center justify-center gap-4 p-8 bg-white/60 dark:bg-zinc-900/60 backdrop-blur-xl rounded-3xl border border-white/20 shadow-2xl">
            <div class="flex h-20 w-20 items-center justify-center rounded-2xl bg-primary/10">
              <Gamepad2 class="h-10 w-10 text-primary" />
            </div>
            <div class="text-center space-y-2">
              <h2 class="text-2xl font-bold">{{ $t('home.welcome') }}</h2>
              <p class="text-muted-foreground">{{ $t('home.noInstances') }}</p>
            </div>
            <router-link to="/instances" class="mt-4 flex items-center gap-2 rounded-xl bg-primary px-8 py-3 text-lg font-bold text-primary-foreground hover:bg-primary/90 transition-all hover:scale-105 active:scale-95 shadow-lg">
              <Play class="h-5 w-5 fill-current" />
              {{ $t('home.installInstance') }}
            </router-link>
          </div>

          <!-- Control Panel -->
          <div v-else class="w-full bg-white/60 dark:bg-zinc-900/60 backdrop-blur-xl border border-white/20 dark:border-zinc-800/50 rounded-3xl p-6 shadow-2xl">
            <!-- Instance Selector -->
            <div class="flex items-center gap-3">
              <span class="text-sm font-medium shrink-0 w-16">{{ $t('home.selectInstance') }}</span>
              <DropdownMenu class="flex-1 min-w-0">
                <template #trigger>
                  <button class="w-full flex items-center justify-between px-3 py-2.5 bg-white/40 dark:bg-zinc-800/40 border border-white/20 rounded-xl hover:border-primary/50 transition-colors">
                    <div v-if="selectedInstance" class="flex items-center gap-2 overflow-hidden flex-1">
                      <InstanceIcon :icon-path="selectedInstance.iconPath" :alt="selectedInstance.name" class="h-8 w-8 rounded-md shrink-0" />
                      <div class="flex flex-col text-left truncate flex-1">
                        <span class="font-medium truncate">{{ selectedInstance.name }}</span>
                        <span v-if="statsError" class="text-[10px] text-red-500 truncate flex items-center gap-1">
                          <AlertTriangle class="w-3 h-3" /> {{ $t('instances.statisticsError', 'Failed to load statistics') }}
                        </span>
                        <span v-else-if="getInstanceStats(selectedInstance.id)" class="text-[10px] text-muted-foreground truncate">
                          {{ $t('home.playTime', { hours: formatPlayTime(getInstanceStats(selectedInstance.id)?.playTimeSeconds || 0) }) }} · 
                          {{ $t('home.launchCount', { count: getInstanceStats(selectedInstance.id)?.launchCount || 0 }) }}
                        </span>
                      </div>
                    </div>
                    <span v-else class="text-muted-foreground">{{ $t('home.selectInstancePlaceholder') }}</span>
                    <ChevronDown class="h-5 w-5 text-muted-foreground shrink-0 ml-2" />
                  </button>
                </template>
                <div class="max-h-60 overflow-y-auto">
                  <DropdownMenuItem
                    v-for="instance in installedInstances"
                    :key="instance.id"
                    @click="!isInstanceBusy(instance) && (selectedInstanceId = instance.id)"
                    class="flex items-center gap-3 p-2 rounded-lg"
                    :class="isInstanceBusy(instance) ? 'cursor-not-allowed opacity-50' : 'cursor-pointer'"
                    :disabled="isInstanceBusy(instance)"
                    :title="isInstanceBusy(instance) ? $t(getInstanceStatusLabel(instance.status) || 'instances.processing') : undefined"
                  >
                    <InstanceIcon :icon-path="instance.iconPath" :alt="instance.name" class="h-6 w-6 rounded shrink-0" />
                    <span class="truncate font-medium flex-1 text-left">{{ instance.name }}</span>
                    <span v-if="isInstanceBusy(instance)" class="text-xs text-muted-foreground shrink-0">
                      {{ $t(getInstanceStatusLabel(instance.status) || 'instances.processing') }}
                    </span>
                    <Loader2 v-if="isInstanceBusy(instance)" class="h-3 w-3 animate-spin text-muted-foreground shrink-0" />
                    <span v-else-if="instance.status === 'running'" class="inline-flex items-center gap-1 text-[11px] font-medium text-emerald-600 dark:text-emerald-400 shrink-0">
                      <span class="h-1.5 w-1.5 rounded-full bg-emerald-500 animate-pulse"></span>
                      {{ $t('instances.running') }}
                    </span>
                  </DropdownMenuItem>

                  <div v-if="installedInstances.length > 0" class="h-px bg-border my-1 mx-2"></div>
                  
                  <router-link to="/instances" class="flex items-center gap-2 w-full p-2 rounded-lg cursor-pointer hover:bg-muted text-primary transition-colors">
                    <div class="flex items-center justify-center w-4 h-4 rounded-full bg-primary/10 shrink-0">
                      <Plus class="h-3 w-3 text-primary" />
                    </div>
                    <span class="font-medium text-sm">{{ $t('home.installInstance') }}</span>
                  </router-link>
                </div>
              </DropdownMenu>
            </div>

            <!-- Account Selector -->
            <div class="flex items-center gap-3 mt-4">
              <span class="text-sm font-medium shrink-0 w-16">{{ $t('home.selectAccount') }}</span>
              <DropdownMenu class="flex-1 min-w-0">
                <template #trigger>
                  <button class="w-full flex items-center justify-between px-3 py-2.5 bg-white/40 dark:bg-zinc-800/40 border border-white/20 rounded-xl hover:border-primary/50 transition-colors overflow-hidden">
                    <div v-if="selectedAccount" class="flex items-center gap-2 overflow-hidden">
                      <MonitorCheck v-if="selectedAccount.accountType === 'microsoft'" class="h-5 w-5 text-green-500 shrink-0" />
                      <Globe v-else-if="selectedAccount.accountType === 'authlib'" class="h-5 w-5 text-purple-500 shrink-0" />
                      <WifiOff v-else class="h-5 w-5 text-muted-foreground shrink-0" />
                      <span class="font-medium truncate flex-1 min-w-0 flex items-center gap-1.5">
                        <span class="truncate">{{ selectedAccount.username }}</span>
                        <span class="text-xs text-muted-foreground font-normal shrink-0">
                          ({{ selectedAccount.accountType === 'microsoft' ? $t('accounts.microsoft') : (selectedAccount.accountType === 'authlib' ? $t('accounts.authlib') : $t('accounts.offline')) }})
                        </span>
                      </span>
                    </div>
                    <span v-else class="text-muted-foreground">{{ $t('home.selectAccountPlaceholder') }}</span>
                    <ChevronDown class="h-5 w-5 text-muted-foreground shrink-0 ml-2" />
                  </button>
                </template>
                <div class="max-h-60 overflow-y-auto">
                  <DropdownMenuItem v-for="account in accounts" :key="account.id" @click="selectedAccountId = account.id" class="flex items-center justify-between w-full p-2 rounded-lg cursor-pointer">
                    <div class="flex items-center gap-3 overflow-hidden">
                      <MonitorCheck v-if="account.accountType === 'microsoft'" class="h-4 w-4 text-green-500 shrink-0" />
                      <Globe v-else-if="account.accountType === 'authlib'" class="h-4 w-4 text-purple-500 shrink-0" />
                      <WifiOff v-else class="h-4 w-4 text-muted-foreground shrink-0" />
                      <span class="truncate font-medium">{{ account.username }}</span>
                    </div>
                    <span class="text-xs text-muted-foreground shrink-0 ml-3 bg-muted px-2 py-0.5 rounded-full">
                      {{ account.accountType === 'microsoft' ? $t('accounts.microsoft') : (account.accountType === 'authlib' ? $t('accounts.authlib') : $t('accounts.offline')) }}
                    </span>
                  </DropdownMenuItem>

                  <div v-if="accounts.length > 0" class="h-px bg-border my-1 mx-2"></div>
                  
                  <router-link to="/accounts" class="flex items-center gap-2 w-full p-2 rounded-lg cursor-pointer hover:bg-muted text-primary transition-colors">
                    <div class="flex items-center justify-center w-4 h-4 rounded-full bg-primary/10 shrink-0">
                      <Plus class="h-3 w-3 text-primary" />
                    </div>
                    <span class="font-medium text-sm">{{ $t('home.addAccount') }}</span>
                  </router-link>
                </div>
              </DropdownMenu>
            </div>

            <!-- Action Buttons -->
            <div class="flex items-center justify-center gap-3 mt-6">
              <button @click="openInstanceSettings" :disabled="!selectedInstanceId || isInstanceBusy(selectedInstance)" class="flex items-center gap-2 px-4 py-3 border border-white/20 dark:border-zinc-700 bg-white/40 dark:bg-zinc-800/40 rounded-xl hover:bg-white/60 dark:hover:bg-zinc-700/60 disabled:opacity-50 disabled:cursor-not-allowed transition-colors font-medium shadow-sm shrink-0" title="Configure instance">
                <Settings class="h-5 w-5" />
              </button>
              <button @click="handlePrimaryAction" :disabled="isActionDisabled" 
                :class="isRunning ? 'bg-zinc-700 hover:bg-zinc-800 text-white dark:bg-zinc-800 dark:hover:bg-zinc-700' : 'bg-green-600 hover:bg-green-500 text-white'"
                class="flex-1 flex items-center justify-center gap-3 rounded-xl py-3 text-xl font-bold shadow-lg disabled:opacity-50 disabled:cursor-not-allowed transition-all hover:scale-[1.02] active:scale-95">
                <Loader2 v-if="isLaunching" class="h-6 w-6 animate-spin" />
                <Square v-else-if="isRunning" class="h-6 w-6 fill-current" />
                <Play v-else class="h-6 w-6 fill-current" />
                {{ isLaunching ? $t('home.launching') : (isRunning ? $t('home.stopGame') : $t('home.play')) }}
              </button>
            </div>

            <!-- Instance Info Badge -->
            <div v-if="selectedInstance" class="flex flex-wrap items-center justify-center gap-2 mt-5">
              <span class="inline-flex items-center rounded-full px-2.5 py-1 text-xs font-semibold bg-zinc-100 dark:bg-zinc-800 text-zinc-600 dark:text-zinc-300 border shadow-sm">
                MC {{ selectedInstance.mcVersion }}
              </span>
              <span class="inline-flex items-center rounded-full px-2.5 py-1 text-xs font-semibold shadow-sm border" :class="loaderBadgeClass(selectedInstance.loaderType)">
                {{ formatLoaderType(selectedInstance.loaderType) }}
              </span>
              <span v-if="selectedInstance.modpackType" class="inline-flex items-center rounded-full px-2.5 py-1 text-xs font-semibold bg-purple-100 text-purple-700 dark:bg-purple-900/40 dark:text-purple-300 shadow-sm border border-purple-200 dark:border-purple-800">
                {{ selectedInstance.modpackType }}
              </span>
            </div>
          </div>
        </div>
      </div>
    </div>

    <!-- Game Log Modal -->
    <Teleport to="body">
      <div v-if="showGameLog" class="fixed inset-0 z-50 flex items-center justify-center pointer-events-none">
        <div class="absolute inset-0 bg-black/40 backdrop-blur-sm pointer-events-auto"></div>
        <div class="relative z-10 w-full max-w-3xl h-[70vh] gap-4 border bg-white dark:bg-zinc-900 p-4 shadow-xl rounded-lg flex flex-col pointer-events-auto">
          <div class="flex items-center justify-between">
            <h3 class="font-semibold">{{ $t('home.gameOutput') }}</h3>
            <button @click="showGameLog = false" class="text-muted-foreground hover:text-foreground">
              <X class="h-5 w-5" />
            </button>
          </div>
          <div class="flex-1 overflow-auto font-mono text-xs bg-black text-green-400 p-3 rounded custom-scrollbar">
            <div v-for="(line, idx) in gameLogs" :key="idx">{{ line }}</div>
            <div v-if="gameLogs.length === 0" class="text-gray-500">{{ $t('home.waitingOutput') }}</div>
          </div>
        </div>
      </div>
    </Teleport>

    <!-- Crash Report Modal -->
    <CrashReportModal 
      :open="showCrashAlert" 
      :exit-code="crashExitCode" 
      :version-id="crashVersionId" 
      :logs="getInstanceLogs(crashVersionId)" 
      :is-open-j9="crashIsOpenJ9" 
      :crash-report="crashReportContent" 
      :crash-history-id="crashHistoryId"
      @update:open="showCrashAlert = $event" 
    />

    <!-- Prelaunch Mod Dependency Warning -->
    <Teleport to="body">
      <Transition name="dialog">
        <div v-if="showPrelaunchWarning" class="fixed inset-0 z-50 flex items-center justify-center">
          <div class="absolute inset-0 bg-black/60 backdrop-blur-sm" @click="cancelLaunchWithWarnings" />
          <div class="relative w-full max-w-md mx-4 bg-white dark:bg-zinc-900 rounded-xl shadow-xl border border-zinc-200 dark:border-zinc-700 p-6">
            <h3 class="text-lg font-semibold text-zinc-900 dark:text-white mb-2 flex items-center gap-2">
              <AlertTriangle class="w-5 h-5 text-amber-500" />
              {{ $t('home.prelaunchWarningTitle') }}
            </h3>
            <p class="text-sm text-zinc-500 dark:text-zinc-400 mb-4">
              {{ $t('home.prelaunchWarningDesc') }}
            </p>
            <div class="max-h-48 overflow-y-auto space-y-2 mb-4">
              <div v-for="w in prelaunchWarnings" :key="w.dependencyId + w.requiredBy"
                class="p-2 bg-amber-50 dark:bg-amber-900/20 rounded-lg border border-amber-200 dark:border-amber-800/50">
                <span class="text-sm text-amber-700 dark:text-amber-400">
                  <strong>{{ w.requiredBy }}</strong>
                  <span class="text-amber-600/70 dark:text-amber-500/70">{{ $t('home.missingDependency') }}</span>
                  <strong>{{ w.dependencyId }}</strong>
                </span>
              </div>
            </div>
            <div class="flex flex-wrap items-center justify-between gap-2">
              <DButton
                type="button"
                variant="outline"
                size="sm"
                :disabled="isUpdatingPrelaunchCheck"
                @click="disablePrelaunchAndLaunch"
              >
                <Loader2 v-if="isUpdatingPrelaunchCheck" class="w-3.5 h-3.5 mr-1.5 animate-spin" />
                {{ $t('home.dontWarnAndLaunch') }}
              </DButton>
              <div class="flex items-center gap-2 ml-auto">
                <DButton
                  type="button"
                  variant="ghost"
                  size="sm"
                  :disabled="isUpdatingPrelaunchCheck"
                  @click="cancelLaunchWithWarnings"
                >
                  {{ $t('common.cancel') }}
                </DButton>
                <DButton
                  type="button"
                  size="sm"
                  :disabled="isUpdatingPrelaunchCheck"
                  @click="confirmLaunchWithWarnings"
                  class="bg-amber-500 hover:bg-amber-600 text-white"
                >
                  {{ $t('home.launchAnyway') }}
                </DButton>
              </div>
            </div>
          </div>
        </div>
      </Transition>
    </Teleport>

    <!-- Repair Progress Modal -->
    <Teleport to="body">
      <Transition name="dialog">
        <div v-if="isRepairing" class="fixed inset-0 z-50 flex items-center justify-center pointer-events-none">
          <!-- Backdrop -->
          <div class="absolute inset-0 bg-black/40 backdrop-blur-sm pointer-events-auto" />
          
          <!-- Content -->
          <div class="relative z-10 w-full max-w-md bg-white dark:bg-zinc-900 border rounded-2xl p-6 shadow-2xl space-y-4 pointer-events-auto">
            <div class="flex items-center gap-3">
              <Loader2 class="h-6 w-6 animate-spin text-primary" />
              <h3 class="text-xl font-bold" v-if="!repairingDependencyName">{{ $t('home.repairing') }}</h3>
              <h3 class="text-xl font-bold" v-else>{{ $t('home.repairingDepTitle') }}</h3>
            </div>
            
            <p class="text-sm text-muted-foreground" v-if="!repairingDependencyName">
              {{ $t('home.repairFound', { total: repairTotalFiles }) }}
            </p>
            <p class="text-sm text-muted-foreground" v-else>
              {{ $t('home.repairingDependency', { version: repairingDependencyName }) }}
            </p>

            <!-- Progress Bar -->
            <div class="space-y-2" v-if="repairPhase !== 'running_processors'">
              <div class="flex justify-between text-xs font-medium">
                <span>{{ repairCompletedFiles }} / {{ repairTotalFiles }} files</span>
                <span class="font-mono tabular-nums">{{ formatSpeed(repairDownloadSpeed) || '0 B/s' }}</span>
              </div>
              <div class="h-2 w-full bg-secondary rounded-full overflow-hidden">
                <div class="h-full bg-primary transition-all duration-300 ease-out" :style="{ width: `${repairProgressPercentage}%` }" />
              </div>
            </div>
            <div class="space-y-2" v-else>
              <div class="flex justify-center text-sm font-medium text-amber-500">
                {{ $t('install.status.runningProcessors') }}
              </div>
              <div class="h-2 w-full bg-secondary rounded-full overflow-hidden animate-pulse">
                <div class="h-full bg-amber-500 w-full" />
              </div>
            </div>
          </div>
        </div>
      </Transition>
    </Teleport>

    <!-- Authlib Reauth Modal -->
    <Teleport to="body">
      <Transition name="dialog">
        <div v-if="showAuthlibReauth" class="fixed inset-0 z-50 flex items-center justify-center p-4">
          <div class="absolute inset-0 bg-black/40 backdrop-blur-sm" @click="showAuthlibReauth = false" />
          <div class="relative z-10 w-full max-w-sm bg-white dark:bg-zinc-900 border rounded-2xl shadow-2xl p-6">
            <h3 class="text-xl font-bold mb-4">{{ $t('home.authlibReauthTitle', 'Authlib Session Expired') }}</h3>
            <p class="text-sm text-muted-foreground mb-4">
              {{ $t('home.authlibReauthDesc1', 'Session for account') }} <strong>{{ reauthTargetAccount?.username }}</strong> {{ $t('home.authlibReauthDesc2', 'has expired. Please enter your email and password to re-authenticate and launch:') }}
            </p>
            
            <div class="space-y-4">
              <input 
                type="text" 
                v-model="authlibReauthUsername" 
                :placeholder="$t('home.authlibEmailPlaceholder', 'Enter email or username')"
                class="w-full flex h-10 w-full rounded-md border border-input bg-background px-3 py-2 text-sm ring-offset-background file:border-0 file:bg-transparent file:text-sm file:font-medium placeholder:text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 disabled:cursor-not-allowed disabled:opacity-50"
              />
              <input 
                type="password" 
                v-model="authlibReauthPassword" 
                :placeholder="$t('home.authlibPasswordPlaceholder', 'Enter password')"
                class="w-full flex h-10 w-full rounded-md border border-input bg-background px-3 py-2 text-sm ring-offset-background file:border-0 file:bg-transparent file:text-sm file:font-medium placeholder:text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 disabled:cursor-not-allowed disabled:opacity-50"
                @keyup.enter="submitAuthlibReauth"
              />
              <p v-if="authlibReauthError" class="text-xs text-red-500 font-medium">{{ authlibReauthError }}</p>
              
              <div class="flex justify-end gap-2 pt-2">
                <button 
                  class="h-9 px-4 py-2 inline-flex items-center justify-center whitespace-nowrap rounded-md text-sm font-medium ring-offset-background transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 disabled:pointer-events-none disabled:opacity-50 hover:bg-accent hover:text-accent-foreground"
                  @click="showAuthlibReauth = false"
                >
                  {{ $t('common.cancel', 'Cancel') }}
                </button>
                <button 
                  class="h-9 px-4 py-2 inline-flex items-center justify-center whitespace-nowrap rounded-md text-sm font-medium ring-offset-background transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 disabled:pointer-events-none disabled:opacity-50 bg-primary text-primary-foreground hover:bg-primary/90"
                  :disabled="isReauthingAuthlib || !authlibReauthPassword || !authlibReauthUsername"
                  @click="submitAuthlibReauth"
                >
                  <Loader2 v-if="isReauthingAuthlib" class="h-4 w-4 mr-2 animate-spin" />
                  {{ $t('home.authlibReauthSubmit', 'Re-login and Launch') }}
                </button>
              </div>
            </div>
          </div>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
.dialog-enter-active,
.dialog-leave-active {
  transition: opacity 150ms ease;
}

.dialog-enter-from,
.dialog-leave-to {
  opacity: 0;
}

.dialog-enter-active .relative,
.dialog-leave-active .relative {
  transition: transform 150ms ease, opacity 150ms ease;
}

.dialog-enter-from .relative {
  transform: scale(0.95);
  opacity: 0;
}

.dialog-leave-to .relative {
  transform: scale(0.95);
  opacity: 0;
}
</style>
