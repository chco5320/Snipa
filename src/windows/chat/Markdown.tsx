/**
 * Answer prose: GitHub flavoured Markdown with highlighted code and local KaTeX math rendering.
 * Raw HTML is never rendered, remote images are never fetched, and links leave through the
 * backend instead of navigating the webview.
 */
import { type ComponentProps, memo, type MouseEvent, type ReactNode, useEffect, useMemo, useRef, useState } from 'react';
import ReactMarkdown, { type Components } from 'react-markdown';
import rehypeHighlight from 'rehype-highlight';
import rehypeKatex from 'rehype-katex';
import remarkGfm from 'remark-gfm';
import remarkMath from 'remark-math';
import type { Element, ElementContent } from 'hast';
import { Check, Copy } from 'lucide-react';
import 'katex/dist/katex.min.css';
import { api } from '../../lib/ipc';
import { IconButton } from '../../ui/kit';
import { preprocessMath, remarkRestoreMathDollars } from './math';
import { splitBlocks } from './text';
import './markdown.css';

const remarkPlugins: ComponentProps<typeof ReactMarkdown>['remarkPlugins'] = [
  remarkGfm,
  remarkMath,
  remarkRestoreMathDollars,
];
const rehypePlugins: ComponentProps<typeof ReactMarkdown>['rehypePlugins'] = [
  [rehypeKatex, { throwOnError: false, strict: false }],
  rehypeHighlight,
];

function hastText(node: ElementContent): string {
  if (node.type === 'text') return node.value;
  if (node.type === 'element') return node.children.map(hastText).join('');
  return '';
}

/** Open an http(s) link in the default browser. Anything else is ignored. */
function openLink(e: MouseEvent, href: string | undefined) {
  e.preventDefault();
  if (href && /^https?:\/\//i.test(href)) api.openUrl(href).catch((err) => console.error('Open link failed', err));
}

/** An icon button that copies text and confirms for a moment. */
export function CopyButton({ text, tip, done = 'Copied', children, className }: { text: () => string; tip: string; done?: string; children?: ReactNode; className?: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const copy = () => {
    api.copyText(text()).then(
      () => {
        setCopied(true);
        window.clearTimeout(timer.current);
        timer.current = window.setTimeout(() => setCopied(false), 1500);
      },
      (e) => console.error('Copy failed', e),
    );
  };
  return (
    <IconButton size="sm" tip={copied ? done : tip} className={className} onClick={copy}>
      {copied ? <Check size={16} strokeWidth={1.75} /> : children ?? <Copy size={16} strokeWidth={1.75} />}
    </IconButton>
  );
}

function CodeBlock({ node, children }: { node?: Element; children?: ReactNode }) {
  const code = node?.children.find((c): c is Element => c.type === 'element' && c.tagName === 'code');
  const classes = code?.properties?.className;
  const language = (Array.isArray(classes) ? classes : []).map(String).find((c) => c.startsWith('language-'))?.slice('language-'.length);
  const source = () => (node ? hastText(node) : '').replace(/\n$/, '');
  return (
    <div className="md-code">
      <div className="md-code__bar">
        <span className="md-code__lang">{language ?? 'text'}</span>
        <CopyButton text={source} tip="Copy code" />
      </div>
      <pre>{children}</pre>
    </div>
  );
}

const components: Components = {
  a: ({ href, children }) => (
    <a href={href} onClick={(e) => openLink(e, href)} onAuxClick={(e) => openLink(e, href)}>
      {children}
    </a>
  ),
  // An image in an answer would be fetched from wherever the model pointed it: show it as a link.
  img: ({ src, alt }) => {
    const href = typeof src === 'string' ? src : undefined;
    return (
      <a href={href} onClick={(e) => openLink(e, href)} onAuxClick={(e) => openLink(e, href)}>
        {alt || 'Image'}
      </a>
    );
  },
  pre: ({ node, children }) => <CodeBlock node={node}>{children}</CodeBlock>,
  table: ({ children }) => (
    <div className="md-table">
      <table>{children}</table>
    </div>
  ),
};

const Block = memo(function Block({ text }: { text: string }) {
  const normalized = useMemo(() => preprocessMath(text), [text]);
  return (
    <ReactMarkdown remarkPlugins={remarkPlugins} rehypePlugins={rehypePlugins} components={components}>
      {normalized}
    </ReactMarkdown>
  );
});

/**
 * Render an answer. While it streams, the text is cut into top level blocks and only the last
 * one is parsed again per update; a finished answer is parsed once as a whole.
 */
export const Markdown = memo(function Markdown({ text, streaming = false }: { text: string; streaming?: boolean }) {
  return (
    <div className={streaming ? 'md md--streaming selectable' : 'md selectable'}>
      {streaming ? splitBlocks(text).map((block, i) => <Block key={i} text={block} />) : <Block text={text} />}
    </div>
  );
});
