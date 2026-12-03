import type { Provider } from './schemas.ts';

export interface ProjectRef {
  provider: Provider;
  id: string;
}

const MODRINTH_ID_RE = /^[a-z0-9_-]{1,100}$/;
const CURSEFORGE_ID_RE = /^\d{1,20}$/;

/** Parses a normalized or raw `modrinth:<id-or-slug>` / `curseforge:<id>` reference. */
export function parseProjectRef(raw: string): ProjectRef | null {
  const trimmed = raw.trim();
  const sep = trimmed.indexOf(':');
  if (sep <= 0) return null;
  const prefix = trimmed.slice(0, sep).trim().toLowerCase();
  const id = trimmed
    .slice(sep + 1)
    .trim()
    .toLowerCase();
  if (prefix === 'modrinth' && MODRINTH_ID_RE.test(id)) {
    return { provider: 'modrinth', id };
  }
  if (prefix === 'curseforge' && CURSEFORGE_ID_RE.test(id)) {
    return { provider: 'curseforge', id };
  }
  return null;
}

/** Validates whether a raw admin tag matches `modrinth:<id-or-slug>` or `curseforge:<id>`. */
export function isValidProjectRef(raw: string): boolean {
  return parseProjectRef(raw) !== null;
}

/** Whether a project is blocked by the administrator's `blockedProjects` policy list. */
export function isProjectBlocked(
  blockedProjects: readonly string[],
  provider: Provider,
  id: string,
  slug?: string | null,
): boolean {
  const targetId = id.trim().toLowerCase();
  const targetSlug = slug?.trim().toLowerCase() ?? '';
  for (const entry of blockedProjects) {
    const parsed = parseProjectRef(entry);
    if (!parsed || parsed.provider !== provider) continue;
    if (parsed.id === targetId || (targetSlug && parsed.id === targetSlug)) {
      return true;
    }
  }
  return false;
}
