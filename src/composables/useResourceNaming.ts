import { ref } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { createLogger } from '../utils/logger';

const logger = createLogger('useResourceNaming');
import {
  RESOURCE_NAMING_UPDATED_EVENT,
  type AssetCategory,
  type EnrichedModProject,
  type ExperimentalSettings,
  type LauncherSettings,
  type ManagementDisplayStyle,
  type ResourceNamingSettings,
  type TranslationSearchCandidate,
  type UnifiedModProject,
} from '../types/resourceNaming';

export const DEFAULT_RESOURCE_NAMING_SETTINGS: ResourceNamingSettings = {
  filenameMode: 'auto',
  filenamePreset: 'bracketPrefix',
  customTemplate: '[{zh}] {stem}{ext}',
  renameTargets: ['Mod', 'ResourcePack', 'ShaderPack', 'Datapack'],
  managementDisplayStyle: 'translationFirst',
  enableOnlineTranslation: true,
  autoSyncTranslations: true,
};

export const DEFAULT_EXPERIMENTAL_SETTINGS: ExperimentalSettings = {
  enableEmbeddedLlm: false,
  enableAutoRenameResources: false,
};

const sharedNamingSettings = ref<ResourceNamingSettings>({
  ...DEFAULT_RESOURCE_NAMING_SETTINGS,
});
const sharedAutoRenameEnabled = ref<boolean>(false);
let initialized = false;

export function hasCjkCharacters(text: string): boolean {
  return /[\u3400-\u4dbf\u4e00-\u9fff]/.test(text);
}

export async function refreshResourceNamingSettings(): Promise<ResourceNamingSettings> {
  try {
    const settings = await invoke<LauncherSettings>('load_launcher_settings');
    if (settings?.resourceNaming) {
      sharedNamingSettings.value = {
        ...DEFAULT_RESOURCE_NAMING_SETTINGS,
        ...settings.resourceNaming,
      };
    }
    sharedAutoRenameEnabled.value = Boolean(settings?.experimental?.enableAutoRenameResources);
    initialized = true;
  } catch (err) {
    logger.warn('Failed to load resource naming settings:', err);
  }
  return sharedNamingSettings.value;
}

export function notifyResourceNamingUpdated(
  next?: ResourceNamingSettings,
  autoRename?: boolean,
): void {
  if (next) {
    sharedNamingSettings.value = { ...DEFAULT_RESOURCE_NAMING_SETTINGS, ...next };
  }
  if (autoRename !== undefined) {
    sharedAutoRenameEnabled.value = autoRename;
  }
  if (globalThis.window !== undefined) {
    globalThis.window.dispatchEvent(new CustomEvent(RESOURCE_NAMING_UPDATED_EVENT));
  }
}

export function useResourceNaming() {
  if (!initialized) {
    void refreshResourceNamingSettings();
  }
  return {
    resourceNamingSettings: sharedNamingSettings,
    autoRenameEnabled: sharedAutoRenameEnabled,
    refreshResourceNamingSettings,
    notifyResourceNamingUpdated,
  };
}

export interface ResourceDisplayParts {
  primaryTitle: string;
  secondaryDetail: string;
  originalFilename: string;
  hasTranslation: boolean;
}

export function formatResourceDisplay(
  style: ManagementDisplayStyle,
  options: {
    zhName?: string | null;
    rawName?: string | null;
    filename: string;
    originalFilename?: string | null;
  },
  enableTranslation: boolean = sharedNamingSettings.value.enableOnlineTranslation,
): ResourceDisplayParts {
  const zh = (enableTranslation && options.zhName?.trim()) || '';
  const raw = options.rawName?.trim() || '';
  const fallbackName = raw || options.filename;
  const orig = options.originalFilename?.trim() || options.filename;

  if (style === 'filenameFirst') {
    const origPart = orig === options.filename ? '' : orig;
    let detail = origPart;
    if (zh) {
      detail = origPart ? `${zh} · ${origPart}` : zh;
    }
    return {
      primaryTitle: options.filename,
      secondaryDetail: detail,
      originalFilename: orig,
      hasTranslation: zh.length > 0,
    };
  }

  // TranslationFirst: title shows Chinese translation (or raw name), detail shows filename / original
  const primaryTitle = zh || fallbackName;
  let secondaryDetail = options.filename;
  if (orig === options.filename && primaryTitle === options.filename) {
    secondaryDetail = '';
  }

  return {
    primaryTitle,
    secondaryDetail,
    originalFilename: orig,
    hasTranslation: zh.length > 0,
  };
}

export interface SearchWithTranslationParams {
  category: AssetCategory;
  searchCommand: string;
  args: {
    query: string;
    mcVersions: string[];
    loaders: string[];
    categories: string[];
    offset: number;
    limit: number;
  };
  resolveMissingOnline?: boolean;
}

export interface SearchWithTranslationResult {
  projects: EnrichedModProject[];
  translatedQueryUsed: string | null;
  candidates: TranslationSearchCandidate[];
}

export async function searchProjectsWithChineseSupport(
  params: SearchWithTranslationParams,
): Promise<SearchWithTranslationResult> {
  const rawQuery = params.args.query.trim();
  let effectiveQuery = rawQuery;
  let translatedQueryUsed: string | null = null;
  let candidates: TranslationSearchCandidate[] = [];

  if (rawQuery.length > 0 && hasCjkCharacters(rawQuery)) {
    try {
      candidates = await invoke<TranslationSearchCandidate[]>('search_translation_candidates', {
        category: params.category,
        query: rawQuery,
        limit: 10,
      });
      if (candidates.length > 0) {
        const top = candidates[0];
        const englishCandidate =
          top.rawName?.trim() ||
          top.mrSlug?.trim() ||
          top.cfSlug?.trim() ||
          '';
        if (englishCandidate) {
          effectiveQuery = englishCandidate;
          translatedQueryUsed = englishCandidate;
        }
      }
    } catch (err) {
      logger.warn('Translation candidate search failed, using raw query:', err);
    }
  }

  const rawProjects = await invoke<UnifiedModProject[]>(params.searchCommand, {
    ...params.args,
    query: effectiveQuery,
  });

  if (rawProjects.length === 0) {
    return {
      projects: [],
      translatedQueryUsed,
      candidates,
    };
  }

  try {
    const enriched = await invoke<EnrichedModProject[]>('enrich_online_projects', {
      category: params.category,
      projects: rawProjects,
      resolveMissingOnline: params.resolveMissingOnline ?? params.args.offset === 0,
    });
    return {
      projects: enriched,
      translatedQueryUsed,
      candidates,
    };
  } catch (err) {
    logger.warn('enrich_online_projects failed, falling back to raw results:', err);
    return {
      projects: rawProjects.map((p) => ({ ...p })),
      translatedQueryUsed,
      candidates,
    };
  }
}
