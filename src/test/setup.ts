type StorageKey = 'localStorage' | 'sessionStorage';

function isValidStorage(value: unknown): value is Storage {
  if (typeof value !== 'object' || value === null) {
    return false;
  }
  const candidate = value as Partial<Storage>;
  return (
    typeof candidate.getItem === 'function' &&
    typeof candidate.setItem === 'function' &&
    typeof candidate.removeItem === 'function' &&
    typeof candidate.clear === 'function' &&
    typeof candidate.key === 'function'
  );
}

function readStorageSafely(target: object | undefined, key: StorageKey): Storage | null {
  if (!target) {
    return null;
  }
  try {
    const candidate = Reflect.get(target, key);
    return isValidStorage(candidate) ? candidate : null;
  } catch {
    return null;
  }
}

function createMemoryStorage(): Storage {
  const store = new Map<string, string>();
  return {
    get length(): number {
      return store.size;
    },
    clear(): void {
      store.clear();
    },
    getItem(key: string): string | null {
      const normalizedKey = String(key);
      return store.has(normalizedKey) ? (store.get(normalizedKey) ?? null) : null;
    },
    key(index: number): string | null {
      if (index < 0 || index >= store.size) {
        return null;
      }
      return Array.from(store.keys())[index] ?? null;
    },
    removeItem(key: string): void {
      store.delete(String(key));
    },
    setItem(key: string, value: string): void {
      store.set(String(key), String(value));
    },
  };
}

function ensureWebStorage(key: StorageKey): void {
  const windowTarget = typeof globalThis.window === 'object' && globalThis.window !== null
    ? globalThis.window
    : undefined;

  const existingGlobal = readStorageSafely(globalThis, key);
  const existingWindow = readStorageSafely(windowTarget, key);
  const resolvedStorage = existingWindow ?? existingGlobal ?? createMemoryStorage();

  if (!existingGlobal) {
    Object.defineProperty(globalThis, key, {
      configurable: true,
      enumerable: true,
      writable: true,
      value: resolvedStorage,
    });
  }

  if (windowTarget && !existingWindow) {
    Object.defineProperty(windowTarget, key, {
      configurable: true,
      enumerable: true,
      writable: true,
      value: resolvedStorage,
    });
  }
}

ensureWebStorage('localStorage');
ensureWebStorage('sessionStorage');
