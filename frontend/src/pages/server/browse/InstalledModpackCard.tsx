import {
  faArrowsRotate,
  faArrowUpRightFromSquare,
  faCircleCheck,
  faCircleExclamation,
  faCircleInfo,
  faCircleUp,
  faTriangleExclamation,
  faUpload,
} from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { Anchor, Group, Stack } from '@mantine/core';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { type DragEvent, useRef, useState } from 'react';
import { httpErrorToHuman } from '@/api/axios.ts';
import Button from '@/elements/buttons/Button.tsx';
import { ServerCan } from '@/elements/Can.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import Card from '@/elements/data-display/Card.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import ConditionalTooltip from '@/elements/overlays/ConditionalTooltip.tsx';
import Tooltip from '@/elements/overlays/Tooltip.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import Text from '@/elements/typography/Text.tsx';
import { useServerCan } from '@/plugins/usePermissions.ts';
import { useToast } from '@/providers/ToastProvider.tsx';
import { useServerStore } from '@/stores/server.ts';
import type { InstalledModpack, MissingFileDetail, Provider } from '../../../lib/schemas.ts';
import type { InstallPreset } from '../modals/InstallModpackModal.tsx';
import getVersions from '../../../api/server/getVersions.ts';
import LoaderBadge from '../../../components/LoaderBadge.tsx';
import ModpackIcon from '../../../components/ModpackIcon.tsx';
import ProviderMark from '../../../components/ProviderMark.tsx';
import ReleaseTypeBadge from '../../../components/ReleaseTypeBadge.tsx';
import { uploadMissingCurseforgeJar } from '../../../lib/missingUpload.ts';
import { modpackQueryKeys } from '../../../lib/queryKeys.ts';
import { isServerBusy, safeHttpsUrl } from '../../../lib/url.ts';
import { useExtTranslations } from '../../../translations.ts';

interface Props {
  installed: InstalledModpack;
  providerAvailable: boolean;
  blocked?: boolean;
  onView: () => void;
  onInstall: (preset: InstallPreset) => void;
}

export default function InstalledModpackCard({
  installed,
  providerAvailable,
  blocked = false,
  onView,
  onInstall,
}: Props) {
  const { t: tExt } = useExtTranslations();
  const { addToast } = useToast();
  const queryClient = useQueryClient();
  const { server } = useServerStore();
  const serverBusy = isServerBusy(server.status);
  const canUploadMissing = useServerCan(['files.create', 'files.update'], false);

  const [uploadingKey, setUploadingKey] = useState<string | null>(null);
  const [dragKey, setDragKey] = useState<string | null>(null);
  const activeDetailRef = useRef<MissingFileDetail | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const remoteProvider: Provider | null = installed.source === 'upload' ? null : installed.source;
  const canCheckRemote = remoteProvider !== null && providerAvailable;

  // Recent versions for the installed loader and Minecraft version so we can fall back to the
  // newest downloadable version if the very latest blocks third-party downloads.
  const latest = useQuery({
    queryKey: [
      ...modpackQueryKeys.versions(server.uuid, installed.source, installed.projectId),
      'latest',
      installed.loader,
      installed.minecraftVersion,
    ],
    queryFn: () =>
      getVersions(server.uuid, remoteProvider!, installed.projectId, {
        page: 1,
        perPage: 10,
        loader: installed.loader,
        gameVersion: installed.minecraftVersion,
      }),
    enabled: canCheckRemote,
  });

  const versions = latest.data?.versions.data ?? [];
  const newest = versions[0] ?? null;
  const newestDownloadable = versions.find((version) => version.downloadable) ?? null;
  const updateTarget = newestDownloadable && newestDownloadable.id !== installed.versionId ? newestDownloadable : null;
  const updateAvailable = !!updateTarget;
  const unavailableUpdate = !!newest && newest.id !== installed.versionId && !newest.downloadable && !updateAvailable;
  const upToDate = !!newest && newest.id === installed.versionId;

  const missingDetails = installed.missingFileDetails;
  const detailedNames = new Set(missingDetails.map((item) => item.file));
  const legacyMissing = installed.missingFiles.filter((file) => !detailedNames.has(file));
  const hasMissing = missingDetails.length > 0 || legacyMissing.length > 0;

  const detailKey = (detail: MissingFileDetail) => `${detail.projectId}:${detail.fileId}:${detail.file}`;

  const handleUploadFile = async (detail: MissingFileDetail, jar: File) => {
    const key = detailKey(detail);
    setUploadingKey(key);
    try {
      await uploadMissingCurseforgeJar(server.uuid, detail, jar);
      await queryClient.invalidateQueries({ queryKey: modpackQueryKeys.overview(server.uuid) });
      addToast(tExt('pages.server.modpacks.installed.uploadSuccess', { file: detail.file }), 'success');
    } catch (error) {
      addToast(httpErrorToHuman(error), 'error');
    } finally {
      setUploadingKey(null);
    }
  };

  const triggerFilePicker = (detail: MissingFileDetail) => {
    activeDetailRef.current = detail;
    if (fileInputRef.current) {
      fileInputRef.current.value = '';
      fileInputRef.current.click();
    }
  };

  const handleDropOnDetail = (event: DragEvent<HTMLDivElement>, detail: MissingFileDetail) => {
    event.preventDefault();
    event.stopPropagation();
    setDragKey(null);
    if (!canUploadMissing || uploadingKey !== null) return;
    const dropped = event.dataTransfer.files?.[0];
    if (dropped) {
      void handleUploadFile(detail, dropped);
    }
  };

  const handleDropOnSection = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setDragKey(null);
    if (!canUploadMissing || uploadingKey !== null) return;
    const dropped = event.dataTransfer.files?.[0];
    if (!dropped) return;
    const matched = missingDetails.find((item) => item.file.toLowerCase() === dropped.name.toLowerCase());
    if (matched) {
      void handleUploadFile(matched, dropped);
    } else if (missingDetails.length === 1) {
      void handleUploadFile(missingDetails[0], dropped);
    } else {
      addToast(tExt('pages.server.modpacks.installed.dropUnmatched', { file: dropped.name }), 'error');
    }
  };

  return (
    <Card p='md' mb='md' leftStripeClassName={updateAvailable ? 'bg-blue-500' : 'bg-green-600'}>
      <Stack gap='sm'>
        <Group justify='space-between' wrap='wrap' gap='md'>
          <Group wrap='nowrap' gap='md' style={{ minWidth: 0 }}>
            <ModpackIcon url={installed.iconUrl} name={installed.name} size={56} />
            <Stack gap={2} style={{ minWidth: 0 }}>
              <Text size='xs' c='dimmed' tt='uppercase' fw={600}>
                {tExt('pages.server.modpacks.installed.title', {})}
              </Text>
              <Text fw={600} size='lg' truncate>
                {installed.name}
              </Text>
              <Group gap={6}>
                {installed.versionName && (
                  <Text size='sm' c='dimmed'>
                    {tExt('pages.server.modpacks.installed.version', { version: installed.versionName })}
                  </Text>
                )}
                {installed.loader && <LoaderBadge loader={installed.loader} />}
                {installed.minecraftVersion && (
                  <Badge color='gray' variant='light' size='sm'>
                    {installed.minecraftVersion}
                  </Badge>
                )}
                <Text size='xs' c='dimmed' component='div'>
                  <ProviderMark provider={installed.source} />
                </Text>
                {installed.installedAt && (
                  <Text size='xs' c='dimmed' component='span'>
                    {tExt('pages.server.modpacks.installed.installedAt', {})}{' '}
                    <FormattedTimestamp timestamp={installed.installedAt} />
                  </Text>
                )}
              </Group>
            </Stack>
          </Group>

          <Group gap='sm'>
            {canCheckRemote &&
              (latest.isLoading ? (
                <Text size='sm' c='dimmed'>
                  {tExt('pages.server.modpacks.installed.checking', {})}
                </Text>
              ) : latest.error ? (
                <Tooltip label={httpErrorToHuman(latest.error)}>
                  <Badge
                    color='red'
                    variant='light'
                    size='lg'
                    leftSection={<FontAwesomeIcon icon={faCircleExclamation} />}
                  >
                    {tExt('pages.server.modpacks.installed.checkFailed', {})}
                  </Badge>
                </Tooltip>
              ) : updateAvailable && updateTarget ? (
                <Group gap={6}>
                  <Badge color='blue' variant='light' size='lg' leftSection={<FontAwesomeIcon icon={faCircleUp} />}>
                    {tExt('pages.server.modpacks.installed.updateAvailable', { version: updateTarget.name })}
                  </Badge>
                  <ReleaseTypeBadge releaseType={updateTarget.releaseType} />
                </Group>
              ) : unavailableUpdate && newest ? (
                <Group gap={6}>
                  <Badge
                    color='yellow'
                    variant='light'
                    size='lg'
                    leftSection={<FontAwesomeIcon icon={faTriangleExclamation} />}
                  >
                    {tExt('pages.server.modpacks.installed.updateUnavailable', { version: newest.name })}
                  </Badge>
                  <ReleaseTypeBadge releaseType={newest.releaseType} />
                </Group>
              ) : upToDate ? (
                <Badge color='green' variant='light' size='lg' leftSection={<FontAwesomeIcon icon={faCircleCheck} />}>
                  {tExt('pages.server.modpacks.installed.upToDate', {})}
                </Badge>
              ) : null)}
            {canCheckRemote && (
              <Button
                variant='default'
                leftSection={<FontAwesomeIcon icon={faArrowUpRightFromSquare} />}
                onClick={onView}
              >
                {tExt('pages.server.modpacks.installed.view', {})}
              </Button>
            )}
            {canCheckRemote && (
              <ServerCan action={['modpacks.install', 'settings.install']}>
                <ConditionalTooltip
                  enabled={serverBusy || blocked}
                  label={
                    blocked
                      ? tExt('pages.server.modpacks.card.blockedHint', {})
                      : tExt('pages.server.modpacks.install.warnings.serverBusy', {})
                  }
                >
                  <Button
                    color='blue'
                    disabled={serverBusy || blocked}
                    leftSection={<FontAwesomeIcon icon={updateAvailable ? faCircleUp : faArrowsRotate} />}
                    onClick={() =>
                      onInstall({
                        loader: installed.loader,
                        gameVersion: installed.minecraftVersion,
                        versionId: updateAvailable && updateTarget ? updateTarget.id : installed.versionId,
                      })
                    }
                  >
                    {updateAvailable
                      ? tExt('pages.server.modpacks.installed.update', {})
                      : tExt('pages.server.modpacks.installed.reinstall', {})}
                  </Button>
                </ConditionalTooltip>
              </ServerCan>
            )}
          </Group>
        </Group>

        {installed.preservedConfigs.length > 0 && (
          <Alert
            color='blue'
            icon={<FontAwesomeIcon icon={faCircleInfo} />}
            title={tExt('pages.server.modpacks.installed.preservedConfigsTitle', {
              count: installed.preservedConfigs.length,
            })}
          >
            <Stack gap={4}>
              <Text size='sm' component='div'>
                {tExt('pages.server.modpacks.installed.preservedConfigsDescription', {}).md()}
              </Text>
              <Group gap={6} wrap='wrap'>
                {installed.preservedConfigs.map((path) => (
                  <Badge key={path} color='blue' variant='light' size='sm' ff='monospace'>
                    {path}
                  </Badge>
                ))}
              </Group>
            </Stack>
          </Alert>
        )}

        {hasMissing && (
          <div
            onDragOver={(event) => {
              if (!canUploadMissing) return;
              event.preventDefault();
              setDragKey('__section__');
            }}
            onDragLeave={() => setDragKey(null)}
            onDrop={handleDropOnSection}
          >
            <input
              ref={fileInputRef}
              type='file'
              accept='.jar'
              style={{ display: 'none' }}
              onChange={(event) => {
                const file = event.target.files?.[0];
                const detail = activeDetailRef.current;
                if (file && detail) {
                  void handleUploadFile(detail, file);
                }
              }}
            />
            <Alert
              color='yellow'
              icon={<FontAwesomeIcon icon={faTriangleExclamation} />}
              title={
                missingDetails.length > 0
                  ? tExt('pages.server.modpacks.installed.missingSectionTitle', {
                      count: missingDetails.length + legacyMissing.length,
                    })
                  : undefined
              }
              style={dragKey === '__section__' ? { outline: '2px dashed var(--mantine-color-yellow-5)' } : undefined}
            >
              <Stack gap='xs'>
                {missingDetails.length > 0 ? (
                  <>
                    <Text size='sm'>{tExt('pages.server.modpacks.installed.missingSectionDescription', {})}</Text>
                    <Stack gap={6}>
                      {missingDetails.map((detail) => {
                        const key = detailKey(detail);
                        const safeUrl = safeHttpsUrl(detail.url);
                        const canVerify = Boolean(detail.sha1) || detail.fingerprint !== null;
                        const isUploading = uploadingKey === key;
                        const isDragging = dragKey === key;
                        return (
                          <Group
                            key={key}
                            justify='space-between'
                            wrap='wrap'
                            gap='xs'
                            p='xs'
                            style={{
                              borderRadius: 'var(--mantine-radius-sm)',
                              border: isDragging
                                ? '1px dashed var(--mantine-color-blue-5)'
                                : '1px solid var(--mantine-color-default-border)',
                            }}
                            onDragOver={(event) => {
                              if (!canUploadMissing || !canVerify) return;
                              event.preventDefault();
                              event.stopPropagation();
                              setDragKey(key);
                            }}
                            onDragLeave={(event) => {
                              event.stopPropagation();
                              setDragKey(null);
                            }}
                            onDrop={(event) => handleDropOnDetail(event, detail)}
                          >
                            <Text size='sm' ff='monospace' style={{ wordBreak: 'break-all' }}>
                              {detail.file}
                            </Text>
                            <Group gap='xs' wrap='nowrap'>
                              {safeUrl && (
                                <Anchor href={safeUrl} target='_blank' rel='noopener noreferrer' size='xs' fw={500}>
                                  <FontAwesomeIcon icon={faArrowUpRightFromSquare} />{' '}
                                  {tExt('pages.server.modpacks.installed.downloadOnCurseforge', {})}
                                </Anchor>
                              )}
                              {canUploadMissing &&
                                (canVerify ? (
                                  <Button
                                    size='xs'
                                    variant='light'
                                    loading={isUploading}
                                    disabled={uploadingKey !== null && !isUploading}
                                    leftSection={<FontAwesomeIcon icon={faUpload} />}
                                    onClick={() => triggerFilePicker(detail)}
                                  >
                                    {isUploading
                                      ? tExt('pages.server.modpacks.installed.uploadingJar', {})
                                      : tExt('pages.server.modpacks.installed.uploadJar', {})}
                                  </Button>
                                ) : (
                                  <Text size='xs' c='dimmed'>
                                    {tExt('pages.server.modpacks.installed.missingNoVerification', {})}
                                  </Text>
                                ))}
                            </Group>
                          </Group>
                        );
                      })}
                    </Stack>
                  </>
                ) : null}

                {legacyMissing.length > 0 && (
                  <Text size='sm' component='div'>
                    {tExt('pages.server.modpacks.installed.missingFiles', { count: legacyMissing.length }).md()}
                  </Text>
                )}
              </Stack>
            </Alert>
          </div>
        )}

        {installed.removedClientMods.length > 0 && (
          <Text size='xs' c='dimmed'>
            {tExt('pages.server.modpacks.installed.removedMods', { count: installed.removedClientMods.length })}
          </Text>
        )}
      </Stack>
    </Card>
  );
}
