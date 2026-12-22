import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { parsePrimaryBackendUrl, resolveActiveBackendUrl } from './backend';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

describe('backend URL utilities', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.unstubAllEnvs();
  });

  it('returns trimmed HTTPS URL without trailing slashes', () => {
    expect(parsePrimaryBackendUrl(' https://primary.example.com/// ')).toBe(
      'https://primary.example.com'
    );
  });

  it('skips non-loopback http URLs and picks the first valid endpoint', () => {
    expect(
      parsePrimaryBackendUrl('http://insecure.example.com, https://valid.example.com/')
    ).toBe('https://valid.example.com');
    expect(parsePrimaryBackendUrl('http://10.0.0.5:3030')).toBeNull();
    expect(parsePrimaryBackendUrl('http://localhost:3030/')).toBe('http://localhost:3030');
    expect(parsePrimaryBackendUrl('http://127.0.0.1:3030/')).toBe('http://127.0.0.1:3030');
    expect(parsePrimaryBackendUrl('http://[::1]:3030/')).toBe('http://[::1]:3030');
  });

  it('returns null when undefined or blank', () => {
    expect(parsePrimaryBackendUrl(undefined)).toBeNull();
    expect(parsePrimaryBackendUrl('')).toBeNull();
    expect(parsePrimaryBackendUrl(' ,  , ')).toBeNull();
  });

  it('resolveActiveBackendUrl prefers resolved active endpoint from Tauri', async () => {
    vi.stubEnv('VITE_WEB_BACKEND_URL', 'https://primary.example.com,https://backup.example.com');
    vi.mocked(invoke).mockResolvedValue('https://backup.example.com/');

    await expect(resolveActiveBackendUrl()).resolves.toBe('https://backup.example.com');
    expect(invoke).toHaveBeenCalledWith('get_active_backend_url');
  });

  it('resolveActiveBackendUrl falls back to parsed primary URL when invoke fails', async () => {
    vi.stubEnv('VITE_WEB_BACKEND_URL', 'https://primary.example.com/,https://backup.example.com');
    vi.mocked(invoke).mockRejectedValue(new Error('not ready'));

    await expect(resolveActiveBackendUrl()).resolves.toBe('https://primary.example.com');
  });
});
