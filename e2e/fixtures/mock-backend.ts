import http, { type IncomingMessage, type ServerResponse } from 'http';
import crypto from 'crypto';
import { buildMockMrpackBuffer, buildZipBuffer } from './mock-assets';

export interface MockUpdatePayload {
  version: string;
  notes: string;
  url?: string;
  md5?: string;
}

export interface RecordedRequest {
  method: string;
  url: string;
  timestamp: number;
}

export interface MockBackendServer {
  baseUrl: string;
  yggdrasilUrl: string;
  aiBaseUrl: string;
  setUpdatePayload: (payload: MockUpdatePayload | null) => void;
  setAnnouncements: (items: string[]) => void;
  resetState: () => void;
  getRequests: (prefix?: string) => RecordedRequest[];
  close: () => Promise<void>;
}

const DEFAULT_ANNOUNCEMENTS = ['[E2E] Welcome to Dawnland Launcher E2E Test Suite!'];

function buildMockServers() {
  return [
    {
      id: 101,
      createdAt: '2026-01-01T00:00:00Z',
      updatedAt: '2026-01-01T00:00:00Z',
      name: 'E2E Vanilla Realm',
      ip: '127.0.0.1',
      port: 25565,
      motd: 'Welcome to E2E Vanilla Realm',
      version: '1.21.1',
      serverType: 'vanilla',
      authType: 'offline',
      authlibApi: null,
      packFileName: null,
      packFileSize: null,
      packProjectId: null,
      packVersionId: null,
      packSource: null,
      iconUrl: null,
      email: 'e2e@example.com',
      isActive: true,
      tags: 'survival,e2e',
      description: 'Deterministic mock vanilla server for E2E verification.',
      contactGroup: '100001',
      contactOwner: 'E2E_Admin',
    },
    {
      id: 102,
      createdAt: '2026-01-02T00:00:00Z',
      updatedAt: '2026-01-02T00:00:00Z',
      name: 'E2E Modded World',
      ip: '127.0.0.1',
      port: 25566,
      motd: 'Modded adventures in E2E',
      version: '1.20.1',
      serverType: 'modded',
      authType: 'authlib',
      authlibApi: null,
      packFileName: 'e2e-modded-pack.mrpack',
      packFileSize: 1024,
      packProjectId: 'e2e-mock-modpack',
      packVersionId: '1.0.0',
      packSource: 'modrinth',
      iconUrl: null,
      email: 'modded@example.com',
      isActive: true,
      tags: 'modded,tech',
      description: 'Deterministic mock modded server for E2E verification.',
      contactGroup: '100002',
      contactOwner: 'E2E_Modder',
    },
  ];
}

function buildMockTranslations() {
  return [
    {
      category: 'mod',
      cfProjectId: '238222',
      cfSlug: 'jei',
      mrProjectId: 'u6dRKJwZ',
      mrSlug: 'jei',
      modIds: 'jei',
      rawName: 'Just Enough Items (JEI)',
      zhName: 'JEI 物品管理器',
      zhShortName: 'JEI',
      zhAliases: 'JEI物品管理器',
      zhSummary: '查看物品合成表与用途',
      wikiId: 459,
      trustLevel: 3,
      sourceTag: 'consensus',
      updatedAt: 1700000000,
    },
    {
      category: 'mod',
      cfProjectId: '248787',
      cfSlug: 'appleskin',
      mrProjectId: 'EsAfCjCV',
      mrSlug: 'appleskin',
      modIds: 'appleskin',
      rawName: 'AppleSkin',
      zhName: '苹果皮',
      zhShortName: '苹果皮',
      zhAliases: 'AppleSkin',
      zhSummary: '显示饱和度与食物数值',
      wikiId: 1234,
      trustLevel: 3,
      sourceTag: 'consensus',
      updatedAt: 1700000000,
    },
    {
      category: 'mod',
      cfProjectId: null,
      cfSlug: null,
      mrProjectId: 'e2e-dummy-mr',
      mrSlug: 'e2e-dummy-mod',
      modIds: 'e2e_dummy_mod,e2edummy',
      rawName: 'E2E Dummy Mod',
      zhName: '端到端测试模组',
      zhShortName: '测试模组',
      zhAliases: 'E2E测试',
      zhSummary: '用于验证资源翻译与自动重命名',
      wikiId: 9999,
      trustLevel: 3,
      sourceTag: 'consensus',
      updatedAt: 1700000000,
    },
  ];
}

function readJsonBody(req: IncomingMessage): Promise<Record<string, unknown>> {
  return new Promise((resolve) => {
    const chunks: Buffer[] = [];
    req.on('data', (chunk: Buffer) => chunks.push(chunk));
    req.on('end', () => {
      try {
        const raw = Buffer.concat(chunks).toString('utf8');
        resolve(raw ? (JSON.parse(raw) as Record<string, unknown>) : {});
      } catch {
        resolve({});
      }
    });
    req.on('error', () => resolve({}));
  });
}

function sendJson(res: ServerResponse, status: number, body: unknown) {
  const payload = JSON.stringify(body);
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': Buffer.byteLength(payload),
  });
  res.end(payload);
}

export async function startMockBackend(): Promise<MockBackendServer> {
  let updatePayload: MockUpdatePayload | null = null;
  let announcements: string[] = [...DEFAULT_ANNOUNCEMENTS];
  let requests: RecordedRequest[] = [];
  const servers = buildMockServers();
  const mockPackBuf = buildMockMrpackBuffer('E2E Server Pack', '1.0.0', '1.20.1');
  const mockExeBuf = Buffer.from('E2E_MOCK_EXE_PAYLOAD');
  const mockExeMd5 = crypto.createHash('md5').update(mockExeBuf).digest('hex');

  const server = http.createServer(async (req, res) => {
    const method = (req.method ?? 'GET').toUpperCase();
    const rawUrl = req.url ?? '/';
    const parsedUrl = new URL(rawUrl, 'http://127.0.0.1');
    const pathname = parsedUrl.pathname;

    requests.push({ method, url: rawUrl, timestamp: Date.now() });

    const addr = server.address();
    const port = typeof addr === 'object' && addr ? addr.port : 0;
    const baseUrl = `http://127.0.0.1:${port}`;

    // Health probe (used by backend.rs warm_up)
    if (pathname === '/' || pathname === '/health' || pathname === '/api/health') {
      sendJson(res, 200, { status: 'ok' });
      return;
    }

    // 1. Client config
    if (method === 'GET' && pathname === '/api/client-config') {
      sendJson(res, 200, { curseforgeApiKey: null });
      return;
    }

    // 2. Announcements
    if (method === 'GET' && pathname === '/api/launcher/announcement') {
      sendJson(res, 200, { announcements });
      return;
    }

    // 3. Launcher update check
    if (method === 'GET' && pathname.startsWith('/api/launcher/update/')) {
      if (!updatePayload) {
        res.writeHead(204);
        res.end();
        return;
      }
      const url = updatePayload.url ?? `${baseUrl}/downloads/DLML-mock.exe`;
      const md5 = updatePayload.md5 ?? mockExeMd5;
      sendJson(res, 200, {
        version: updatePayload.version,
        notes: updatePayload.notes,
        platforms: {
          'windows-standalone': { url, md5 },
          'linux-standalone': { url, md5 },
        },
      });
      return;
    }

    if (method === 'GET' && pathname === '/downloads/DLML-mock.exe') {
      res.writeHead(200, {
        'Content-Type': 'application/octet-stream',
        'Content-Length': mockExeBuf.length,
      });
      res.end(mockExeBuf);
      return;
    }

    // 4. Server lobby APIs
    if (method === 'GET' && pathname === '/api/servers/filter-options') {
      sendJson(res, 200, {
        versions: ['1.20.1', '1.21.1'],
        serverTypes: ['vanilla', 'modded'],
        authTypes: ['offline', 'online', 'authlib'],
      });
      return;
    }

    if (method === 'GET' && pathname === '/api/servers/recommended') {
      const hydrated = servers.map((s) =>
        s.id === 102 ? { ...s, authlibApi: `${baseUrl}/yggdrasil` } : s,
      );
      sendJson(res, 200, hydrated);
      return;
    }

    if (method === 'GET' && pathname === '/api/servers') {
      const search = (parsedUrl.searchParams.get('search') ?? '').toLowerCase();
      const version = parsedUrl.searchParams.get('version') ?? '';
      const serverType = parsedUrl.searchParams.get('serverType') ?? '';
      const authType = parsedUrl.searchParams.get('authType') ?? '';
      const page = Math.max(1, Number(parsedUrl.searchParams.get('page') ?? '1') || 1);
      const pageSize = Math.max(1, Number(parsedUrl.searchParams.get('pageSize') ?? '12') || 12);

      const filtered = servers
        .map((s) => (s.id === 102 ? { ...s, authlibApi: `${baseUrl}/yggdrasil` } : s))
        .filter((s) => {
          if (search && !s.name.toLowerCase().includes(search) && !(s.description ?? '').toLowerCase().includes(search)) {
            return false;
          }
          if (version && s.version !== version) return false;
          if (serverType && s.serverType !== serverType) return false;
          if (authType && s.authType !== authType) return false;
          return true;
        });

      const total = filtered.length;
      const totalPages = Math.max(1, Math.ceil(total / pageSize));
      const start = (page - 1) * pageSize;
      sendJson(res, 200, {
        data: filtered.slice(start, start + pageSize),
        total,
        page,
        pageSize,
        totalPages,
      });
      return;
    }

    const packMatch = pathname.match(/^\/api\/servers\/(\d+)\/pack$/);
    if (method === 'GET' && packMatch) {
      res.writeHead(200, {
        'Content-Type': 'application/zip',
        'Content-Length': mockPackBuf.length,
      });
      res.end(mockPackBuf);
      return;
    }

    const serverDetailMatch = pathname.match(/^\/api\/servers\/(\d+)$/);
    if (method === 'GET' && serverDetailMatch) {
      const id = Number(serverDetailMatch[1]);
      const found = servers.find((s) => s.id === id);
      if (!found) {
        sendJson(res, 404, { error: 'Server not found' });
        return;
      }
      const hydrated = found.id === 102 ? { ...found, authlibApi: `${baseUrl}/yggdrasil` } : found;
      sendJson(res, 200, { data: hydrated });
      return;
    }

    // 5. Translations sync APIs
    if (method === 'GET' && pathname === '/api/translations/meta') {
      sendJson(res, 200, {
        snapshotVersion: 'e2e-2026-v1',
        updatedAt: 1700000000,
      });
      return;
    }

    if (method === 'GET' && pathname === '/api/translations/snapshot') {
      sendJson(res, 200, buildMockTranslations());
      return;
    }

    // 6. Yggdrasil (Authlib-Injector) mock APIs
    if (method === 'GET' && (pathname === '/yggdrasil' || pathname === '/yggdrasil/')) {
      sendJson(res, 200, {
        meta: {
          serverName: 'E2E Mock Yggdrasil',
          implementationName: 'dawnland-e2e-yggdrasil',
          implementationVersion: '1.0.0',
        },
        skinDomains: ['127.0.0.1', 'localhost'],
        signaturePublickey: '',
      });
      return;
    }

    if (method === 'POST' && pathname === '/yggdrasil/authserver/authenticate') {
      const body = await readJsonBody(req);
      const clientToken = typeof body.clientToken === 'string' && body.clientToken ? body.clientToken : 'e2e-client-token';
      const profile = { id: '0123456789abcdef0123456789abcdef', name: 'YggTester' };
      sendJson(res, 200, {
        accessToken: 'e2e-ygg-access-token',
        clientToken,
        availableProfiles: [profile],
        selectedProfile: profile,
        user: { id: 'e2e-user-id', properties: [] },
      });
      return;
    }

    if (method === 'POST' && pathname === '/yggdrasil/authserver/validate') {
      res.writeHead(204);
      res.end();
      return;
    }

    if (method === 'POST' && pathname === '/yggdrasil/authserver/refresh') {
      const body = await readJsonBody(req);
      const clientToken = typeof body.clientToken === 'string' && body.clientToken ? body.clientToken : 'e2e-client-token';
      const profile = { id: '0123456789abcdef0123456789abcdef', name: 'YggTester' };
      sendJson(res, 200, {
        accessToken: 'e2e-ygg-access-token-refreshed',
        clientToken,
        selectedProfile: profile,
      });
      return;
    }

    if (method === 'GET' && pathname.startsWith('/yggdrasil/sessionserver/session/minecraft/profile/')) {
      sendJson(res, 200, {
        id: '0123456789abcdef0123456789abcdef',
        name: 'YggTester',
        properties: [],
      });
      return;
    }

    // 7. Modrinth CDN mock mirror (enabled under #[cfg(feature = "e2e")] when DAWNLAND_E2E_MODRINTH_CDN_BASE is set)
    if ((method === 'GET' || method === 'HEAD') && pathname.startsWith('/modrinth-cdn/')) {
      const segments = pathname.split('/');
      const rawFilename = segments[segments.length - 1] || 'mock.jar';
      const filename = decodeURIComponent(rawFilename);
      const lower = filename.toLowerCase();

      let payload: Buffer;
      let contentType = 'application/octet-stream';

      if (lower.endsWith('.zip')) {
        contentType = 'application/zip';
        const desc = lower.includes('bare') ? 'Bare Bones' : `E2E Mock Pack (${filename})`;
        payload = buildZipBuffer([
          {
            name: 'pack.mcmeta',
            content: JSON.stringify({ pack: { pack_format: 34, description: desc } }),
          },
          {
            name: 'assets/minecraft/texts/splashes.txt',
            content: 'E2E Splash!\n',
          },
        ]);
      } else {
        contentType = 'application/java-archive';
        let modId = filename.replace(/\.jar$/i, '').toLowerCase().replace(/[^a-z0-9_]/g, '_').slice(0, 32) || 'e2e_mod';
        let modName = filename.replace(/\.jar$/i, '');
        if (lower.includes('jei')) {
          modId = 'jei';
          modName = 'Just Enough Items';
        } else if (lower.includes('appleskin')) {
          modId = 'appleskin';
          modName = 'AppleSkin';
        } else if (lower.includes('fabric-api') || lower.includes('fabric_api')) {
          modId = 'fabric-api';
          modName = 'Fabric API';
        } else if (lower.includes('mezz')) {
          modId = 'mezzconfig';
          modName = 'MezzConfig';
        }
        const safeModId = modId.replace(/-/g, '_');
        payload = buildZipBuffer([
          {
            name: 'META-INF/MANIFEST.MF',
            content: 'Manifest-Version: 1.0\r\nCreated-By: Dawnland-E2E\r\n\r\n',
          },
          {
            name: 'fabric.mod.json',
            content: JSON.stringify({
              schemaVersion: 1,
              id: modId,
              version: '1.0.0',
              name: modName,
              description: `E2E mock mod for ${filename}`,
              environment: '*',
            }),
          },
          {
            name: 'META-INF/neoforge.mods.toml',
            content: `modLoader="javafml"\nloaderVersion="[1,)"\nlicense="MIT"\n\n[[mods]]\nmodId="${safeModId}"\nversion="1.0.0"\ndisplayName="${modName}"\n`,
          },
        ]);
      }

      res.writeHead(200, {
        'Content-Type': contentType,
        'Content-Length': payload.length,
        'Accept-Ranges': 'bytes',
      });
      if (method === 'HEAD') {
        res.end();
      } else {
        res.end(payload);
      }
      return;
    }

    // 8. OpenAI-compatible AI mock APIs
    if (method === 'GET' && pathname === '/ai/v1/models') {
      sendJson(res, 200, {
        object: 'list',
        data: [
          { id: 'e2e-mock-gpt', object: 'model', owned_by: 'e2e' },
          { id: 'e2e-mock-claude', object: 'model', owned_by: 'e2e' },
        ],
      });
      return;
    }

    if (method === 'POST' && pathname === '/ai/v1/chat/completions') {
      const body = await readJsonBody(req);
      const messageText =
        '[E2E AI Diagnosis] Root cause: simulated crash flag -De2e.crash=true triggered a non-zero exit (code 1). Remove -De2e.crash=true from JVM arguments.';

      if (body.stream === false) {
        sendJson(res, 200, {
          id: 'chatcmpl-e2e-1',
          object: 'chat.completion',
          choices: [
            {
              index: 0,
              message: { role: 'assistant', content: messageText },
              finish_reason: 'stop',
            },
          ],
        });
        return;
      }

      res.writeHead(200, {
        'Content-Type': 'text/event-stream; charset=utf-8',
        'Cache-Control': 'no-cache',
        Connection: 'keep-alive',
      });
      const chunk1 = {
        choices: [{ delta: { content: '[E2E AI Diagnosis] ' } }],
      };
      const chunk2 = {
        choices: [{ delta: { content: 'Root cause: simulated crash flag -De2e.crash=true triggered a non-zero exit (code 1).' } }],
      };
      res.write(`data: ${JSON.stringify(chunk1)}\n\n`);
      res.write(`data: ${JSON.stringify(chunk2)}\n\n`);
      res.write('data: [DONE]\n\n');
      res.end();
      return;
    }

    sendJson(res, 404, { error: `Unhandled mock route: ${method} ${pathname}` });
  });

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve());
  });

  const addr = server.address();
  if (!addr || typeof addr === 'string') {
    throw new Error('Failed to bind mock backend server');
  }
  const baseUrl = `http://127.0.0.1:${addr.port}`;

  return {
    baseUrl,
    yggdrasilUrl: `${baseUrl}/yggdrasil`,
    aiBaseUrl: `${baseUrl}/ai/v1`,
    setUpdatePayload(payload: MockUpdatePayload | null) {
      updatePayload = payload;
    },
    setAnnouncements(items: string[]) {
      announcements = [...items];
    },
    resetState() {
      updatePayload = null;
      announcements = [...DEFAULT_ANNOUNCEMENTS];
      requests = [];
    },
    getRequests(prefix?: string) {
      if (!prefix) return [...requests];
      return requests.filter((r) => r.url.startsWith(prefix));
    },
    close() {
      return new Promise<void>((resolve) => {
        server.close(() => resolve());
      });
    },
  };
}
