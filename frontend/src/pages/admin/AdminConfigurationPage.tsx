import { faCheck, faTrash, faXmark } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { Center, Group, Stack } from '@mantine/core';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { httpErrorToHuman } from '@/api/axios.ts';
import Button from '@/elements/buttons/Button.tsx';
import { AdminCan } from '@/elements/Can.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Spinner from '@/elements/feedback/Spinner.tsx';
import PasswordInput from '@/elements/input/PasswordInput.tsx';
import Switch from '@/elements/input/Switch.tsx';
import TagsInput from '@/elements/input/TagsInput.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import Tabs from '@/elements/layout/Tabs.tsx';
import ConfirmationModal from '@/elements/modals/ConfirmationModal.tsx';
import Text from '@/elements/typography/Text.tsx';
import { useAdminCan } from '@/plugins/usePermissions.ts';
import { useToast } from '@/providers/ToastProvider.tsx';
import type { AdminSettings } from '../../lib/schemas.ts';
import getSettings from '../../api/admin/getSettings.ts';
import updateSettings from '../../api/admin/updateSettings.ts';
import verifyCurseforgeKey from '../../api/admin/verifyCurseforgeKey.ts';
import { ProviderDot } from '../../components/ProviderMark.tsx';
import { isValidProjectRef } from '../../lib/policy.ts';
import { modpackQueryKeys } from '../../lib/queryKeys.ts';
import { securityPolicySchema } from '../../lib/schemas.ts';
import { useExtTranslations } from '../../translations.ts';
import SecuritySettings from './SecuritySettings.tsx';

export default function AdminConfigurationPage() {
  const { t: tExt } = useExtTranslations();
  const { addToast } = useToast();
  const queryClient = useQueryClient();
  const canManage = useAdminCan('modpacks.manage');

  const { data, isLoading, error } = useQuery({
    queryKey: modpackQueryKeys.adminSettings(),
    queryFn: getSettings,
  });

  const [settings, setSettings] = useState<AdminSettings | null>(null);
  const [apiKey, setApiKey] = useState('');
  const [removingKey, setRemovingKey] = useState(false);
  const [saving, setSaving] = useState(false);
  const [verifying, setVerifying] = useState(false);
  const [confirmRestore, setConfirmRestore] = useState(false);

  useEffect(() => {
    if (data) setSettings(data);
  }, [data]);

  if (error) {
    return <Alert color='red'>{httpErrorToHuman(error)}</Alert>;
  }
  if (isLoading || !settings) {
    return (
      <Center py='lg'>
        <Spinner />
      </Center>
    );
  }

  const update = (patch: Partial<AdminSettings>) => setSettings({ ...settings, ...patch });
  const trimmedApiKey = apiKey.trim();
  const keyConfigured = settings.curseforgeConfigured && !removingKey;
  const trimmedImage = settings.installerImage.trim();
  const validInstallerImage = trimmedImage.length > 0 && !/\s/.test(trimmedImage);
  const invalidBlocked = settings.blockedProjects.filter((entry) => !isValidProjectRef(entry));
  const invalidRecommended = settings.recommendedProjects.filter((entry) => !isValidProjectRef(entry));
  const validForm =
    validInstallerImage &&
    invalidBlocked.length === 0 &&
    invalidRecommended.length === 0 &&
    securityPolicySchema.safeParse(settings.security).success;

  const doSave = async () => {
    setSaving(true);
    try {
      const saved = await updateSettings({
        security: settings.security,
        modrinthEnabled: settings.modrinthEnabled,
        curseforgeEnabled: settings.curseforgeEnabled,
        curseforgeApiKey: removingKey ? '' : trimmedApiKey || undefined,
        allowCleanInstall: settings.allowCleanInstall,
        installerImage: trimmedImage,
        excludedMods: settings.excludedMods,
        blockedProjects: settings.blockedProjects,
        recommendedProjects: settings.recommendedProjects,
      });
      setSettings(saved);
      setApiKey('');
      setRemovingKey(false);
      queryClient.setQueryData(modpackQueryKeys.adminSettings(), saved);
      // Invalidate server overview/filter queries so CurseForge availability updates everywhere.
      void queryClient.invalidateQueries({
        queryKey: modpackQueryKeys.all(),
        predicate: (query) => query.queryKey[2] !== 'admin',
      });
      addToast(tExt('pages.admin.modpacks.toast.saved', {}), 'success');
    } catch (err) {
      addToast(httpErrorToHuman(err), 'error');
    } finally {
      setSaving(false);
    }
  };

  const doVerify = async () => {
    setVerifying(true);
    try {
      await verifyCurseforgeKey(trimmedApiKey || undefined);
      addToast(tExt('pages.admin.modpacks.providers.verified', {}), 'success');
    } catch (err) {
      addToast(httpErrorToHuman(err), 'error');
    } finally {
      setVerifying(false);
    }
  };

  const doRestoreDefaults = async () => {
    if (!canManage || saving) return;
    setSaving(true);
    try {
      // Preserve unrelated saved settings and leave unsaved form edits untouched.
      const current = await getSettings();
      const saved = await updateSettings({
        ...current,
        security: securityPolicySchema.parse({}),
      });
      setSettings((draft) => (draft ? { ...draft, security: saved.security } : saved));
      // Mark the cached admin snapshot stale without replacing the current draft.
      void queryClient.invalidateQueries({
        queryKey: modpackQueryKeys.adminSettings(),
        refetchType: 'none',
      });
      void queryClient.invalidateQueries({
        queryKey: modpackQueryKeys.all(),
        predicate: (query) => query.queryKey[2] !== 'admin',
      });
      setConfirmRestore(false);
      addToast(tExt('pages.admin.modpacks.toast.saved', {}), 'success');
    } catch (err) {
      addToast(httpErrorToHuman(err), 'error');
    } finally {
      setSaving(false);
    }
  };

  return (
    <Stack gap='lg'>
      <Tabs defaultValue='providers'>
        <Tabs.List>
          <Tabs.Tab value='providers'>{tExt('pages.admin.modpacks.tabs.providers', {})}</Tabs.Tab>
          <Tabs.Tab value='installation'>{tExt('pages.admin.modpacks.tabs.installation', {})}</Tabs.Tab>
          <Tabs.Tab value='policies'>{tExt('pages.admin.modpacks.tabs.policies', {})}</Tabs.Tab>
          <Tabs.Tab value='security'>{tExt('pages.admin.modpacks.tabs.security', {})}</Tabs.Tab>
        </Tabs.List>

        <Tabs.Panel value='providers' pt='md'>
          <Stack gap='md'>
            <TitleCard title={tExt('providers.modrinth', {})} icon={<ProviderDot provider='modrinth' />}>
              <Switch
                label={tExt('pages.admin.modpacks.providers.modrinth', {})}
                description={tExt('pages.admin.modpacks.providers.modrinthDescription', {})}
                checked={settings.modrinthEnabled}
                disabled={!canManage}
                onChange={(event) => update({ modrinthEnabled: event.currentTarget.checked })}
              />
            </TitleCard>

            <TitleCard
              title={tExt('providers.curseforge', {})}
              icon={<ProviderDot provider='curseforge' />}
              rightSection={
                <Badge
                  color={keyConfigured ? 'green' : 'gray'}
                  variant='light'
                  leftSection={<FontAwesomeIcon icon={keyConfigured ? faCheck : faXmark} />}
                >
                  {keyConfigured
                    ? tExt('pages.admin.modpacks.providers.status.configured', {})
                    : tExt('pages.admin.modpacks.providers.status.missing', {})}
                </Badge>
              }
            >
              <Stack gap='md'>
                <Switch
                  label={tExt('pages.admin.modpacks.providers.curseforge', {})}
                  description={tExt('pages.admin.modpacks.providers.curseforgeDescription', {})}
                  checked={settings.curseforgeEnabled}
                  disabled={!canManage}
                  onChange={(event) => update({ curseforgeEnabled: event.currentTarget.checked })}
                />
                <PasswordInput
                  label={tExt('pages.admin.modpacks.providers.apiKey', {})}
                  description={
                    <Text size='xs' c='dimmed' component='span'>
                      {tExt('pages.admin.modpacks.providers.apiKeyDescription', {}).md()}
                      {keyConfigured && ` ${tExt('pages.admin.modpacks.providers.apiKeyConfigured', {})}`}
                    </Text>
                  }
                  placeholder={tExt('pages.admin.modpacks.providers.apiKeyPlaceholder', {})}
                  value={apiKey}
                  disabled={!canManage}
                  onChange={(event) => {
                    const next = event.target.value;
                    setApiKey(next);
                    if (next.trim()) setRemovingKey(false);
                  }}
                />
                <Group gap='sm'>
                  <Button
                    variant='default'
                    loading={verifying}
                    disabled={!canManage || (!trimmedApiKey && !keyConfigured)}
                    onClick={doVerify}
                  >
                    {tExt('pages.admin.modpacks.providers.verify', {})}
                  </Button>
                  {settings.curseforgeConfigured && (
                    <Button
                      variant='subtle'
                      color='red'
                      leftSection={<FontAwesomeIcon icon={faTrash} />}
                      disabled={!canManage || removingKey}
                      onClick={() => {
                        setApiKey('');
                        setRemovingKey(true);
                      }}
                    >
                      {tExt('pages.admin.modpacks.providers.remove', {})}
                    </Button>
                  )}
                </Group>
              </Stack>
            </TitleCard>
          </Stack>
        </Tabs.Panel>

        <Tabs.Panel value='installation' pt='md'>
          <Stack gap='md'>
            <Switch
              label={tExt('pages.admin.modpacks.installation.allowCleanInstall', {})}
              description={tExt('pages.admin.modpacks.installation.allowCleanInstallDescription', {})}
              checked={settings.allowCleanInstall}
              disabled={!canManage}
              onChange={(event) => update({ allowCleanInstall: event.currentTarget.checked })}
            />
            <TextInput
              withAsterisk
              label={tExt('pages.admin.modpacks.installation.installerImage', {})}
              description={tExt('pages.admin.modpacks.installation.installerImageDescription', {})}
              value={settings.installerImage}
              disabled={!canManage}
              onChange={(event) => update({ installerImage: event.target.value })}
            />
            <fieldset disabled={!canManage} style={{ border: 0, padding: 0, margin: 0, minWidth: 0 }}>
              <TagsInput
                label={tExt('pages.admin.modpacks.installation.excludedMods', {})}
                description={tExt('pages.admin.modpacks.installation.excludedModsDescription', {})}
                allowReordering={canManage}
                value={settings.excludedMods}
                onChange={(excludedMods) => {
                  if (canManage) update({ excludedMods });
                }}
              />
            </fieldset>
          </Stack>
        </Tabs.Panel>

        <Tabs.Panel value='security' pt='md'>
          <SecuritySettings
            value={settings.security}
            disabled={!canManage}
            onChange={(security) => update({ security })}
          />
        </Tabs.Panel>

        <Tabs.Panel value='policies' pt='md'>
          <Stack gap='md'>
            <fieldset disabled={!canManage} style={{ border: 0, padding: 0, margin: 0, minWidth: 0 }}>
              <TagsInput
                label={tExt('pages.admin.modpacks.policies.blockedProjects', {})}
                description={tExt('pages.admin.modpacks.policies.blockedProjectsDescription', {})}
                allowReordering={canManage}
                value={settings.blockedProjects}
                error={
                  invalidBlocked.length > 0
                    ? tExt('pages.admin.modpacks.policies.invalidEntries', { entries: invalidBlocked.join(', ') })
                    : undefined
                }
                onChange={(blockedProjects) => {
                  if (canManage) update({ blockedProjects });
                }}
              />
            </fieldset>
            <fieldset disabled={!canManage} style={{ border: 0, padding: 0, margin: 0, minWidth: 0 }}>
              <TagsInput
                label={tExt('pages.admin.modpacks.policies.recommendedProjects', {})}
                description={tExt('pages.admin.modpacks.policies.recommendedProjectsDescription', {})}
                allowReordering={canManage}
                value={settings.recommendedProjects}
                error={
                  invalidRecommended.length > 0
                    ? tExt('pages.admin.modpacks.policies.invalidEntries', { entries: invalidRecommended.join(', ') })
                    : undefined
                }
                onChange={(recommendedProjects) => {
                  if (canManage) update({ recommendedProjects });
                }}
              />
            </fieldset>
          </Stack>
        </Tabs.Panel>
      </Tabs>

      <ConfirmationModal
        opened={confirmRestore}
        onClose={() => setConfirmRestore(false)}
        title={tExt('pages.admin.modpacks.security.restoreDefaults', {})}
        confirm={tExt('pages.admin.modpacks.security.restoreDefaults', {})}
        confirmColor='red'
        onConfirmed={doRestoreDefaults}
      >
        <Alert color='yellow'>{tExt('pages.admin.modpacks.security.restoreDefaultsWarning', {})}</Alert>
      </ConfirmationModal>
      <Group justify='flex-start'>
        <AdminCan action='modpacks.manage' cantSave>
          <Button onClick={doSave} loading={saving} disabled={!validForm}>
            {tExt('pages.admin.modpacks.button.save', {})}
          </Button>
        </AdminCan>
        <Button color='red' disabled={!canManage || saving} onClick={() => setConfirmRestore(true)}>
          {tExt('pages.admin.modpacks.security.restoreDefaults', {})}
        </Button>
      </Group>
    </Stack>
  );
}
