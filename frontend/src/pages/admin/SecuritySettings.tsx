import { Stack } from '@mantine/core';
import Button from '@/elements/buttons/Button.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Switch from '@/elements/input/Switch.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import type { SecurityPolicy } from '../../lib/schemas.ts';
import { securityPolicySchema } from '../../lib/schemas.ts';
import { useExtTranslations } from '../../translations.ts';

const switches = [
  'requireHttps',
  'verifyTls',
  'blockNonGlobalIps',
  'enforceHostAllowlist',
  'blockUrlCredentials',
  'restrictPorts',
  'stripSensitiveHeaders',
  'requireHashes',
  'verifyHashes',
  'verifySizes',
] as const;

const limits = [
  'maxManifestBytes',
  'maxModMetadataBytes',
  'maxResponseBytes',
  'maxExtractBytes',
  'maxExtractFiles',
  'maxDecompressionRatio',
  'ratioCheckMinBytes',
  'installerTimeoutSeconds',
  'requestTimeoutSeconds',
  'maxRedirects',
  'maxRedirectRepeats',
  'panelMaxManifestBytes',
  'panelMaxArchiveBytes',
  'panelMaxCentralDirectoryBytes',
  'panelMaxCurseforgeFiles',
  'panelMaxRedirects',
  'panelRequestTimeoutSeconds',
  'panelConnectTimeoutSeconds',
  'panelReadTimeoutSeconds',
] as const;

export default function SecuritySettings({
  value,
  disabled,
  onChange,
}: {
  value: SecurityPolicy;
  disabled: boolean;
  onChange: (value: SecurityPolicy) => void;
}) {
  const { t } = useExtTranslations();
  return (
    <Stack gap='md'>
      <Alert color='blue'>{t('pages.admin.modpacks.security.info', {})}</Alert>
      <Button variant='default' disabled={disabled} onClick={() => onChange(securityPolicySchema.parse({}))}>
        {t('pages.admin.modpacks.security.restoreDefaults', {})}
      </Button>
      {switches.map((key) => (
        <Switch
          key={key}
          label={t(`pages.admin.modpacks.security.${key}`, {})}
          description={t(`pages.admin.modpacks.security.${key}Description`, {})}
          checked={value[key]}
          disabled={disabled}
          onChange={(event) => onChange({ ...value, [key]: event.currentTarget.checked })}
        />
      ))}
      {limits.map((key) => (
        <TextInput
          key={key}
          type='number'
          min={1}
          max={1099511627776}
          step={1}
          label={t(`pages.admin.modpacks.security.${key}`, {})}
          value={Number.isFinite(value[key]) ? value[key] : ''}
          disabled={disabled}
          error={
            !securityPolicySchema.shape[key].safeParse(value[key]).success
              ? t('pages.admin.modpacks.security.invalidLimit', {})
              : undefined
          }
          onChange={(event) =>
            onChange({
              ...value,
              [key]: event.target.value === '' ? NaN : Number(event.target.value),
            })
          }
        />
      ))}
    </Stack>
  );
}
