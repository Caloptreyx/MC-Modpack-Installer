import type { Loader } from './schemas.ts';

export interface ParsedModpackArchive {
  format: 'modrinth' | 'curseforge';
  name: string;
  version: string;
  minecraftVersion: string | null;
  loader: Loader | null;
  loaderVersion: string | null;
  modCount: number;
  fileSize: number;
}

const EOCD_SIG = 0x06054b50;
const ZIP64_LOCATOR_SIG = 0x07064b50;
const ZIP64_EOCD_SIG = 0x06064b50;
const CD_ENTRY_SIG = 0x02014b50;
const LOCAL_HEADER_SIG = 0x04034b50;
const MAX_EOCD_SCAN = 65557;
const MAX_MANIFEST_BYTES = 16 * 1024 * 1024;
const TARGET_MANIFESTS = new Set(['modrinth.index.json', 'manifest.json']);

async function inflateRaw(compressed: Uint8Array<ArrayBuffer>): Promise<Uint8Array> {
  const stream = new Blob([compressed]).stream().pipeThrough(new DecompressionStream('deflate-raw'));
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;

  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > MAX_MANIFEST_BYTES) {
      await reader.cancel();
      throw new Error('Modpack manifest exceeds maximum supported size.');
    }
    chunks.push(value);
  }

  const result = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    result.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return result;
}

function readU64AsNumber(view: DataView, offset: number): number {
  const low = view.getUint32(offset, true);
  const high = view.getUint32(offset + 4, true);
  return high * 0x100000000 + low;
}

interface ZipCentralEntry {
  name: string;
  method: number;
  compressedSize: number;
  uncompressedSize: number;
  localHeaderOffset: number;
}

async function locateManifestEntry(file: File): Promise<ZipCentralEntry | null> {
  const tailSize = Math.min(file.size, MAX_EOCD_SCAN);
  if (tailSize < 22) {
    throw new Error('The selected file is not a valid ZIP archive.');
  }

  const tailOffset = file.size - tailSize;
  const tailBuf = await file.slice(tailOffset, file.size).arrayBuffer();
  const tailView = new DataView(tailBuf);

  let eocdPos = -1;
  for (let i = tailSize - 22; i >= 0; i -= 1) {
    if (tailView.getUint32(i, true) === EOCD_SIG) {
      eocdPos = i;
      break;
    }
  }
  if (eocdPos < 0) {
    throw new Error('The selected file is not a valid ZIP archive.');
  }

  let cdSize = tailView.getUint32(eocdPos + 12, true);
  let cdOffset = tailView.getUint32(eocdPos + 16, true);

  // Handle ZIP64 archives if markers are 0xFFFFFFFF
  if ((cdSize === 0xffffffff || cdOffset === 0xffffffff) && eocdPos >= 20) {
    const locatorPos = eocdPos - 20;
    if (tailView.getUint32(locatorPos, true) === ZIP64_LOCATOR_SIG) {
      const zip64EocdOffset = readU64AsNumber(tailView, locatorPos + 8);
      const zip64Buf = await file.slice(zip64EocdOffset, zip64EocdOffset + 56).arrayBuffer();
      const zip64View = new DataView(zip64Buf);
      if (zip64View.byteLength >= 56 && zip64View.getUint32(0, true) === ZIP64_EOCD_SIG) {
        cdSize = readU64AsNumber(zip64View, 40);
        cdOffset = readU64AsNumber(zip64View, 48);
      }
    }
  }

  if (cdSize === 0 || cdSize > 64 * 1024 * 1024 || cdOffset + cdSize > file.size) {
    throw new Error('Could not read the ZIP central directory.');
  }

  const cdBuf = await file.slice(cdOffset, cdOffset + cdSize).arrayBuffer();
  const cdView = new DataView(cdBuf);
  const decoder = new TextDecoder('utf-8');

  let cursor = 0;
  let fallbackManifest: ZipCentralEntry | null = null;
  while (cursor + 46 <= cdView.byteLength) {
    if (cdView.getUint32(cursor, true) !== CD_ENTRY_SIG) break;
    const method = cdView.getUint16(cursor + 10, true);
    let compressedSize = cdView.getUint32(cursor + 20, true);
    let uncompressedSize = cdView.getUint32(cursor + 24, true);
    const nameLen = cdView.getUint16(cursor + 28, true);
    const extraLen = cdView.getUint16(cursor + 30, true);
    const commentLen = cdView.getUint16(cursor + 32, true);
    let localHeaderOffset = cdView.getUint32(cursor + 42, true);

    const nameStart = cursor + 46;
    const nameEnd = nameStart + nameLen;
    if (nameEnd > cdView.byteLength) break;

    const name = decoder.decode(new Uint8Array(cdBuf, nameStart, nameLen));
    if (TARGET_MANIFESTS.has(name)) {
      // Parse ZIP64 extra field if any size/offset is 0xFFFFFFFF
      if (compressedSize === 0xffffffff || uncompressedSize === 0xffffffff || localHeaderOffset === 0xffffffff) {
        let ex = nameEnd;
        const exEnd = Math.min(nameEnd + extraLen, cdView.byteLength);
        while (ex + 4 <= exEnd) {
          const headerId = cdView.getUint16(ex, true);
          const dataSize = cdView.getUint16(ex + 2, true);
          ex += 4;
          if (headerId === 0x0001) {
            let fieldPos = ex;
            if (uncompressedSize === 0xffffffff && fieldPos + 8 <= ex + dataSize) {
              uncompressedSize = readU64AsNumber(cdView, fieldPos);
              fieldPos += 8;
            }
            if (compressedSize === 0xffffffff && fieldPos + 8 <= ex + dataSize) {
              compressedSize = readU64AsNumber(cdView, fieldPos);
              fieldPos += 8;
            }
            if (localHeaderOffset === 0xffffffff && fieldPos + 8 <= ex + dataSize) {
              localHeaderOffset = readU64AsNumber(cdView, fieldPos);
            }
            break;
          }
          ex += dataSize;
        }
      }

      const entry: ZipCentralEntry = { name, method, compressedSize, uncompressedSize, localHeaderOffset };
      if (name === 'modrinth.index.json') return entry;
      fallbackManifest = entry;
    }

    cursor = nameEnd + extraLen + commentLen;
  }

  return fallbackManifest;
}

async function readManifestText(file: File, entry: ZipCentralEntry): Promise<string> {
  if (entry.uncompressedSize > MAX_MANIFEST_BYTES || entry.compressedSize > MAX_MANIFEST_BYTES) {
    throw new Error('Modpack manifest exceeds maximum supported size.');
  }
  const localBuf = await file.slice(entry.localHeaderOffset, entry.localHeaderOffset + 30).arrayBuffer();
  const localView = new DataView(localBuf);
  if (localView.byteLength < 30 || localView.getUint32(0, true) !== LOCAL_HEADER_SIG) {
    throw new Error('Corrupt ZIP entry header.');
  }
  const localNameLen = localView.getUint16(26, true);
  const localExtraLen = localView.getUint16(28, true);
  const dataStart = entry.localHeaderOffset + 30 + localNameLen + localExtraLen;
  const rawBuf = await file.slice(dataStart, dataStart + entry.compressedSize).arrayBuffer();

  let bytes: Uint8Array;
  if (entry.method === 0) {
    bytes = new Uint8Array(rawBuf);
  } else if (entry.method === 8) {
    bytes = await inflateRaw(new Uint8Array(rawBuf));
  } else {
    throw new Error(`Unsupported ZIP compression method (${entry.method}).`);
  }

  return new TextDecoder('utf-8').decode(bytes);
}

function parseLoaderPair(id: string): { loader: Loader; loaderVersion: string } | null {
  const dash = id.indexOf('-');
  if (dash <= 0) return null;
  const name = id.slice(0, dash).toLowerCase();
  const version = id.slice(dash + 1).trim();
  if (!version) return null;
  if (name === 'forge' || name === 'neoforge' || name === 'fabric' || name === 'quilt') {
    return { loader: name, loaderVersion: version };
  }
  return null;
}

/**
 * Inspects a `.mrpack` (Modrinth) or `.zip` (CurseForge) modpack archive client-side
 * without loading the entire archive into memory.
 */
export async function parseModpackArchive(file: File): Promise<ParsedModpackArchive> {
  const entry = await locateManifestEntry(file);
  if (!entry) {
    throw new Error('Archive does not contain modrinth.index.json or manifest.json.');
  }

  const rawText = await readManifestText(file, entry);
  let parsed: Record<string, unknown>;
  try {
    parsed = JSON.parse(rawText) as Record<string, unknown>;
  } catch {
    throw new Error(`Could not parse ${entry.name} as JSON.`);
  }

  if (entry.name === 'modrinth.index.json') {
    if (parsed.game !== 'minecraft') {
      throw new Error(`Unsupported Modrinth modpack game: ${String(parsed.game ?? 'unknown')}`);
    }
    const deps = (parsed.dependencies ?? {}) as Record<string, unknown>;
    const minecraftVersion = typeof deps.minecraft === 'string' && deps.minecraft.trim() ? deps.minecraft.trim() : null;
    let loader: Loader | null = null;
    let loaderVersion: string | null = null;
    const loaderKeys: [string, Loader][] = [
      ['neoforge', 'neoforge'],
      ['forge', 'forge'],
      ['fabric-loader', 'fabric'],
      ['quilt-loader', 'quilt'],
    ];
    for (const [key, kind] of loaderKeys) {
      if (typeof deps[key] === 'string' && deps[key].trim()) {
        loader = kind;
        loaderVersion = deps[key].trim();
        break;
      }
    }
    const files = Array.isArray(parsed.files) ? parsed.files : [];
    const modCount = files.filter((item) => {
      const env = (item as { env?: { server?: string } } | null)?.env;
      return env?.server !== 'unsupported';
    }).length;

    return {
      format: 'modrinth',
      name:
        typeof parsed.name === 'string' && parsed.name.trim()
          ? parsed.name.trim()
          : file.name.replace(/\.mrpack$/i, ''),
      version: typeof parsed.versionId === 'string' && parsed.versionId.trim() ? parsed.versionId.trim() : '1.0.0',
      minecraftVersion,
      loader,
      loaderVersion,
      modCount,
      fileSize: file.size,
    };
  }

  // CurseForge manifest.json
  const mc = (parsed.minecraft ?? {}) as Record<string, unknown>;
  const minecraftVersion = typeof mc.version === 'string' && mc.version.trim() ? mc.version.trim() : null;
  const modLoaders = Array.isArray(mc.modLoaders) ? (mc.modLoaders as { id?: unknown; primary?: unknown }[]) : [];
  const sortedLoaders = [...modLoaders].sort((a, b) => Number(Boolean(b.primary)) - Number(Boolean(a.primary)));
  let loader: Loader | null = null;
  let loaderVersion: string | null = null;
  for (const item of sortedLoaders) {
    if (typeof item?.id === 'string') {
      const pair = parseLoaderPair(item.id);
      if (pair) {
        loader = pair.loader;
        loaderVersion = pair.loaderVersion;
        break;
      }
    }
  }
  const files = Array.isArray(parsed.files) ? parsed.files : [];
  const modCount = files.filter((item) => (item as { required?: boolean } | null)?.required !== false).length;

  return {
    format: 'curseforge',
    name: typeof parsed.name === 'string' && parsed.name.trim() ? parsed.name.trim() : file.name.replace(/\.zip$/i, ''),
    version: typeof parsed.version === 'string' && parsed.version.trim() ? parsed.version.trim() : '1.0.0',
    minecraftVersion,
    loader,
    loaderVersion,
    modCount,
    fileSize: file.size,
  };
}
