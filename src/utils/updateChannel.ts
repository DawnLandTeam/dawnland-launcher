export type UpdateChannel = 'stable' | 'prerelease';

interface ParsedSemver {
  major: number;
  minor: number;
  patch: number;
  pre: string[];
}

const SEMVER_REGEX =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z.-]+))?(?:\+([0-9A-Za-z.-]+))?$/;
const IDENTIFIER_REGEX = /^[0-9A-Za-z-]+$/;
const NUMERIC_IDENTIFIER_REGEX = /^(0|[1-9]\d*)$/;
const ALL_DIGITS_REGEX = /^\d+$/;

function parsePrereleaseParts(preRaw: string | undefined): string[] | null {
  if (preRaw === undefined) {
    return [];
  }
  const pre = preRaw.split('.');
  for (const part of pre) {
    if (!part || !IDENTIFIER_REGEX.test(part)) {
      return null;
    }
    if (ALL_DIGITS_REGEX.test(part) && !NUMERIC_IDENTIFIER_REGEX.test(part)) {
      return null;
    }
  }
  return pre;
}

function hasValidBuildMetadata(buildRaw: string | undefined): boolean {
  if (buildRaw === undefined) {
    return true;
  }
  return buildRaw.split('.').every((part) => Boolean(part) && IDENTIFIER_REGEX.test(part));
}

function parseLauncherSemver(raw: string): ParsedSemver | null {
  const trimmed = raw.trim();
  const normalized =
    trimmed.startsWith('v') || trimmed.startsWith('V') ? trimmed.slice(1) : trimmed;
  const match = normalized ? SEMVER_REGEX.exec(normalized) : null;
  if (!match) {
    return null;
  }

  const major = Number(match[1]);
  const minor = Number(match[2]);
  const patch = Number(match[3]);
  if (!Number.isSafeInteger(major) || !Number.isSafeInteger(minor) || !Number.isSafeInteger(patch)) {
    return null;
  }

  const pre = parsePrereleaseParts(match[4]);
  if (!pre || !hasValidBuildMetadata(match[5])) {
    return null;
  }

  return { major, minor, patch, pre };
}

function compareNumber(a: number, b: number): number {
  if (a === b) return 0;
  return a < b ? -1 : 1;
}

function compareNumericStrings(a: string, b: string): number {
  if (a.length !== b.length) {
    return a.length < b.length ? -1 : 1;
  }
  if (a === b) {
    return 0;
  }
  return a < b ? -1 : 1;
}

function comparePrereleasePart(partA: string, partB: string): number {
  if (partA === partB) {
    return 0;
  }
  const aIsNum = ALL_DIGITS_REGEX.test(partA);
  const bIsNum = ALL_DIGITS_REGEX.test(partB);
  if (aIsNum && bIsNum) {
    return compareNumericStrings(partA, partB);
  }
  if (aIsNum !== bIsNum) {
    return aIsNum ? -1 : 1;
  }
  return partA < partB ? -1 : 1;
}

function comparePrereleaseArrays(preA: string[], preB: string[]): number {
  const aHasPre = preA.length > 0;
  const bHasPre = preB.length > 0;
  if (!aHasPre && !bHasPre) return 0;
  if (aHasPre !== bHasPre) return aHasPre ? -1 : 1;

  const len = Math.min(preA.length, preB.length);
  for (let i = 0; i < len; i++) {
    const cmp = comparePrereleasePart(preA[i], preB[i]);
    if (cmp !== 0) {
      return cmp;
    }
  }
  return compareNumber(preA.length, preB.length);
}

function compareParsedSemver(a: ParsedSemver, b: ParsedSemver): number {
  const coreComparisons = [
    compareNumber(a.major, b.major),
    compareNumber(a.minor, b.minor),
    compareNumber(a.patch, b.patch),
  ];
  const coreDiff = coreComparisons.find((cmp) => cmp !== 0);
  if (coreDiff !== undefined) {
    return coreDiff;
  }
  return comparePrereleaseArrays(a.pre, b.pre);
}

export function normalizeUpdateChannel(channel: string | null): UpdateChannel {
  return channel === 'prerelease' ? 'prerelease' : 'stable';
}

export function getUpdateChannelQuery(): string {
  const channel = normalizeUpdateChannel(localStorage.getItem('updateChannel'));
  return channel === 'prerelease' ? '?channel=prerelease' : '';
}

export function compareLauncherVersions(a: string, b: string): number | null {
  const parsedA = parseLauncherSemver(a);
  const parsedB = parseLauncherSemver(b);
  if (!parsedA || !parsedB) {
    return null;
  }
  return compareParsedSemver(parsedA, parsedB);
}

export function isPrereleaseVersion(version: string): boolean {
  const parsed = parseLauncherSemver(version);
  return parsed !== null && parsed.pre.length > 0;
}

export function isLauncherUpdateAllowed(
  currentVersion: string,
  candidateVersion: string,
  channel: UpdateChannel,
): boolean {
  const current = parseLauncherSemver(currentVersion);
  const candidate = parseLauncherSemver(candidateVersion);
  if (!current || !candidate) {
    return false;
  }
  if (channel !== 'prerelease' && candidate.pre.length > 0) {
    return false;
  }
  return compareParsedSemver(candidate, current) === 1;
}
