import { faFileZipper, faTriangleExclamation, faUpload } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { Group, Progress, SimpleGrid, Stack } from '@mantine/core';
import { useQueryClient } from '@tanstack/react-query';
import { type DragEvent, useEffect, useRef, useState } from 'react';
import { useNavigate } from 'react-router';
import { axiosInstance, httpErrorToHuman } from '@/api/axios.ts';
import createBackup from '@/api/server/backups/createBackup.ts';
import getFileUploadUrl from '@/api/server/files/getFileUploadUrl.ts';
import Button from '@/elements/buttons/Button.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import Card from '@/elements/data-display/Card.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Checkbox from '@/elements/input/Checkbox.tsx';
import Select from '@/elements/input/Select.tsx';
import Switch from '@/elements/input/Switch.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import SegmentedControl from '@/elements/layout/SegmentedControl.tsx';
import { Modal, ModalFooter } from '@/elements/modals/Modal.tsx';
import Text from '@/elements/typography/Text.tsx';
import { bytesToString } from '@/lib/format/size.ts';
import { useServerCan } from '@/plugins/usePermissions.ts';
import { useToast } from '@/providers/ToastProvider.tsx';
import { useTranslations } from '@/providers/TranslationProvider.tsx';
import { useServerStore } from '@/stores/server.ts';
import type { InstallMode, Overview } from '../../../lib/schemas.ts';
import installUploadedModpack from '../../../api/server/installUploadedModpack.ts';
import LoaderBadge from '../../../components/LoaderBadge.tsx';
import { recommendedImage, requiredJava } from '../../../lib/java.ts';
import { modpackQueryKeys } from '../../../lib/queryKeys.ts';
import { getRamWarning } from '../../../lib/ram.ts';
import { isServerBusy } from '../../../lib/url.ts';
import { type ParsedModpackArchive, parseModpackArchive } from '../../../lib/zipManifest.ts';
import { useExtTranslations } from '../../../translations.ts';

const UPLOAD_ARCHIVE_NAME = '.modpack-installer-upload.zip';

interface Props {
  opened: boolean;
  onClose: () => void;
  overview: Overview;
}

type Stage = 'idle' | 'backup' | 'uploading' | 'starting';

export default function UploadModpackModal({ opened, onClose, overview }: Props) {
  const { t } = useTranslations();
  const { t: tExt } = useExtTranslations();
  const { addToast } = useToast();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { server, updateServer } = useServerStore();

  const canChangeImagePermission = useServerCan('startup.docker-image');
  const canCreateBackupPermission = useServerCan('backups.create');
  const canCreateBackup = canCreateBackupPermission && server.featureLimits.backups !== 0;
  const canUpload = useServerCan(['settings.install', 'files.create'], false);
  const canWipe = canUpload && overview.allowCleanInstall;
  const canReplace = useServerCan(['settings.install', 'files.create', 'files.delete'], false);
  const defaultMode: InstallMode = !canReplace && canWipe ? 'wipe' : 'replace';
  const serverBusy = isServerBusy(server.status);

  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const [file, setFile] = useState<File | null>(null);
  const [parsing, setParsing] = useState(false);
  const [parseError, setParseError] = useState<string | null>(null);
  const [parsed, setParsed] = useState<ParsedModpackArchive | null>(null);
  const [packName, setPackName] = useState('');
  const [versionName, setVersionName] = useState('');
  const [mode, setMode] = useState<InstallMode>(defaultMode);
  const [acceptEula, setAcceptEula] = useState(false);
  const [createBackupFirst, setCreateBackupFirst] = useState(false);
  const [dockerImage, setDockerImage] = useState<string | null>(null);
  const [imageTouched, setImageTouched] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [stage, setStage] = useState<Stage>('idle');
  const [uploadPercent, setUploadPercent] = useState(0);

  useEffect(() => {
    if (!opened) {
      setFile(null);
      setParsing(false);
      setParseError(null);
      setParsed(null);
      setPackName('');
      setVersionName('');
      setMode(defaultMode);
      setAcceptEula(false);
      setCreateBackupFirst(false);
      setDockerImage(null);
      setImageTouched(false);
      setDragging(false);
      setStage('idle');
      setUploadPercent(0);
    }
  }, [opened, defaultMode]);

  const minecraftVersion = parsed?.minecraftVersion ?? null;
  const java = minecraftVersion ? requiredJava(minecraftVersion) : null;
  const canChangeImage = overview.canChangeImage && canChangeImagePermission && overview.dockerImages.length > 1;
  const recommended = java ? recommendedImage(overview.dockerImages, overview.currentImage, java) : null;
  const chosenImage = overview.dockerImages.find(
    (image) => image.image === (canChangeImage ? (dockerImage ?? overview.currentImage) : overview.currentImage),
  );

  useEffect(() => {
    if (!imageTouched) setDockerImage(recommended?.image ?? overview.currentImage);
  }, [recommended?.image, imageTouched, overview.currentImage]);

  const handleSelectFile = async (selected: File | null) => {
    setParseError(null);
    setParsed(null);
    setFile(selected);
    if (!selected) return;

    setParsing(true);
    try {
      const info = await parseModpackArchive(selected);
      setParsed(info);
      setPackName(info.name.slice(0, 128));
      setVersionName(info.version.slice(0, 64));
      setImageTouched(false);
    } catch (error) {
      setParseError(error instanceof Error ? error.message : httpErrorToHuman(error));
      setFile(null);
    } finally {
      setParsing(false);
    }
  };

  const handleDrop = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setDragging(false);
    if (stage !== 'idle') return;
    const dropped = event.dataTransfer.files?.[0] ?? null;
    if (dropped) void handleSelectFile(dropped);
  };

  const imageOptions = overview.dockerImages.map((image) => ({
    value: image.image,
    label:
      image.image === overview.currentImage
        ? tExt('pages.server.modpacks.install.dockerImageCurrent', { name: image.name })
        : image.image === recommended?.image
          ? tExt('pages.server.modpacks.install.dockerImageRecommended', { name: image.name })
          : image.name,
  }));

  const imageMismatch =
    java !== null &&
    chosenImage?.javaVersion != null &&
    (java === 8 ? chosenImage.javaVersion !== 8 : chosenImage.javaVersion < java);
  const loaderChanged = !!overview.detected.loader && !!parsed?.loader && overview.detected.loader !== parsed.loader;
  const versionChanged =
    !!overview.detected.minecraftVersion &&
    !!minecraftVersion &&
    overview.detected.minecraftVersion !== minecraftVersion;
  const curseforgeKeyMissing = parsed?.format === 'curseforge' && !overview.providers.curseforge;
  const ramWarning = parsed
    ? getRamWarning(server.limits.memory, { modCount: parsed.modCount, fileSizeBytes: parsed.fileSize })
    : null;

  const busy = stage !== 'idle';
  const trimmedName = packName.trim();
  const trimmedVersion = versionName.trim();

  const doUploadAndInstall = async () => {
    if (!file || !parsed || serverBusy || curseforgeKeyMissing || !trimmedName) return;

    try {
      if (canCreateBackup && createBackupFirst) {
        setStage('backup');
        try {
          await createBackup(server.uuid, {
            name: `Before installing ${trimmedName}`.slice(0, 255),
            ignoredFiles: [],
          });
        } catch (backupError) {
          addToast(
            tExt('pages.server.modpacks.install.backupFailed', { error: httpErrorToHuman(backupError) }),
            'error',
          );
          return;
        }
      }

      setStage('uploading');
      setUploadPercent(0);
      const { url } = await getFileUploadUrl(server.uuid, '/');
      const form = new FormData();
      form.append('files', file, UPLOAD_ARCHIVE_NAME);
      await axiosInstance.post(url, form, {
        headers: { 'Content-Type': 'multipart/form-data' },
        onUploadProgress: (progressEvent) => {
          if (progressEvent.total && progressEvent.total > 0) {
            setUploadPercent(Math.min(100, Math.round((progressEvent.loaded / progressEvent.total) * 100)));
          }
        },
      });

      setStage('starting');
      await installUploadedModpack(server.uuid, {
        source: 'upload',
        packName: trimmedName,
        versionName: trimmedVersion || undefined,
        mode,
        acceptEula,
        dockerImage: canChangeImage && dockerImage && dockerImage !== overview.currentImage ? dockerImage : undefined,
      });

      void queryClient.invalidateQueries({ queryKey: modpackQueryKeys.overview(server.uuid) });
      addToast(tExt('pages.server.modpacks.upload.toast', { name: trimmedName }), 'success');
      onClose();
      navigate(`/server/${server.uuidShort}`);
      updateServer({ status: 'installing' });
    } catch (error) {
      addToast(httpErrorToHuman(error), 'error');
    } finally {
      setStage('idle');
    }
  };

  const submitLabel =
    stage === 'backup'
      ? tExt('pages.server.modpacks.install.creatingBackup', {})
      : stage === 'uploading'
        ? tExt('pages.server.modpacks.upload.uploading', { percent: uploadPercent })
        : stage === 'starting'
          ? tExt('pages.server.modpacks.upload.starting', {})
          : tExt('pages.server.modpacks.upload.submit', {});

  return (
    <Modal
      opened={opened}
      onClose={() => {
        if (!busy) onClose();
      }}
      size='lg'
      title={tExt('pages.server.modpacks.upload.title', {})}
    >
      <Stack gap='md'>
        <input
          ref={fileInputRef}
          type='file'
          accept='.mrpack,.zip'
          style={{ display: 'none' }}
          onChange={(event) => {
            const picked = event.target.files?.[0] ?? null;
            if (picked) void handleSelectFile(picked);
          }}
        />

        <div
          onDragOver={(event) => {
            event.preventDefault();
            if (!busy) setDragging(true);
          }}
          onDragLeave={() => setDragging(false)}
          onDrop={handleDrop}
          style={{
            border: dragging
              ? '2px dashed var(--mantine-color-blue-5)'
              : '2px dashed var(--mantine-color-default-border)',
            borderRadius: 'var(--mantine-radius-md)',
            padding: '1.25rem',
            textAlign: 'center',
          }}
        >
          <Stack gap='xs' align='center'>
            <FontAwesomeIcon icon={faFileZipper} size='2x' />
            <Text fw={500}>{file ? file.name : tExt('pages.server.modpacks.upload.dropzoneTitle', {})}</Text>
            <Text size='xs' c='dimmed'>
              {file ? bytesToString(file.size) : tExt('pages.server.modpacks.upload.dropzoneSubtitle', {})}
            </Text>
            <Button
              size='xs'
              variant='default'
              loading={parsing}
              disabled={busy}
              leftSection={<FontAwesomeIcon icon={faUpload} />}
              onClick={() => {
                if (fileInputRef.current) {
                  fileInputRef.current.value = '';
                  fileInputRef.current.click();
                }
              }}
            >
              {file
                ? tExt('pages.server.modpacks.upload.changeFile', {})
                : tExt('pages.server.modpacks.upload.chooseFile', {})}
            </Button>
          </Stack>
        </div>

        {parseError && <Alert color='red'>{parseError}</Alert>}

        {parsed && (
          <>
            <Card p='sm'>
              <Stack gap='xs'>
                <Group gap='xs' wrap='wrap'>
                  <Badge color={parsed.format === 'modrinth' ? 'green' : 'orange'} variant='light'>
                    {parsed.format === 'modrinth'
                      ? tExt('pages.server.modpacks.upload.formatModrinth', {})
                      : tExt('pages.server.modpacks.upload.formatCurseforge', {})}
                  </Badge>
                  {parsed.loader && <LoaderBadge loader={parsed.loader} />}
                  {parsed.loaderVersion && (
                    <Badge color='gray' variant='outline' size='sm'>
                      {parsed.loaderVersion}
                    </Badge>
                  )}
                  {parsed.minecraftVersion && (
                    <Badge color='gray' variant='light' size='sm'>
                      {parsed.minecraftVersion}
                    </Badge>
                  )}
                  <Badge color='gray' variant='light' size='sm'>
                    {tExt('pages.server.modpacks.upload.modsCount', { count: parsed.modCount })}
                  </Badge>
                </Group>
                <SimpleGrid cols={{ base: 1, sm: 2 }}>
                  <TextInput
                    withAsterisk
                    label={tExt('pages.server.modpacks.upload.packName', {})}
                    value={packName}
                    maxLength={128}
                    disabled={busy}
                    onChange={(event) => setPackName(event.target.value)}
                  />
                  <TextInput
                    label={tExt('pages.server.modpacks.upload.versionName', {})}
                    value={versionName}
                    maxLength={64}
                    disabled={busy}
                    onChange={(event) => setVersionName(event.target.value)}
                  />
                </SimpleGrid>
              </Stack>
            </Card>

            {curseforgeKeyMissing && (
              <Alert color='red' icon={<FontAwesomeIcon icon={faTriangleExclamation} />}>
                <Text size='sm'>{tExt('pages.server.modpacks.upload.curseforgeKeyMissing', {})}</Text>
              </Alert>
            )}

            <Stack gap={6}>
              <Text size='sm' fw={500}>
                {tExt('pages.server.modpacks.install.mode', {})}
              </Text>
              <SegmentedControl
                fullWidth
                value={mode}
                onChange={(value) => setMode(value as InstallMode)}
                data={[
                  {
                    value: 'replace',
                    label: tExt('pages.server.modpacks.install.modes.replace', {}),
                    disabled: !canReplace || busy,
                  },
                  {
                    value: 'wipe',
                    label: tExt('pages.server.modpacks.install.modes.wipe', {}),
                    disabled: !canWipe || busy,
                  },
                ]}
              />
              <Text size='xs' c={mode === 'wipe' ? 'red' : 'dimmed'} component='div'>
                {mode === 'wipe'
                  ? tExt('pages.server.modpacks.install.modes.wipeDescription', {}).md()
                  : [
                      tExt('pages.server.modpacks.install.modes.replaceDescription', {}),
                      !canReplace && tExt('pages.server.modpacks.install.modes.replaceNoPermission', {}),
                      !overview.allowCleanInstall
                        ? tExt('pages.server.modpacks.install.modes.wipeDisabled', {})
                        : !canUpload && tExt('pages.server.modpacks.install.modes.wipeNoPermission', {}),
                    ]
                      .filter(Boolean)
                      .join(' ')}
              </Text>
            </Stack>

            {canChangeImage && (
              <Select
                label={tExt('pages.server.modpacks.install.dockerImage', {})}
                description={
                  java && minecraftVersion
                    ? tExt('pages.server.modpacks.install.dockerImageDescription', {
                        version: minecraftVersion,
                        java,
                      })
                    : undefined
                }
                data={imageOptions}
                value={dockerImage ?? overview.currentImage}
                disabled={busy}
                onChange={(value) => {
                  setImageTouched(true);
                  setDockerImage(value);
                }}
              />
            )}

            {canCreateBackup && (
              <Switch
                label={tExt('pages.server.modpacks.install.createBackup', {})}
                description={tExt('pages.server.modpacks.install.createBackupDescription', {})}
                checked={createBackupFirst}
                disabled={busy}
                onChange={(event) => setCreateBackupFirst(event.currentTarget.checked)}
              />
            )}

            <Checkbox
              checked={acceptEula}
              disabled={busy}
              onChange={(event) => setAcceptEula(event.currentTarget.checked)}
              label={tExt('pages.server.modpacks.install.acceptEula', {}).md()}
            />

            {ramWarning && (
              <Alert color='yellow' icon={<FontAwesomeIcon icon={faTriangleExclamation} />}>
                <Text size='sm' component='div'>
                  {tExt(
                    ramWarning === 'low'
                      ? 'pages.server.modpacks.install.warnings.lowRam'
                      : 'pages.server.modpacks.install.warnings.largePackRam',
                    { memory: server.limits.memory.toLocaleString() },
                  ).md()}
                </Text>
              </Alert>
            )}

            {(serverBusy || loaderChanged || versionChanged || imageMismatch) && (
              <Alert color='yellow' icon={<FontAwesomeIcon icon={faTriangleExclamation} />}>
                <Stack gap={4}>
                  {serverBusy && <Text size='sm'>{tExt('pages.server.modpacks.install.warnings.serverBusy', {})}</Text>}
                  {loaderChanged && parsed.loader && overview.detected.loader && (
                    <Text size='sm' component='div'>
                      {tExt('pages.server.modpacks.install.warnings.loaderChange', {
                        current: tExt(`loaders.${overview.detected.loader}`, {}),
                        next: tExt(`loaders.${parsed.loader}`, {}),
                      }).md()}
                    </Text>
                  )}
                  {versionChanged && overview.detected.minecraftVersion && minecraftVersion && (
                    <Text size='sm' component='div'>
                      {tExt('pages.server.modpacks.install.warnings.versionChange', {
                        current: overview.detected.minecraftVersion,
                        next: minecraftVersion,
                      }).md()}
                    </Text>
                  )}
                  {imageMismatch && java && minecraftVersion && chosenImage?.javaVersion != null && (
                    <Text size='sm'>
                      {tExt('pages.server.modpacks.install.dockerImageMismatch', {
                        current: chosenImage.javaVersion,
                        version: minecraftVersion,
                        java,
                      })}
                    </Text>
                  )}
                </Stack>
              </Alert>
            )}

            {stage === 'uploading' && <Progress value={uploadPercent} animated />}
          </>
        )}

        <Text size='xs' c='dimmed'>
          {tExt('pages.server.modpacks.install.notice', {})}
        </Text>

        <ModalFooter>
          <Button
            color={mode === 'wipe' ? 'red' : 'blue'}
            leftSection={<FontAwesomeIcon icon={faUpload} />}
            loading={busy || parsing}
            disabled={
              !file ||
              !parsed ||
              !trimmedName ||
              serverBusy ||
              curseforgeKeyMissing ||
              (mode === 'wipe' ? !canWipe : !canReplace)
            }
            onClick={doUploadAndInstall}
          >
            {submitLabel}
          </Button>
          <Button variant='default' disabled={busy} onClick={onClose}>
            {t('common.button.cancel', {})}
          </Button>
        </ModalFooter>
      </Stack>
    </Modal>
  );
}
