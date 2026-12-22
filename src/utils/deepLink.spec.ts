import { describe, it, expect } from 'vitest';
import { parseDeepLinkUrl } from './deepLink';

describe('parseDeepLinkUrl', () => {
  it('should parse a valid modpack deep link without name', () => {
    const url = 'dlml://modpack/install?id=123&source=curseforge&version_id=456';
    const result = parseDeepLinkUrl(url);
    expect(result).toEqual({
      type: 'modpack',
      payload: { projectId: '123', source: 'curseforge', versionId: '456', name: '' }
    });
  });

  it('should parse a valid modpack deep link with name containing spaces', () => {
    const url = 'dlml://modpack/install?id=490660&source=curseforge&version_id=5.10.16&name=DeceasedCraft%20-%20Urban%20Zombie%20Apocalypse';
    const result = parseDeepLinkUrl(url);
    expect(result).toEqual({
      type: 'modpack',
      payload: { 
        projectId: '490660', 
        source: 'curseforge', 
        versionId: '5.10.16', 
        name: 'DeceasedCraft - Urban Zombie Apocalypse' 
      }
    });
  });

  it('should parse a valid server deep link', () => {
    const url = 'dlml://server/view?id=789';
    const result = parseDeepLinkUrl(url);
    expect(result).toEqual({
      type: 'server',
      payload: { id: '789' }
    });
  });

  it('should parse a valid authlib deep link with decoded URL', () => {
    const url = 'dlml://authlib/add?url=https%3A%2F%2Fauthlib-injector.yushi.moe';
    const result = parseDeepLinkUrl(url);
    expect(result).toEqual({
      type: 'authlib',
      payload: { url: 'https://authlib-injector.yushi.moe' }
    });
  });

  it.each([
    ['non-dlml protocols', 'https://example.com/modpack/install?id=123'],
    ['invalid URL string', 'not-a-url'],
    ['missing required query parameters in modpack', 'dlml://modpack/install?id=123&source=curseforge'],
  ])('should return null for %s', (_label, url) => {
    expect(parseDeepLinkUrl(url)).toBeNull();
  });
});
