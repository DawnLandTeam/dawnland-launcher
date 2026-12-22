import { test as base, chromium, type Page, type Browser } from '@playwright/test';
import { spawn, execFileSync, type ChildProcess } from 'child_process';
import path from 'path';
import fs from 'fs';
import { startMockBackend, type MockBackendServer } from './fixtures/mock-backend';

export function resolveSafePath(baseDir: string, ...segments: string[]): string {
  if (segments.some(segment => segment.split(/[\\/]/).some(part => /^\.\.[\s.]*$/.test(part)))) {
    throw new Error('Path traversal (...) is not allowed');
  }
  const input = path.join(...segments);
  if (path.isAbsolute(input) || /[<>:"|?*]/.test(input)) {
    throw new Error('Invalid path segment');
  }
  const resolvedPath = path.resolve(baseDir, input);
  
  const baseDirWithSep = baseDir.endsWith(path.sep) ? baseDir : baseDir + path.sep;
  if (resolvedPath !== baseDir && !resolvedPath.startsWith(baseDirWithSep)) {
    throw new Error('Path traversal detected');
  }
  return resolvedPath;
}

function cleanupWorkerProcesses(workerIndex: number) {
  const safeWorkerIndex = parseInt(String(workerIndex), 10);
  if (isNaN(safeWorkerIndex) || safeWorkerIndex < 0 || safeWorkerIndex > 1000) {
    return;
  }
  if (process.platform === 'win32') {
    try {
      // Terminate any detached WebView2 child processes scoped strictly to this worker sandbox
      // Use execFileSync with fixed binary to avoid shell evaluation and prevent command injection
      // nosemgrep: javascript.lang.security.detect-child-process
      execFileSync(
        'powershell.exe',
        [
          '-NoProfile',
          '-NonInteractive',
          '-Command',
          `Get-CimInstance Win32_Process | Where-Object { $_.Name -like '*webview2*' -and ($_.CommandLine -like '*worker-${safeWorkerIndex}\\*' -or $_.CommandLine -like '*worker-${safeWorkerIndex}/*') } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }`,
        ],
        { stdio: 'ignore' }
      );
    } catch (e) {
      // Ignore
    }
  }
}

async function forceKillChildProcess(childProcess: ChildProcess, workerIndex?: number) {
  if (childProcess.pid) {
    if (process.platform === 'win32') {
      try {
        const safePid = parseInt(String(childProcess.pid), 10);
        if (Number.isInteger(safePid) && safePid > 0) {
          // nosemgrep: javascript.lang.security.detect-child-process
          execFileSync('taskkill', ['/pid', String(safePid), '/T', '/F'], { stdio: 'ignore' });
        }
      } catch (e) {
        // Ignore if process is already dead
      }
    } else {
      // Attempt graceful shutdown first
      childProcess.kill('SIGTERM');
      await new Promise(resolve => setTimeout(resolve, 1000));
      try {
        // Sending signal 0 checks if process still exists
        process.kill(childProcess.pid, 0);
        childProcess.kill('SIGKILL');
      } catch (e) {
        // Process already dead
      }
    }
  }
  if (workerIndex !== undefined) {
    cleanupWorkerProcesses(workerIndex);
  }
}

function readTail(filePath: string, maxChars: number): string {
  try {
    if (!fs.existsSync(filePath)) return '';
    const content = fs.readFileSync(filePath, 'utf8');
    return content.length > maxChars ? content.slice(-maxChars) : content;
  } catch {
    return '';
  }
}

function persistAndReadTauriDiagnostics(
  e2eTempDir: string,
  tauriLogPath: string,
  safeWorkerIndex: number,
): string {
  const sections: string[] = [];
  const stdoutStderr = readTail(tauriLogPath, 8000).trim();
  if (stdoutStderr) {
    sections.push(`=== stdout/stderr (${path.basename(tauriLogPath)}) ===\n${stdoutStderr}`);
  }

  try {
    const logsDir = path.join(e2eTempDir, '.dawnland', 'logs');
    if (fs.existsSync(logsDir)) {
      const logFiles = fs
        .readdirSync(logsDir)
        .filter((name) => name.startsWith('dawnland.log'))
        .map((name) => {
          const full = path.join(logsDir, name);
          return { name, full, mtimeMs: fs.statSync(full).mtimeMs };
        })
        .sort((a, b) => b.mtimeMs - a.mtimeMs);
      if (logFiles.length > 0) {
        const newest = logFiles[0];
        const fileLog = readTail(newest.full, 4000).trim();
        if (fileLog) {
          sections.push(`=== launcher log (${newest.name}) ===\n${fileLog}`);
        }
      }
    }
  } catch {
    // Best-effort diagnostic collection
  }

  const combined = sections.join('\n\n');
  try {
    const destLogPath = resolveSafePath(process.cwd(), 'e2e', `tauri-worker-${safeWorkerIndex}-last.log`);
    fs.writeFileSync(
      destLogPath,
      combined || '[e2e] No stdout/stderr or .dawnland/logs/dawnland.log* output captured.\n',
      'utf8',
    );
  } catch {
    // Ignore write failure during teardown
  }

  if (!combined) {
    return '(no Tauri stdout/stderr or .dawnland/logs/dawnland.log* output captured)';
  }
  return combined.length > 1200 ? combined.slice(-1200) : combined;
}

// Export helper function to wait for and dismiss startup updater modal
export async function waitAndDismissUpdateModal(page: Page, timeoutMs = 7000) {
  // 1. Check and dismiss Privacy Policy if shown
  const privacyBtn = page.locator(
    '.z-\\[100\\] button:has-text("拒绝并继续"), .z-\\[100\\] button:has-text("Agree"), .z-\\[100\\] button:has-text("同意")'
  ).first();
  try {
    if (await privacyBtn.isVisible({ timeout: 1500 })) {
      await privacyBtn.click({ force: true });
      await privacyBtn.waitFor({ state: 'hidden', timeout: 3000 });
      await page.waitForTimeout(300);
    }
  } catch {}

  // 2. Explicitly wait for the startup update modal to pop up and close it before continuing
  const updaterModalBtn = page.locator(
    '.z-\\[100\\] button:has-text("稍后再说"), .z-\\[100\\] button:has-text("Later"), .z-\\[100\\] button:has-text("Remind Me Later")'
  ).first();
  try {
    await updaterModalBtn.waitFor({ state: 'visible', timeout: timeoutMs });
    await updaterModalBtn.click({ force: true });
    await updaterModalBtn.waitFor({ state: 'hidden', timeout: 5000 });
    await page.waitForTimeout(500);
  } catch {
    // If update modal did not pop up within timeout (e.g. offline / no update available), proceed safely
  }
}

// Define worker-level fixtures
type WorkerFixtures = {
  sharedApp: { page: Page; mockBackend: MockBackendServer; appDataDir: string; e2eTempDir: string };
};

type TestFixtures = {
  page: Page;
  mockBackend: MockBackendServer;
  appDataDir: string;
  e2eTempDir: string;
};

/**
 * Helper to invoke a Tauri IPC command from the WebView context.
 */
export async function invokeTauri<T = unknown>(
  page: Page,
  command: string,
  args?: Record<string, unknown>,
): Promise<T> {
  return page.evaluate(
    async ({ cmd, payload }) => {
      const tauri = (window as unknown as {
        __TAURI_INTERNALS__?: { invoke: (c: string, p?: Record<string, unknown>) => Promise<unknown> };
      }).__TAURI_INTERNALS__;
      if (!tauri?.invoke) {
        throw new Error('__TAURI_INTERNALS__.invoke is not available in WebView context');
      }
      return tauri.invoke(cmd, payload);
    },
    { cmd: command, payload: args },
  ) as Promise<T>;
}

// Export a custom test fixture that provisions a clean Tauri process per worker
export const test = base.extend<TestFixtures, WorkerFixtures>({
  sharedApp: [
    async ({}, use, workerInfo) => {
      // Explicitly parse and sanitize the worker index to ensure no command injection taint exists
      const safeWorkerIndex = parseInt(String(workerInfo.workerIndex), 10);
      if (isNaN(safeWorkerIndex)) throw new Error("Invalid worker index");

      const port = 9222 + safeWorkerIndex; // Ensure unique port per worker
      
      // 1. Create a unique sandbox directory for this worker (persists across tests in the same worker)
      const e2eTempDir = resolveSafePath(process.cwd(), 'e2e', '.temp', `worker-${safeWorkerIndex}`);
      // Clean up previous runs if any
      if (fs.existsSync(e2eTempDir)) {
        try {
          fs.rmSync(e2eTempDir, { recursive: true, force: true });
        } catch (e) {
          // If locked, run worker-specific process cleanup directly then retry
          cleanupWorkerProcesses(safeWorkerIndex);
          await new Promise(resolve => setTimeout(resolve, 500));
          fs.rmSync(e2eTempDir, { recursive: true, force: true });
        }
      }
      fs.mkdirSync(e2eTempDir, { recursive: true });

      // 2. Copy the executable to the sandbox directory to isolate data
      const originalExePath = resolveSafePath(process.cwd(), 'src-tauri', 'target', 'release', 'DLML.exe');
      if (!fs.existsSync(originalExePath)) {
        throw new Error(`Executable not found at ${originalExePath}. Did you run 'pnpm run build:e2e'?`);
      }
      
      const sandboxExePath = resolveSafePath(e2eTempDir, 'DLML.exe');
      fs.copyFileSync(originalExePath, sandboxExePath);

      // Also copy dawnland_launcher_lib.dll if it exists beside DLML.exe
      const dllPath = resolveSafePath(process.cwd(), 'src-tauri', 'target', 'release', 'dawnland_launcher_lib.dll');
      if (fs.existsSync(dllPath)) {
        fs.copyFileSync(dllPath, resolveSafePath(e2eTempDir, 'dawnland_launcher_lib.dll'));
      }

      // 3. Start local deterministic loopback mock backend & create isolated app-data dir
      const mockBackend = await startMockBackend();
      const appDataDir = resolveSafePath(e2eTempDir, 'app-data');
      fs.mkdirSync(appDataDir, { recursive: true });

      // Set environment variables to open isolated WebView2 debugging port, data directory, and mock backend
      const ebWebViewDir = resolveSafePath(e2eTempDir, 'EBWebView');
      const env = { 
        ...process.env,
        WEBVIEW2_USER_DATA_FOLDER: ebWebViewDir,
        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
        DAWNLAND_E2E_CDP_PORT: String(port),
        DAWNLAND_E2E_WEBVIEW_DATA_DIR: ebWebViewDir,
        VITE_WEB_BACKEND_URL: mockBackend.baseUrl,
        VITE_WEB_BACKEND_FALLBACK_URL: '',
        DAWNLAND_E2E_APP_DATA_DIR: appDataDir,
        DAWNLAND_E2E_MODRINTH_CDN_BASE: `${mockBackend.baseUrl}/modrinth-cdn`,
      };
      
      // 4. Start the copied executable with sandbox as CWD
      // (Security Note: sandboxExePath is locally constructed and isolated from user input)
      const tauriLogPath = resolveSafePath(e2eTempDir, `tauri-worker-${safeWorkerIndex}.log`);
      const tauriLogStream = fs.createWriteStream(tauriLogPath, { flags: 'a' });

      // nosemgrep: javascript.lang.security.detect-child-process
      const childProcess: ChildProcess = spawn(sandboxExePath, [], { 
        env,
        cwd: e2eTempDir,
        stdio: ['ignore', 'pipe', 'pipe']
      });

      if (childProcess.stdout) {
        childProcess.stdout.pipe(tauriLogStream);
      }

      if (childProcess.stderr) {
        childProcess.stderr.pipe(tauriLogStream);
      }

      const childExitState: {
        info: { code: number | null; signal: NodeJS.Signals | null; spawnError?: string } | null;
      } = { info: null };
      childProcess.on('error', (err) => {
        childExitState.info = { code: null, signal: null, spawnError: err.message };
      });
      childProcess.on('exit', (code, signal) => {
        if (!childExitState.info) {
          childExitState.info = { code, signal };
        }
      });

      childProcess.on('close', () => {
        tauriLogStream.end();
      });

      // 5. Wait for the CDP port to become available
      let browser: Browser | null = null;
      const maxRetries = 40;
      const retryDelay = 500;
      let lastError: unknown = null;
      let attempts = 0;

      for (let i = 0; i < maxRetries; i++) {
        attempts = i + 1;
        if (childExitState.info !== null) {
          break;
        }
        try {
          // Force IPv4 loopback to avoid ECONNREFUSED ::1 issues on Node 17+
          browser = await chromium.connectOverCDP(`http://127.0.0.1:${port}`, { timeout: 1500 });
          break;
        } catch (e) {
          lastError = e;
          // eslint-disable-next-line no-console
          const errMsg = e instanceof Error ? e.message.replace(/\n/g, ' | ') : String(e);
          console.warn(`[e2e] Waiting for CDP port ${port}... (attempt ${attempts}/${maxRetries}) - ${errMsg}`);
          if (childExitState.info !== null) {
            break;
          }
          await new Promise(resolve => setTimeout(resolve, retryDelay));
        }
      }

      if (!browser) {
        const exitInfo = childExitState.info;
        await forceKillChildProcess(childProcess, safeWorkerIndex);
        tauriLogStream.end();
        await mockBackend.close().catch(() => {});
        await new Promise(resolve => setTimeout(resolve, 300));
        const diag = persistAndReadTauriDiagnostics(e2eTempDir, tauriLogPath, safeWorkerIndex);
        const exitSummary = exitInfo
          ? `Process exited early (code=${exitInfo.code}, signal=${exitInfo.signal}${exitInfo.spawnError ? `, spawnError=${exitInfo.spawnError}` : ''}). `
          : 'Process remained alive without opening CDP (on Windows CI, verify runner is not in Session 0 service mode and WebView2 Runtime is installed). ';
        throw new Error(
          `Failed to connect to CDP port ${port} after ${attempts} attempt(s). ${exitSummary}` +
          `Last error: ${lastError instanceof Error ? lastError.message : String(lastError)}\n` +
          `Recent Tauri diagnostics:\n${diag}`
        );
      }

      let defaultContext = browser.contexts()[0];
      let page = defaultContext?.pages()[0];
      let pageRetries = 20;
      
      while ((!defaultContext || !page) && pageRetries > 0) {
        await new Promise(resolve => setTimeout(resolve, 500));
        defaultContext = browser.contexts()[0];
        page = defaultContext?.pages()[0];
        pageRetries--;
      }

      if (!defaultContext || !page) {
        await forceKillChildProcess(childProcess, safeWorkerIndex);
        tauriLogStream.end();
        await mockBackend.close().catch(() => {});
        await new Promise(resolve => setTimeout(resolve, 300));
        const diag = persistAndReadTauriDiagnostics(e2eTempDir, tauriLogPath, safeWorkerIndex);
        throw new Error(
          `Failed to attach to default CDP context/page after waiting. App may have crashed or failed to load Webview.\n` +
          `Recent Tauri diagnostics:\n${diag}`
        );
      }

      page.on('console', msg => {
        if (msg.type() === 'error') {
          // eslint-disable-next-line no-console
          console.warn(`[BROWSER error] ${msg.text()}`);
        }
      });

      // Auto-dismiss Privacy Policy modal if it appears at any time
      await page.addLocatorHandler(
        page.locator('.z-\\[100\\] button:has-text("拒绝并继续"), .z-\\[100\\] button:has-text("Agree")'),
        async (btn) => {
          await btn.click({ force: true }).catch(() => {});
        }
      );

      // Note: Do NOT register an unconditional addLocatorHandler for UpdaterModal here,
      // because the local mock backend returns 204 by default and tests like 02-updater
      // explicitly verify the UpdaterModal when mockBackend.setUpdatePayload(...) is set.

      // Wait for page to finish loading and wait for startup updater modal to pop up & dismiss it
      await page.waitForLoadState('domcontentloaded');
      await waitAndDismissUpdateModal(page, 7000);

      // 6. Provide the shared app to the tests running in this worker
      await use({ page, mockBackend, appDataDir, e2eTempDir });

      // 7. Cleanup after all tests in this worker complete
      await browser.close();
      await mockBackend.close().catch(() => {});
      
      // Forcefully kill the entire process tree (especially critical on Windows to release file locks)
      await forceKillChildProcess(childProcess, safeWorkerIndex);
      
      // Give the process a moment to exit before deleting the folder
      await new Promise(resolve => setTimeout(resolve, 1500));
      
      try {
        if (fs.existsSync(tauriLogPath)) {
          fs.copyFileSync(tauriLogPath, resolveSafePath(process.cwd(), 'e2e', `tauri-worker-${safeWorkerIndex}-last.log`));
        }
      } catch {}

      try {
        fs.rmSync(e2eTempDir, { recursive: true, force: true });
      } catch (e) {
        // eslint-disable-next-line no-console
        console.warn(`[e2e] Failed to cleanup temp dir ${e2eTempDir}:`, e);
      }
    },
    { scope: 'worker' } // This makes it initialize once per worker!
  ],

  // Override the test-level `page` fixture to just return our shared worker page
  page: async ({ sharedApp }, use) => {
    // If an updater modal is currently visible, dismiss it before starting test
    const updateModalBtn = sharedApp.page.locator(
      '.z-\\[100\\] button:has-text("稍后再说"), .z-\\[100\\] button:has-text("Later"), .z-\\[100\\] button:has-text("Remind Me Later")'
    ).first();
    if (await updateModalBtn.isVisible().catch(() => false)) {
      await updateModalBtn.click({ force: true }).catch(() => {});
      await updateModalBtn.waitFor({ state: 'hidden', timeout: 3000 }).catch(() => {});
    }
    await use(sharedApp.page);
  },

  mockBackend: async ({ sharedApp }, use) => {
    await use(sharedApp.mockBackend);
  },

  appDataDir: async ({ sharedApp }, use) => {
    await use(sharedApp.appDataDir);
  },

  e2eTempDir: async ({ sharedApp }, use) => {
    await use(sharedApp.e2eTempDir);
  },
});

export { expect } from '@playwright/test';
