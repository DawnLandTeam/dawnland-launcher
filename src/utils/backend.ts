import { invoke } from '@tauri-apps/api/core';
import { createLogger } from './logger';

const logger = createLogger('Backend');

function stripTrailingSlashes(value: string): string {
  let end = value.length;
  while (end > 0 && value.codePointAt(end - 1) === 47) {
    end -= 1;
  }
  return value.slice(0, end);
}

function isLoopbackHost(hostname: string): boolean {
  const clean = hostname.replace(/^\[|\]$/g, '').toLowerCase();
  if (clean === 'localhost' || clean === '::1') {
    return true;
  }
  return /^127(?:\.\d{1,3}){3}$/.test(clean);
}

export function isAllowedBackendEndpoint(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    if (!parsed.hostname) {
      return false;
    }
    if (parsed.protocol === 'https:') {
      return true;
    }
    if (parsed.protocol === 'http:') {
      return isLoopbackHost(parsed.hostname);
    }
    return false;
  } catch {
    return false;
  }
}

export function parsePrimaryBackendUrl(raw?: string): string | null {
  if (!raw) {
    return null;
  }

  for (const part of raw.split(',')) {
    const normalized = stripTrailingSlashes(part.trim());
    if (!normalized) {
      continue;
    }
    if (isAllowedBackendEndpoint(normalized)) {
      return normalized;
    }
    logger.warn('Ignoring insecure or invalid backend URL:', normalized);
  }

  return null;
}

export function getPrimaryBackendUrl(): string | null {
  return parsePrimaryBackendUrl(import.meta.env.VITE_WEB_BACKEND_URL);
}

export async function resolveActiveBackendUrl(): Promise<string | null> {
  try {
    const resolved = await invoke<string>('get_active_backend_url');
    const parsed = parsePrimaryBackendUrl(resolved);
    if (parsed) {
      return parsed;
    }
  } catch (err) {
    logger.warn('Failed to resolve active backend URL, using configured fallback:', err);
  }
  return getPrimaryBackendUrl();
}
