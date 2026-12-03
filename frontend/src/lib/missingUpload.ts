import { axiosInstance, httpErrorToHuman } from '@/api/axios.ts';
import deleteFiles from '@/api/server/files/deleteFiles.ts';
import getFileContent from '@/api/server/files/getFileContent.ts';
import getFileUploadUrl from '@/api/server/files/getFileUploadUrl.ts';
import renameFiles from '@/api/server/files/renameFiles.ts';
import saveFileContent from '@/api/server/files/saveFileContent.ts';
import type { MissingFileDetail, VerifyAlgorithm } from './schemas.ts';
import verifyUpload from '../api/server/verifyUpload.ts';

const MODS_ROOT = '/mods';
const MARKER_PATH = '/.modpack-installer.json';

function randomToken(): string {
  const bytes = new Uint8Array(8);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

function isSafeJarName(name: string): boolean {
  if (!name || name.length > 255 || name.startsWith('.') || name.includes('/') || name.includes('\\')) {
    return false;
  }
  return name.toLowerCase().endsWith('.jar') && name.length > 4;
}

async function cleanupTemp(serverUuid: string, tempName: string): Promise<void> {
  try {
    await deleteFiles(serverUuid, MODS_ROOT, [tempName], true);
  } catch {
    // Best-effort cleanup of temp file
  }
}

/**
 * Uploads a manually downloaded CurseForge mod jar to a temporary file inside `mods/`,
 * verifies its SHA-1 or CurseForge murmur2 fingerprint on Wings, moves it into place,
 * and updates `.modpack-installer.json` so both this extension and MC-Mod-Installer stay in sync.
 */
export async function uploadMissingCurseforgeJar(
  serverUuid: string,
  detail: MissingFileDetail,
  jar: File,
): Promise<void> {
  if (!isSafeJarName(detail.file)) {
    throw new Error(`Unsafe target filename: ${detail.file}`);
  }

  const verification: [VerifyAlgorithm, string] | null = detail.sha1
    ? ['sha1', detail.sha1]
    : detail.fingerprint !== null
      ? ['curseforge', String(detail.fingerprint)]
      : null;

  if (!verification) {
    throw new Error(`No SHA-1 or CurseForge fingerprint is recorded for ${detail.file}; upload it manually.`);
  }

  const tempName = `.modpack-upload-${randomToken()}.tmp`;
  const { url } = await getFileUploadUrl(serverUuid, MODS_ROOT);
  const form = new FormData();
  form.append('files', jar, tempName);

  try {
    await axiosInstance.post(url, form, {
      headers: { 'Content-Type': 'multipart/form-data' },
    });
  } catch (error) {
    throw new Error(`Upload failed: ${httpErrorToHuman(error)}`);
  }

  let verifiedSha1: string | null = detail.sha1;
  try {
    const result = await verifyUpload(serverUuid, tempName, verification[0], verification[1]);
    if (!result.matches) {
      await cleanupTemp(serverUuid, tempName);
      throw new Error(`The uploaded file does not match the expected hash for ${detail.file}.`);
    }
    verifiedSha1 = result.sha1 ?? detail.sha1;
  } catch (error) {
    await cleanupTemp(serverUuid, tempName);
    throw error;
  }

  try {
    await renameFiles({
      uuid: serverUuid,
      root: MODS_ROOT,
      files: [{ from: tempName, to: detail.file }],
    });
  } catch (error) {
    await cleanupTemp(serverUuid, tempName);
    throw error;
  }

  // Update `.modpack-installer.json`: remove from missing lists and record in `files`.
  const blob = await getFileContent(serverUuid, MARKER_PATH);
  const marker = JSON.parse(await blob.text()) as Record<string, unknown>;

  if (Array.isArray(marker.missing_files)) {
    marker.missing_files = marker.missing_files.filter((entry) => entry !== detail.file);
  }
  if (Array.isArray(marker.missing_file_details)) {
    marker.missing_file_details = marker.missing_file_details.filter((entry) => {
      const obj = entry as { file?: unknown; file_id?: unknown } | null;
      return !(obj?.file === detail.file && (obj?.file_id === undefined || obj.file_id === detail.fileId));
    });
  }

  const modPath = `mods/${detail.file}`;
  const existingFiles = Array.isArray(marker.files) ? [...marker.files] : [];
  const filteredFiles = existingFiles.filter((entry) => (entry as { path?: unknown } | null)?.path !== modPath);
  filteredFiles.push({
    path: modPath,
    sha1: verifiedSha1 ?? '',
    source: 'curseforge',
    project_id: String(detail.projectId),
    file_id: String(detail.fileId),
  });
  filteredFiles.sort((a, b) =>
    String((a as { path?: unknown } | null)?.path ?? '').localeCompare(
      String((b as { path?: unknown } | null)?.path ?? ''),
    ),
  );
  marker.files = filteredFiles;

  await saveFileContent(serverUuid, MARKER_PATH, `${JSON.stringify(marker, null, 2)}\n`);
}
