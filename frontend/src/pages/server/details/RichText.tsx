import Markdown, { type Components } from 'react-markdown';
import rehypeRaw from 'rehype-raw';
import rehypeSanitize from 'rehype-sanitize';
import remarkGfm from 'remark-gfm';
import Anchor from '@/elements/typography/Anchor.tsx';
import { markdownComponents } from '@/providers/TranslationProvider.tsx';
import type { TextFormat } from '../../../lib/schemas.ts';
import { safeExternalUrl } from '../../../lib/url.ts';

interface Props {
  content: string;
  format: TextFormat;
}

/**
 * Strips leading indentation from HTML lines outside `<pre>...</pre>` blocks so
 * nested HTML tags are not mistaken for indented Markdown code blocks while
 * preserving code block indentation verbatim.
 */
function stripHtmlIndentation(html: string): string {
  return html
    .split(/(<pre\b[^>]*>[\s\S]*?<\/pre>)/gi)
    .map((segment, index) => (index % 2 === 1 ? segment : segment.replace(/^[ \t]+/gm, '')))
    .join('');
}

const richTextComponents: Components = {
  ...markdownComponents,
  a: ({ href, children }) => {
    const safe = safeExternalUrl(href);
    if (!safe) return <span>{children}</span>;
    return (
      <Anchor href={safe} target='_blank' rel='noopener noreferrer' inherit>
        {children}
      </Anchor>
    );
  },
  img: ({ src, alt, title }) => {
    const safe = safeExternalUrl(src);
    if (!safe) return null;
    return <img src={safe} alt={alt ?? ''} title={title} loading='lazy' referrerPolicy='no-referrer' />;
  },
};

/**
 * Renders Modrinth markdown or CurseForge HTML through a sanitizing
 * markdown renderer.
 */
export default function RichText({ content, format }: Props) {
  const source = format === 'html' ? stripHtmlIndentation(content) : content;

  return (
    <div className='mpi-rich-text'>
      <Markdown remarkPlugins={[remarkGfm]} rehypePlugins={[rehypeRaw, rehypeSanitize]} components={richTextComponents}>
        {source}
      </Markdown>
    </div>
  );
}
