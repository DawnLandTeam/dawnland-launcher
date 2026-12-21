<script setup lang="ts">
import { createLogger } from "./utils/logger";

const logger = createLogger("App");
import { ref, onMounted, onUnmounted } from "vue";
import { useRouter } from "vue-router";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { onOpenUrl } from "@tauri-apps/plugin-deep-link";
import MainLayout from "./layouts/MainLayout.vue";
import UpdaterModal from "./components/UpdaterModal.vue";
import PrivacyPolicyModal from "./components/PrivacyPolicyModal.vue";
import { setUpdateAvailable, isUpdateModalOpen, globalUpdateInfo, openUpdateModal, type CustomUpdate } from "./composables/useUpdate";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "vue-i18n";
import { useTaskStore } from "./composables/useTaskStore";
import { useLogStore } from "./composables/useLogStore";
import TaskCenter from "./components/TaskCenter.vue";
import TaskDetailModal from "./components/TaskDetailModal.vue";
import NotificationCenter from "./components/NotificationCenter.vue";
import AnnouncementCenter from "./components/AnnouncementCenter.vue";
import Toaster from "./components/Toaster.vue";
import DropInstallOverlay from "./components/DropInstallOverlay.vue";
import DeepLinkReceiveModal, { type DeepLinkData } from "./components/DeepLinkReceiveModal.vue";
import { toast } from "./composables/useToast";
import { parseDeepLinkUrl } from "./utils/deepLink";
import { getVersion } from "@tauri-apps/api/app";
import { trackEvent, sanitizeTrackingUrl, getErrorType } from "./utils/analytics";
import { normalizeUpdateChannel, isLauncherUpdateAllowed } from "./utils/updateChannel";
import { initGlobalLaunchState } from "./composables/useLaunchState";
import { initBackgroundSettings } from "./composables/useBackgroundSettings";
import { announcementStore } from "./composables/useAnnouncementStore";

// isUpdateModalOpen managed globally in useUpdate
// updateInfo managed globally in useUpdate
const showPrivacyModal = ref(false);
const hasPendingUpdate = ref(false);
const showDeepLinkModal = ref(false);
const incomingLinkData = ref<DeepLinkData | null>(null);
const { locale, t } = useI18n();
const taskStore = useTaskStore();
const logStore = useLogStore();
const router = useRouter();

let unlistenDeepLink: (() => void) | null = null;

onMounted(async () => {
  // Show window immediately to prevent blank startup if subsequent awaits fail
  getCurrentWindow().show().catch(err => logger.error("Failed to show window:", err));
  void initBackgroundSettings();
  void announcementStore.fetchAnnouncements();

  // Check Privacy Policy & initial UI language sync
  try {
    const settings = await invoke<{
      enableTelemetry?: boolean | null;
      resourceNaming?: { autoSyncTranslations?: boolean };
    }>("load_launcher_settings");
    if (settings.enableTelemetry === null || settings.enableTelemetry === undefined) {
      showPrivacyModal.value = true;
    }
    if (localStorage.getItem('userSelectedLanguage') === 'true') {
      await invoke("sync_ui_language", { language: locale.value }).catch(() => {});
    }
    if (settings.resourceNaming?.autoSyncTranslations !== false) {
      invoke("sync_translations_from_backend", { forceFull: false }).catch(() => {});
    }
  } catch (err) {
    logger.error("Failed to check privacy settings:", err);
  }

  // Initialize task center
  await taskStore.init();
  await initGlobalLaunchState();

  // Initialize log center
  await logStore.init();

  // Deep Link listener
  try {
    unlistenDeepLink = await onOpenUrl((urls) => {
      for (const urlStr of urls) {
        const parsedData = parseDeepLinkUrl(urlStr);
        if (parsedData) {
          incomingLinkData.value = parsedData;
          showDeepLinkModal.value = true;
        } else {
          logger.warn("Received invalid or unrecognized deep link:", urlStr);
        }
      }
    });
  } catch (err) {
    logger.error("Failed to initialize deep link listener:", err);
  }

  // Async precise locale detection from Rust
  if (localStorage.getItem('userSelectedLanguage') !== 'true') {
    try {
      const sysLocale = await invoke<string | null>("get_system_locale");
      if (sysLocale) {
        const detected = sysLocale.toLowerCase().startsWith('zh') ? 'zh-CN' : 'en';
        if (locale.value !== detected) {
          locale.value = detected;
          localStorage.setItem('language', detected);
        }
        await invoke("sync_ui_language", { language: detected }).catch(() => {});
      }
    } catch (e) {
      logger.warn("Failed to get system locale from Rust:", e);
    }
  }

  // Fetch Client Config (e.g. CurseForge API Key)
  try {
    const configData = await invoke<{ curseforgeApiKey?: string | null }>("fetch_client_config");
    if (configData?.curseforgeApiKey) {
      await invoke('set_curseforge_api_key', { key: configData.curseforgeApiKey });
      logger.debug("Successfully loaded dynamic CurseForge API Key from backend.");
    }
  } catch (error) {
    logger.error("Failed to fetch client config:", error);
  }

  // Delay the update check slightly to ensure network and plugins are fully initialized
  setTimeout(async () => {
    try {
      const channel = normalizeUpdateChannel(localStorage.getItem('updateChannel'));
      const [currentVersion, update] = await Promise.all([
        getVersion(),
        invoke<CustomUpdate | null>("check_launcher_update", { channel }),
      ]);
      if (update && isLauncherUpdateAllowed(currentVersion, update.version, channel)) {
        logger.info(`Update available: ${update.version}`);
        setUpdateAvailable(update);
        if (showPrivacyModal.value) {
          hasPendingUpdate.value = true;
        } else {
          openUpdateModal(update);
        }
      } else if (update) {
        logger.warn(
          `Ignoring update candidate ${update.version} for current version ${currentVersion} on ${channel} channel`,
        );
      }
    } catch (error) {
      logger.error("Failed to check for updates on startup:", error);
    }
  }, 2000);

  document.addEventListener('dragenter', handleDrag, true);
  document.addEventListener('dragover', handleDrag, true);
  document.addEventListener('drop', handleDrop, true);
});

function handlePrivacyResolved() {
  if (hasPendingUpdate.value && globalUpdateInfo.value) {
    openUpdateModal();
  }
}

// Handle Deep Link Confirmation
interface DeepLinkModpackVersion {
  id: string | number;
  name?: string;
  displayName?: string;
  download_url: string;
}

function findMatchingModpackVersion(
  versions: DeepLinkModpackVersion[],
  versionId: string,
): DeepLinkModpackVersion | undefined {
  return (
    versions.find((v) => v.id.toString() === versionId) ||
    versions.find((v) => v.name === versionId) ||
    versions.find((v) => typeof v.name === 'string' && v.name.includes(versionId))
  );
}

async function handleModpackDeepLink(payload: Record<string, string>) {
  const { projectId, source, versionId, name } = payload;
  toast.info(t('deepLink.fetching', 'Fetching modpack details...'));
  try {
    const fetchVersions = source === 'modrinth' ? 'get_modrinth_modpack_versions' : 'get_curseforge_modpack_versions';
    const versions = await invoke<DeepLinkModpackVersion[]>(fetchVersions, { projectId });
    const targetVersion = findMatchingModpackVersion(versions, versionId);

    if (!targetVersion) {
      toast.error(t('deepLink.installFailed', 'Installation failed'), t('deepLink.versionNotFound', 'Modpack version not found'));
      trackEvent("Error Occurred", { context: "deeplink_modpack_install", error_type: "VersionNotFound" });
      return;
    }

    const rawName = name || targetVersion.name || targetVersion.displayName || 'Shared Modpack';
    const finalName = rawName.replace(/[<>:"/\\|?*\x00-\x1F]/g, '_');
    const rawPackVersionId = targetVersion.id || versionId;
    const packVersionId = rawPackVersionId ? String(rawPackVersionId) : null;

    await invoke("download_and_install_online_modpack", {
      url: targetVersion.download_url,
      instanceName: finalName,
      source: source,
      projectId: projectId,
      versionId: versionId,
      isUpdate: false,
      packVersionId,
    });
    trackEvent("Modpack Install Completed", {
      name: targetVersion.name || targetVersion.displayName || name || 'Shared Modpack',
      projectId,
    });
    toast.success(t('deepLink.installStarted', 'Modpack installation started'), t('deepLink.installStartedDesc', 'Check progress in the Task Center'));
  } catch (e) {
    toast.error(t('deepLink.installFailed', 'Installation failed'), String(e));
    trackEvent("Error Occurred", {
      context: "deeplink_modpack_install",
      error_type: getErrorType(e),
    });
  }
}

function handleAuthlibDeepLink(url: string) {
  invoke("add_authlib_server", { url })
    .then(() => {
      globalThis.dispatchEvent(new CustomEvent('authlib-servers-updated'));
      alert(t('settings.authlib.addSuccess', { url }));
      trackEvent("Authlib Added", { type: "deeplink_authlib", api: sanitizeTrackingUrl(url) });
    })
    .catch((err) => {
      alert(t('settings.authlib.addFailed', { error: String(err) }));
      trackEvent("Error Occurred", {
        context: "deeplink_authlib",
        error_type: getErrorType(err),
        api: sanitizeTrackingUrl(url),
      });
    });
}

const handleDeepLinkConfirm = async (data: DeepLinkData) => {
  if (data.type === 'modpack') {
    await handleModpackDeepLink(data.payload);
  } else if (data.type === 'authlib') {
    handleAuthlibDeepLink(data.payload.url);
  } else if (data.type === 'server') {
    router.push({
      path: '/servers',
      query: { view_id: data.payload.id },
    });
  }
};

const handleDrag = (e: DragEvent) => {
  e.preventDefault();
  e.stopPropagation();
  if (e.dataTransfer) {
    e.dataTransfer.dropEffect = 'copy';
  }
};

const handleDrop = async (e: DragEvent) => {
  e.preventDefault();
  e.stopPropagation();
  
  let text = e.dataTransfer?.getData('text/plain');
  if (!text) text = e.dataTransfer?.getData('text/html');
  if (!text) text = e.dataTransfer?.getData('text/uri-list');

  if (text) {
    // Regex search to find the authlib string even if it's wrapped in HTML or other text
    const match = text.match(/authlib-injector:yggdrasil-server:([^\s"']+)/);
    if (match) {
      const url = decodeURIComponent(match[1]);
      try {
        await invoke("add_authlib_server", { url: url.trim() });
        globalThis.dispatchEvent(new CustomEvent('authlib-servers-updated'));
        alert(t('settings.authlib.addSuccess', { url }));
        trackEvent("Authlib Added", { type: "deeplink_authlib_drop", api: sanitizeTrackingUrl(url) });
      } catch (err) {
        alert(t('settings.authlib.addFailed', { error: String(err) }));
        trackEvent("Error Occurred", { 
          context: "deeplink_authlib_drop", 
          error_type: getErrorType(err), 
          api: sanitizeTrackingUrl(url) 
        });
      }
    }
  }
};

onUnmounted(() => {
  if (unlistenDeepLink) {
    unlistenDeepLink();
  }
  document.removeEventListener('dragenter', handleDrag, true);
  document.removeEventListener('dragover', handleDrag, true);
  document.removeEventListener('drop', handleDrop, true);
});
</script>

<template>
  <MainLayout />
  <PrivacyPolicyModal v-model:open="showPrivacyModal" @resolved="handlePrivacyResolved" />
  <UpdaterModal v-model:open="isUpdateModalOpen" :update-info="globalUpdateInfo" />
  <TaskCenter />
  <TaskDetailModal />
  <NotificationCenter />
  <AnnouncementCenter />
  <DeepLinkReceiveModal v-model:open="showDeepLinkModal" :data="incomingLinkData" @confirm="handleDeepLinkConfirm" />
  <Toaster />
  <DropInstallOverlay />
</template>