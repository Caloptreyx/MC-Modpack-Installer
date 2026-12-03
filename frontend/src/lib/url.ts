/** Returns the trimmed URL if it uses an explicit http: or https: scheme, otherwise null. */
export function safeExternalUrl(url: string | null | undefined): string | null {
  if (!url) return null;
  const trimmed = url.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === 'https:' || parsed.protocol === 'http:' ? trimmed : null;
  } catch {
    return null;
  }
}

/** Returns the trimmed URL only if it uses an explicit https: scheme, otherwise null. */
export function safeHttpsUrl(url: string | null | undefined): string | null {
  if (!url) return null;
  const trimmed = url.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === 'https:' ? trimmed : null;
  } catch {
    return null;
  }
}

/**
 * Whether the server is in an active transitional state that blocks starting a new install.
 * Failed states (`install_failed`, `backup_restore_failed`) remain retryable, matching the backend.
 */
export function isServerBusy(status: string | null | undefined): boolean {
  return status === 'installing' || status === 'restoring_backup';
}
