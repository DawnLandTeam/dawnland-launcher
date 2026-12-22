import type { InspectedDropFile } from '../types';

export type ModIncompatReason = 'vanilla' | 'loader' | 'mcVersion';

export interface ModIncompatIssue {
  file: InspectedDropFile;
  reasons: ModIncompatReason[];
  modLoader?: string | null;
  requiredMcVersion?: string | null;
}

export interface CompatTargetInstance {
  loaderType: string;
  mcVersion: string;
}

/** Parse a Minecraft version like `1.20.1` / `26.1.2` into numeric parts. Snapshots return null. */
function parseVersion(v: string): number[] | null {
  const cleaned = v.trim().replace(/^v/i, '');
  if (!/^\d+(\.\d+)*$/.test(cleaned)) return null;
  return cleaned.split('.').map(Number);
}

function compareVersions(a: number[], b: number[]): number {
  const len = Math.max(a.length, b.length);
  for (let i = 0; i < len; i++) {
    const x = a[i] ?? 0;
    const y = b[i] ?? 0;
    if (x !== y) return x < y ? -1 : 1;
  }
  return 0;
}

function extractMavenSegments(range: string): string[] {
  const segments: string[] = [];
  let start = -1;
  for (let i = 0; i < range.length; i++) {
    const ch = range[i];
    if (ch === '[' || ch === '(') {
      start = i;
    } else if (start !== -1 && (ch === ']' || ch === ')')) {
      segments.push(range.slice(start, i + 1));
      start = -1;
    }
  }
  return segments;
}

function parseOptionalVersionBound(raw: string): { valid: boolean; version: number[] | null } {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { valid: true, version: null };
  }
  const version = parseVersion(trimmed);
  return { valid: version !== null, version };
}

function satisfiesLowerBound(target: number[], bound: number[], inclusive: boolean): boolean {
  const cmp = compareVersions(target, bound);
  return inclusive ? cmp >= 0 : cmp > 0;
}

function satisfiesUpperBound(target: number[], bound: number[], inclusive: boolean): boolean {
  const cmp = compareVersions(target, bound);
  return inclusive ? cmp <= 0 : cmp < 0;
}

function matchMavenSegment(seg: string, target: number[]): boolean | null {
  const lowerInc = seg.startsWith('[');
  const upperInc = seg.endsWith(']');
  const inner = seg.slice(1, -1);
  const [loRaw, hiRaw] = inner.includes(',') ? inner.split(',') : [inner, inner];
  const lower = parseOptionalVersionBound(loRaw);
  const upper = parseOptionalVersionBound(hiRaw);
  if (!lower.valid || !upper.valid) {
    return null;
  }
  if (lower.version && !satisfiesLowerBound(target, lower.version, lowerInc)) {
    return false;
  }
  if (upper.version && !satisfiesUpperBound(target, upper.version, upperInc)) {
    return false;
  }
  return true;
}

/** Maven-style range used by Forge/NeoForge, e.g. `[1.20.1,1.21)` or `[1.20.1]`. */
function matchMavenRange(range: string, target: number[]): boolean | null {
  const segments = extractMavenSegments(range);
  if (segments.length === 0) return null;
  for (const seg of segments) {
    const matched = matchMavenSegment(seg, target);
    if (matched === null) return null;
    if (matched) return true;
  }
  return false;
}

const SEMVER_OPS = ['>=', '<=', '>', '<', '=', '~', '^'] as const;

function matchWildcardVersion(verStr: string, target: number[]): boolean | null {
  const fixed: number[] = [];
  for (const part of verStr.split('.')) {
    if (/^[xX*]$/.test(part)) break;
    if (!/^\d+$/.test(part)) return null;
    fixed.push(Number(part));
  }
  return fixed.every((n, i) => (target[i] ?? 0) === n);
}

function matchTildeVersion(ver: number[], target: number[], cmp: number): boolean {
  if (cmp < 0) return false;
  const prefixLen = Math.max(ver.length - 1, 2);
  return ver.slice(0, prefixLen).every((n, i) => (target[i] ?? 0) === n);
}

function matchCaretVersion(ver: number[], target: number[], cmp: number): boolean {
  if (cmp < 0) return false;
  const major = ver[0] ?? 0;
  const minor = ver[1] ?? 0;
  const patch = ver[2] ?? 0;
  if (major > 0) {
    return (target[0] ?? 0) === major;
  }
  if (minor > 0) {
    return (target[0] ?? 0) === 0 && (target[1] ?? 0) === minor;
  }
  return (target[0] ?? 0) === 0 && (target[1] ?? 0) === 0 && (target[2] ?? 0) === patch;
}

/** Single Fabric/Quilt style predicate, e.g. `>=1.20`, `~1.20.1`, `1.20.x`, `1.20.1`. */
function matchSemverPredicate(pred: string, target: number[]): boolean | null {
  const p = pred.trim();
  if (!p || p === '*') return true;
  const op = SEMVER_OPS.find((candidate) => p.startsWith(candidate)) ?? '';
  const rawVer = p.slice(op.length).trimStart();
  if (!rawVer) return null;

  const dashIdx = rawVer.indexOf('-');
  const verStr = dashIdx === -1 ? rawVer : rawVer.slice(0, dashIdx);
  if (/[xX*]/.test(verStr)) {
    return matchWildcardVersion(verStr, target);
  }

  const ver = parseVersion(verStr);
  if (!ver) return null;
  const c = compareVersions(target, ver);
  switch (op) {
    case '>=': return c >= 0;
    case '<=': return c <= 0;
    case '>': return c > 0;
    case '<': return c < 0;
    case '~': return matchTildeVersion(ver, target, c);
    case '^': return matchCaretVersion(ver, target, c);
    default:
      // Exact version; treat `1.20` as matching `1.20` only.
      return c === 0;
  }
}

function evaluateSemverAlternative(alt: string, target: number[]): boolean | null {
  const preds = alt.trim().split(/\s+/).filter(Boolean);
  if (preds.length === 0) return null;

  let allOk = true;
  for (const pred of preds) {
    const r = matchSemverPredicate(pred, target);
    if (r === null) return null;
    if (!r) allOk = false;
  }
  return allOk;
}

/**
 * Check whether the target MC version satisfies a mod's declared requirement.
 * Returns `null` when the requirement cannot be reliably parsed (no warning shown).
 */
export function isMcVersionSatisfied(requirement: string, mcVersion: string): boolean | null {
  const target = parseVersion(mcVersion);
  const req = requirement.trim();
  if (!target || !req) return null;

  if (/^[[(]/.test(req)) {
    return matchMavenRange(req, target);
  }

  // `||` separated alternatives, each may be space separated AND predicates.
  let anyParsed = false;
  for (const alt of req.split('||')) {
    const res = evaluateSemverAlternative(alt, target);
    if (res === null) continue;
    anyParsed = true;
    if (res) return true;
  }
  return anyParsed ? false : null;
}

function isLoaderCompatible(modLoader: string, instanceLoader: string): boolean {
  const m = modLoader.toLowerCase();
  const i = instanceLoader.toLowerCase();
  // Quilt can load Fabric mods
  return m === i || (i === 'quilt' && m === 'fabric');
}

function buildLoaderLookupOrder(matchedLoader: string | undefined, instLoader: string): string[] {
  const lookupOrder: string[] = [];
  if (matchedLoader) lookupOrder.push(matchedLoader.toLowerCase());
  if (instLoader && !lookupOrder.includes(instLoader)) lookupOrder.push(instLoader);
  if (instLoader === 'quilt' && !lookupOrder.includes('fabric')) lookupOrder.push('fabric');
  return lookupOrder;
}

function lookupCaseInsensitiveVersion(
  map: Record<string, string>,
  keyLower: string,
): string | undefined {
  for (const [k, v] of Object.entries(map)) {
    if (k.toLowerCase() === keyLower && v) {
      return v;
    }
  }
  return undefined;
}

function findMcVersionRequirement(
  file: InspectedDropFile,
  matchedLoader: string | undefined,
  instLoader: string,
): string | null | undefined {
  const map = file.detectedMcVersions;
  if (map && Object.keys(map).length > 0) {
    const lookupOrder = buildLoaderLookupOrder(matchedLoader, instLoader);
    for (const keyLower of lookupOrder) {
      const matched = lookupCaseInsensitiveVersion(map, keyLower);
      if (matched) return matched;
    }
    // If loaders were matched (e.g. universal TIL Forge entry) without an entry in `detectedMcVersions`,
    // avoid falsely checking another loader's range (like Fabric >=1.16.5 on Forge 1.12.2).
    if (matchedLoader) return null;
  }
  return file.detectedMcVersion;
}

function extractCandidateLoaders(file: InspectedDropFile): string[] {
  if (file.detectedLoaders && file.detectedLoaders.length > 0) {
    return file.detectedLoaders;
  }
  return file.detectedLoader ? [file.detectedLoader] : [];
}

function evaluateModCompatibility(
  file: InspectedDropFile,
  instLoader: string,
  mcVersion: string,
): ModIncompatIssue | null {
  const reasons: ModIncompatReason[] = [];
  const candidateLoaders = extractCandidateLoaders(file);

  let matchedLoader: string | undefined;
  if (instLoader === 'vanilla' || instLoader === '') {
    reasons.push('vanilla');
  } else if (candidateLoaders.length > 0) {
    matchedLoader =
      candidateLoaders.find((l) => l.toLowerCase() === instLoader) ??
      candidateLoaders.find((l) => isLoaderCompatible(l, instLoader));
    if (!matchedLoader) {
      reasons.push('loader');
    }
  }

  const mcRequirement = findMcVersionRequirement(file, matchedLoader, instLoader);
  if (mcRequirement && mcVersion && isMcVersionSatisfied(mcRequirement, mcVersion) === false) {
    reasons.push('mcVersion');
  }

  if (reasons.length === 0) {
    return null;
  }
  return {
    file,
    reasons,
    modLoader: candidateLoaders.length > 0 ? candidateLoaders.join(' / ') : file.detectedLoader,
    requiredMcVersion: mcRequirement ?? file.detectedMcVersion,
  };
}

/** Collect incompatibility issues for dropped Mod files against the target instance. */
export function findIncompatibleMods(
  files: InspectedDropFile[],
  instance: CompatTargetInstance,
): ModIncompatIssue[] {
  const issues: ModIncompatIssue[] = [];
  const instLoader = (instance.loaderType || '').toLowerCase();

  for (const file of files) {
    if (file.kind !== 'Mod') continue;
    const issue = evaluateModCompatibility(file, instLoader, instance.mcVersion);
    if (issue) {
      issues.push(issue);
    }
  }
  return issues;
}
