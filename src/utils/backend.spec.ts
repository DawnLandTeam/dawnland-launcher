import { describe, expect, it } from 'vitest';
import { parsePrimaryBackendUrl } from './backend';

describe('parsePrimaryBackendUrl', () => {
  it('returns trimmed URL without trailing slashes', () => {
    expect(parsePrimaryBackendUrl(' https://primary.example.com/// ')).toBe(
      'https://primary.example.com'
    );
  });

  it('picks the first non-empty entry from comma-separated URLs', () => {
    expect(
      parsePrimaryBackendUrl(' , https://first.example.com/ , https://second.example.com ')
    ).toBe('https://first.example.com');
  });

  it('returns null when undefined or blank', () => {
    expect(parsePrimaryBackendUrl(undefined)).toBeNull();
    expect(parsePrimaryBackendUrl('')).toBeNull();
    expect(parsePrimaryBackendUrl(' ,  , ')).toBeNull();
  });
});
