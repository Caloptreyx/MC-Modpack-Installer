export type RamWarningLevel = 'low' | 'largePack' | null;

const LOW_MEMORY_MIB = 2048;
const LARGE_PACK_MEMORY_MIB = 4096;
const LARGE_PACK_MOD_COUNT = 80;
const LARGE_PACK_ARCHIVE_BYTES = 10 * 1024 * 1024;

export interface PackSpecHint {
  modCount?: number | null;
  fileSizeBytes?: number | null;
}

/**
 * Evaluates whether the server's memory allocation (in MiB; 0 = unlimited) is low for modded Minecraft.
 */
export function getRamWarning(memoryMib: number, hint?: PackSpecHint): RamWarningLevel {
  if (!Number.isFinite(memoryMib) || memoryMib <= 0) {
    return null;
  }
  if (memoryMib < LOW_MEMORY_MIB) {
    return 'low';
  }
  const isLargePack =
    (hint?.modCount != null && hint.modCount > LARGE_PACK_MOD_COUNT) ||
    (hint?.fileSizeBytes != null && hint.fileSizeBytes > LARGE_PACK_ARCHIVE_BYTES);
  if (memoryMib < LARGE_PACK_MEMORY_MIB && isLargePack) {
    return 'largePack';
  }
  return null;
}
