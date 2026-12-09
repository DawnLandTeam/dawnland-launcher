export function parsePrimaryBackendUrl(raw?: string): string | null {
  if (!raw) {
    return null;
  }

  for (const part of raw.split(',')) {
    const normalized = part.trim().replace(/\/+$/, '');
    if (normalized) {
      return normalized;
    }
  }

  return null;
}

export function getPrimaryBackendUrl(): string | null {
  return parsePrimaryBackendUrl(import.meta.env.VITE_WEB_BACKEND_URL);
}
