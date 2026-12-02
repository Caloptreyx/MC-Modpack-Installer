import { faCubes } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { Avatar } from '@mantine/core';
import { safeExternalUrl } from '../lib/url.ts';

export default function ModpackIcon({ url, name, size = 64 }: { url: string | null; name: string; size?: number }) {
  const safeUrl = safeExternalUrl(url);

  return (
    <Avatar
      src={safeUrl}
      alt={name}
      size={size}
      radius='md'
      color='gray'
      variant='light'
      imageProps={{ referrerPolicy: 'no-referrer' }}
    >
      <FontAwesomeIcon icon={faCubes} size={size >= 64 ? 'xl' : 'lg'} />
    </Avatar>
  );
}
