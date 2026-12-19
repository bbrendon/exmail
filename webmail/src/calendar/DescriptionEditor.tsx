// The event description's rich text box (365's event form has the formatting bar above the description). It reuses the
// compose editor's commands (mail/compose/editor.ts: execCommand on a contentEditable, no editor library), with the
// short bar of 365's event form: bold, italic, underline, bullets, numbering, indents and a link.

import { Toolbar, ToolbarButton, ToolbarDivider, ToolbarToggleButton, Tooltip, makeStyles, tokens } from '@fluentui/react-components';
import {
  LineHorizontal120Regular,
  Link20Regular,
  TextBold20Regular,
  TextBulletList20Regular,
  TextItalic20Regular,
  TextNumberListLtr20Regular,
  TextUnderline20Regular,
} from '@fluentui/react-icons';
import { useEffect, useRef, useState } from 'react';
import { commandStates, runCommand, type EditorCommand } from '../mail/compose/editor';

const useStyles = makeStyles({
  root: { display: 'flex', flexDirection: 'column', flex: 1, minHeight: '200px' },
  bar: { border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke1}`, borderBottomStyle: 'none', borderRadius: `${tokens.borderRadiusMedium} ${tokens.borderRadiusMedium} 0 0`, padding: '0 4px' },
  area: {
    flex: 1,
    minHeight: '160px',
    overflowY: 'auto',
    padding: '8px 10px',
    border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke1}`,
    borderRadius: `0 0 ${tokens.borderRadiusMedium} ${tokens.borderRadiusMedium}`,
    backgroundColor: tokens.colorNeutralBackground1,
    color: tokens.colorNeutralForeground1,
    outlineStyle: 'none',
    '& a': { color: tokens.colorBrandForeground1 },
    ':focus-visible': { border: `${tokens.strokeWidthThin} solid ${tokens.colorBrandStroke1}` },
    ':empty::before': { content: 'attr(data-placeholder)', color: tokens.colorNeutralForeground4 },
  },
});

const BUTTONS: { cmd: EditorCommand; icon: JSX.Element }[] = [
  { cmd: 'bold', icon: <TextBold20Regular /> },
  { cmd: 'italic', icon: <TextItalic20Regular /> },
  { cmd: 'underline', icon: <TextUnderline20Regular /> },
  { cmd: 'bullets', icon: <TextBulletList20Regular /> },
  { cmd: 'numbering', icon: <TextNumberListLtr20Regular /> },
];

/** HTML of a plain text description (what a text body shows as in the editor). */
export function textToHtml(text: string): string {
  const esc = text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  return esc.replace(/\r?\n/g, '<br>');
}

/** Only http, https and mailto links go into a description. */
export function safeLink(url: string): string | null {
  const u = url.trim();
  return /^(https?:\/\/|mailto:)[^\s<>"]+$/i.test(u) ? u : null;
}

const KEEP = new Set(['b', 'strong', 'i', 'em', 'u', 's', 'strike', 'br', 'p', 'div', 'span', 'ul', 'ol', 'li', 'a', 'h1', 'h2', 'h3', 'blockquote', 'sub', 'sup']);
const DROP_WITH_CONTENT = /<(script|style|head|title|iframe|object|embed|template|svg|math)\b[\s\S]*?<\/\1\s*>/gi;

/**
 * The part of an HTML description the editor takes: a short list of formatting tags without attributes (links keep a safe
 * `href`). A body from another client (Outlook writes tables, styles, scripts-by-mistake) is reduced to this before it is
 * put into the editor, so nothing in it can run.
 */
export function cleanHtml(html: string): string {
  const out = html
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(DROP_WITH_CONTENT, '')
    .replace(/<(\/?)([a-zA-Z][a-zA-Z0-9]*)((?:"[^"]*"|'[^']*'|[^>"'])*)>/g, (_m, close: string, name: string, attrs: string) => {
      const tag = name.toLowerCase();
      if (!KEEP.has(tag)) return '';
      if (close) return `</${tag}>`;
      if (tag === 'a') {
        const href = /\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i.exec(attrs);
        const url = safeLink((href?.[1] ?? href?.[2] ?? href?.[3] ?? '').replace(/&amp;/g, '&'));
        return url ? `<a href="${url.replace(/&/g, '&amp;')}" rel="noopener noreferrer" target="_blank">` : '<a>';
      }
      return `<${tag}>`;
    });
  // A stray "<" left by malformed markup must not start a tag in the editor.
  return out.replace(/<(?![a-zA-Z/])/g, '&lt;');
}

export interface DescriptionEditorProps {
  /** The HTML shown when the editor starts. */
  initialHtml: string;
  /** Called with the HTML and its text on every edit. */
  onChange: (html: string, text: string) => void;
}

export function DescriptionEditor({ initialHtml, onChange }: DescriptionEditorProps) {
  const styles = useStyles();
  const ref = useRef<HTMLDivElement>(null);
  const [on, setOn] = useState<Partial<Record<EditorCommand, boolean>>>({});
  useEffect(() => {
    if (ref.current) ref.current.innerHTML = initialHtml;
    // Only once: the editor owns the content afterwards.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const report = () => {
    const el = ref.current;
    if (!el) return;
    onChange(el.innerHTML, el.innerText);
    setOn(commandStates(document));
  };
  const run = (cmd: EditorCommand) => {
    ref.current?.focus();
    runCommand(document, cmd);
    report();
  };
  const link = () => {
    const url = safeLink(window.prompt('Link address (https://...)') ?? '');
    if (!url) return;
    ref.current?.focus();
    document.execCommand('createLink', false, url);
    report();
  };
  const checked = (Object.entries(on) as [EditorCommand, boolean][]).filter(([, v]) => v).map(([k]) => k);
  return (
    <div className={styles.root}>
      <Toolbar className={styles.bar} size="small" aria-label="Format description" checkedValues={{ fmt: checked }}>
        {BUTTONS.map(({ cmd, icon }) => (
          <Tooltip key={cmd} content={cmd === 'bullets' ? 'Bullets' : cmd === 'numbering' ? 'Numbering' : cmd[0].toUpperCase() + cmd.slice(1)} relationship="label">
            <ToolbarToggleButton name="fmt" value={cmd} icon={icon} appearance="subtle" onMouseDown={(e) => e.preventDefault()} onClick={() => run(cmd)} />
          </Tooltip>
        ))}
        <ToolbarDivider />
        <Tooltip content="Insert link" relationship="label">
          <ToolbarButton icon={<Link20Regular />} appearance="subtle" onMouseDown={(e) => e.preventDefault()} onClick={link} />
        </Tooltip>
        <Tooltip content="Clear formatting" relationship="label">
          <ToolbarButton icon={<LineHorizontal120Regular />} appearance="subtle" onMouseDown={(e) => e.preventDefault()} onClick={() => run('clearFormatting')} />
        </Tooltip>
      </Toolbar>
      <div
        ref={ref}
        className={styles.area}
        contentEditable
        suppressContentEditableWarning
        role="textbox"
        aria-multiline="true"
        aria-label="Description"
        data-placeholder="Add a description"
        tabIndex={0}
        onInput={report}
        onKeyUp={() => setOn(commandStates(document))}
        onMouseUp={() => setOn(commandStates(document))}
      />
    </div>
  );
}

