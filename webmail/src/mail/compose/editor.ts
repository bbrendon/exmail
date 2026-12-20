// The message body editor's commands (the Format text tab of the compose ribbon): a contentEditable element driven by
// document.execCommand, the browsers' built-in rich-text editing, so no editor library is needed. Output is HTML the
// server's mail filter keeps (inline `style`, <b>, <i>, <u>, lists, <a href>). The document is passed in (`ExecDoc`) so
// the command map is unit-tested without a DOM (editor.test.ts).

export type EditorCommand =
  | 'bold'
  | 'italic'
  | 'underline'
  | 'strikethrough'
  | 'subscript'
  | 'superscript'
  | 'bullets'
  | 'numbering'
  | 'outdent'
  | 'indent'
  | 'alignLeft'
  | 'alignCenter'
  | 'alignRight'
  | 'justify'
  | 'clearFormatting'
  | 'undo'
  | 'redo';

/** The browser command behind each editor command. */
export const COMMANDS: Record<EditorCommand, { exec: string; label: string; toggle?: boolean }> = {
  bold: { exec: 'bold', label: 'Bold', toggle: true },
  italic: { exec: 'italic', label: 'Italic', toggle: true },
  underline: { exec: 'underline', label: 'Underline', toggle: true },
  strikethrough: { exec: 'strikeThrough', label: 'Strikethrough', toggle: true },
  subscript: { exec: 'subscript', label: 'Subscript', toggle: true },
  superscript: { exec: 'superscript', label: 'Superscript', toggle: true },
  bullets: { exec: 'insertUnorderedList', label: 'Bullets', toggle: true },
  numbering: { exec: 'insertOrderedList', label: 'Numbering', toggle: true },
  outdent: { exec: 'outdent', label: 'Decrease indent' },
  indent: { exec: 'indent', label: 'Increase indent' },
  alignLeft: { exec: 'justifyLeft', label: 'Align left', toggle: true },
  alignCenter: { exec: 'justifyCenter', label: 'Align center', toggle: true },
  alignRight: { exec: 'justifyRight', label: 'Align right', toggle: true },
  justify: { exec: 'justifyFull', label: 'Justify', toggle: true },
  clearFormatting: { exec: 'removeFormat', label: 'Clear formatting' },
  undo: { exec: 'undo', label: 'Undo' },
  redo: { exec: 'redo', label: 'Redo' },
};

/** What the commands need of a document. */
export interface ExecDoc {
  execCommand(command: string, showUI?: boolean, value?: string): boolean;
  queryCommandState?(command: string): boolean;
}

/** Runs an editor command (the selection must be in the editor). */
export function runCommand(doc: ExecDoc, cmd: EditorCommand): boolean {
  doc.execCommand('styleWithCSS', false, 'true');
  const ok = doc.execCommand(COMMANDS[cmd].exec, false);
  if (cmd === 'clearFormatting') {
    // removeFormat leaves links, highlight spans in some browsers and the block alignment: clear those too.
    doc.execCommand('unlink', false);
    doc.execCommand('hiliteColor', false, 'transparent');
  }
  return ok;
}

/** Which toggles are on at the selection. */
export function commandStates(doc: ExecDoc): Partial<Record<EditorCommand, boolean>> {
  const out: Partial<Record<EditorCommand, boolean>> = {};
  if (!doc.queryCommandState) return out;
  for (const [k, c] of Object.entries(COMMANDS) as [EditorCommand, (typeof COMMANDS)[EditorCommand]][]) {
    if (!c.toggle) continue;
    try {
      out[k] = doc.queryCommandState(c.exec);
    } catch {
      out[k] = false;
    }
  }
  return out;
}

/** Font colour or text highlight colour (CSS spans). */
export function setColor(doc: ExecDoc, which: 'font' | 'highlight', color: string): boolean {
  doc.execCommand('styleWithCSS', false, 'true');
  return doc.execCommand(which === 'font' ? 'foreColor' : 'hiliteColor', false, color);
}

/** Outlook's font sizes, in points. */
export const FONT_SIZES = [8, 9, 10, 10.5, 11, 12, 14, 16, 18, 20, 22, 24, 26, 28, 36, 48, 72];

/** The legacy size the browser writes as <font size=7>, then turned into a `font-size: Npt` span. */
const MARK = '7';

/**
 * Sets the font size of the selection to `pt` points: execCommand only knows the 7 legacy sizes, so the selection is
 * marked with <font size="7"> and each mark becomes a span with the real size.
 */
export function setFontSize(doc: ExecDoc, root: ParentNode | null, pt: number): boolean {
  doc.execCommand('styleWithCSS', false, 'false');
  const ok = doc.execCommand('fontSize', false, MARK);
  doc.execCommand('styleWithCSS', false, 'true');
  if (!root) return ok;
  for (const font of Array.from(root.querySelectorAll(`font[size="${MARK}"]`))) {
    const span = (font.ownerDocument ?? document).createElement('span');
    span.style.fontSize = `${pt}pt`;
    while (font.firstChild) span.appendChild(font.firstChild);
    font.replaceWith(span);
  }
  return ok;
}

export interface Swatch {
  name: string;
  color: string;
}

/** The standard colours of Outlook's font colour picker. */
export const FONT_COLORS: Swatch[] = [
  { name: 'Automatic', color: 'inherit' },
  { name: 'Black', color: '#000000' },
  { name: 'Dark red', color: '#C00000' },
  { name: 'Red', color: '#FF0000' },
  { name: 'Orange', color: '#FFC000' },
  { name: 'Yellow', color: '#FFFF00' },
  { name: 'Light green', color: '#92D050' },
  { name: 'Green', color: '#00B050' },
  { name: 'Light blue', color: '#00B0F0' },
  { name: 'Blue', color: '#0070C0' },
  { name: 'Dark blue', color: '#002060' },
  { name: 'Purple', color: '#7030A0' },
];

/** Outlook's text highlight colours. */
export const HIGHLIGHT_COLORS: Swatch[] = [
  { name: 'Yellow', color: '#FFFF00' },
  { name: 'Bright green', color: '#00FF00' },
  { name: 'Turquoise', color: '#00FFFF' },
  { name: 'Pink', color: '#FF00FF' },
  { name: 'Blue', color: '#0000FF' },
  { name: 'Red', color: '#FF0000' },
  { name: 'Gray', color: '#C0C0C0' },
  { name: 'No color', color: 'transparent' },
];

/** A link target the user typed, or null: web, mail and phone links only (`example.com` becomes https). */
export function normalizeUrl(input: string): string | null {
  const s = input.trim();
  if (!s || /[\s<>"]/.test(s)) return null;
  const scheme = /^([a-z][a-z0-9+.-]*):/i.exec(s)?.[1]?.toLowerCase();
  if (scheme === undefined) {
    if (/^[^@/]+@[^@/]+\.[^@/]+$/.test(s)) return `mailto:${s}`;
    return /^[^/:]+\.[^/:]+/.test(s) ? `https://${s}` : null;
  }
  if (scheme === 'http' || scheme === 'https') return /^https?:\/\/[^/]/i.test(s) ? s : null;
  return scheme === 'mailto' || scheme === 'tel' ? s : null;
}

export function escapeHtml(s: string): string {
  return s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] as string);
}

/** The HTML a link insert puts at the cursor. */
export function linkHtml(url: string, text: string): string {
  return `<a href="${escapeHtml(url)}">${escapeHtml(text || url)}</a>`;
}

/** Outlook's default body style for new mail: Aptos 12pt. */
export const BODY_FONT = 'Aptos, Aptos_EmbeddedFont, Aptos_MSFontService, Calibri, Helvetica, sans-serif';

export function newBodyHtml(): string {
  return `<div style="font-family: ${BODY_FONT}; font-size: 12pt;"><br></div>`;
}

/** The body has nothing the user wrote (only empty blocks, breaks and spaces, no images). */
export function isBodyEmpty(html: string): boolean {
  if (/<(img|hr|table)\b/i.test(html)) return false;
  return html.replace(/<[^>]*>/g, '').replace(/&nbsp;| |\s/g, '') === '';
}

/** A Content-ID for an inline picture (unique within the draft). */
export function newContentId(random: () => number = Math.random): string {
  return `image${Math.floor(random() * 1e9).toString(36)}${Date.now().toString(36)}`;
}

/** `data:` URI exactly as the server writes a draft's picture into the HTML it returns (so a save turns it back into
 * its `cid:` reference). */
export function dataUri(contentType: string, base64: string): string {
  return `data:${contentType};base64,${base64}`;
}

/** The fonts of 365's font picker (Aptos first, as new mail's default). */
export const FONT_NAMES = ['Aptos', 'Arial', 'Calibri', 'Cambria', 'Courier New', 'Georgia', 'Segoe UI', 'Tahoma', 'Times New Roman', 'Trebuchet MS', 'Verdana'];

/** Font family of the selection (CSS spans). */
export function setFontName(doc: ExecDoc, name: string): boolean {
  doc.execCommand('styleWithCSS', false, 'true');
  return doc.execCommand('fontName', false, name.replace(/["<>;{}]/g, ''));
}

/** What the format painter copies: the character formatting at the selection. */
export interface CharFormat {
  fontName: string;
  /** Points. */
  fontSize: number;
  color: string;
  bold: boolean;
  italic: boolean;
  underline: boolean;
}

/** The character formatting an element shows (`getComputedStyle` values). */
export function charFormatOf(style: { fontFamily: string; fontSize: string; color: string; fontWeight: string; fontStyle: string; textDecorationLine?: string; textDecoration?: string }): CharFormat {
  const px = parseFloat(style.fontSize);
  const weight = Number(style.fontWeight);
  return {
    fontName: style.fontFamily.split(',')[0].replace(/["']/g, '').trim(),
    fontSize: Number.isFinite(px) ? Math.round(px * 0.75 * 2) / 2 : 12,
    color: style.color,
    bold: style.fontWeight === 'bold' || (Number.isFinite(weight) && weight >= 600),
    italic: style.fontStyle === 'italic',
    underline: (style.textDecorationLine ?? style.textDecoration ?? '').includes('underline'),
  };
}

/** Applies copied formatting to the selection: the font, size and colour, and the toggles only where they differ. */
export function applyCharFormat(doc: ExecDoc, root: ParentNode | null, f: CharFormat, now: Pick<CharFormat, 'bold' | 'italic' | 'underline'>): void {
  setFontName(doc, f.fontName);
  setFontSize(doc, root, f.fontSize);
  setColor(doc, 'font', f.color);
  if (f.bold !== now.bold) doc.execCommand('bold', false);
  if (f.italic !== now.italic) doc.execCommand('italic', false);
  if (f.underline !== now.underline) doc.execCommand('underline', false);
}

// ----------------------------------------------------------------------------------------------- signatures

export function signatureBlock(html: string): string {
  return `<div><br></div><div id="Signature">${html}</div>`;
}

/**
 * The body with the signature inserted: it replaces the signature already in it (so choosing it twice leaves one),
 * else goes above the quoted original (before `appendonsend`), else at the end.
 */
export function withSignature(body: string, signature: string): string {
  const block = signatureBlock(signature);
  const start = body.search(/<div id="Signature">/i);
  if (start >= 0) {
    // Up to the </div> that closes the signature's own <div>.
    const tag = /<(\/?)div\b[^>]*>/gi;
    tag.lastIndex = start;
    let depth = 0;
    let end = body.length;
    for (let m = tag.exec(body); m; m = tag.exec(body)) {
      depth += m[1] ? -1 : 1;
      if (depth === 0) {
        end = m.index + m[0].length;
        break;
      }
    }
    // The empty line the previous block was put under goes with it.
    return body.slice(0, start).replace(/<div><br><\/div>$/i, '') + block + body.slice(end);
  }
  const at = body.search(/<div id="appendonsend">/i);
  return at < 0 ? body + block : body.slice(0, at) + block + body.slice(at);
}

// ----------------------------------------------------------------------------------------------- paste

const PASTE_TAGS = new Set(['A', 'B', 'BR', 'DIV', 'EM', 'H1', 'H2', 'H3', 'H4', 'I', 'IMG', 'LI', 'OL', 'P', 'PRE', 'S', 'SPAN', 'STRIKE', 'STRONG', 'SUB', 'SUP', 'TABLE', 'TBODY', 'TD', 'TH', 'THEAD', 'TR', 'U', 'UL', 'BLOCKQUOTE', 'FONT', 'CODE']);
const PASTE_ATTRS = new Set(['href', 'src', 'alt', 'style', 'colspan', 'rowspan', 'color', 'face', 'size']);

const DROP_WITH_CONTENT = new Set(['SCRIPT', 'STYLE', 'IFRAME', 'OBJECT', 'EMBED', 'HEAD', 'TEMPLATE', 'NOSCRIPT', 'SVG', 'MATH', 'TITLE']);
const TOKEN = /<!--[\s\S]*?(?:-->|$)|<(\/?)([a-zA-Z][a-zA-Z0-9]*)((?:"[^"]*"|'[^']*'|[^'">])*)>|<[^>]*$|[^<]+|</g;
const ATTR = /([^\s"'<>/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+)))?/g;

/**
 * Clipboard HTML made safe to insert into the editor: only formatting tags and attributes, no scripts, event
 * handlers or `javascript:` links, and CSS without `url(`, `expression(` or escapes. The output is rebuilt from
 * whitelisted pieces, so nothing in the input survives that was not checked. (Ctrl+V gets the browser's own cleaning.)
 */
export function sanitizePastedHtml(html: string): string {
  let out = '';
  let skip = '';
  let skipDepth = 0;
  for (const m of html.matchAll(TOKEN)) {
    const [tok, closing, rawName, rest] = m;
    if (!rawName) {
      // Text (comments and a broken tag at the end vanish).
      if (!skip && !tok.startsWith('<!--') && !(tok.startsWith('<') && tok.length > 1)) out += tok;
      else if (!skip && tok === '<') out += '&lt;';
      continue;
    }
    const name = rawName.toUpperCase();
    if (skip) {
      if (name === skip) skipDepth += closing ? -1 : 1;
      if (skipDepth === 0) skip = '';
      continue;
    }
    if (DROP_WITH_CONTENT.has(name)) {
      if (!closing && !/\/\s*$/.test(rest)) {
        skip = name;
        skipDepth = 1;
      }
      continue;
    }
    if (!PASTE_TAGS.has(name)) continue;
    const tag = name.toLowerCase();
    if (closing) {
      if (name !== 'BR' && name !== 'IMG') out += `</${tag}>`;
      continue;
    }
    let attrs = '';
    for (const a of rest.matchAll(ATTR)) {
      const key = a[1].toLowerCase();
      const v = a[2] ?? a[3] ?? a[4] ?? '';
      if (!PASTE_ATTRS.has(key)) continue;
      if (key === 'href' && !/^(https?:|mailto:|tel:)/i.test(v.trim())) continue;
      if (key === 'src' && !/^(https?:\/\/|data:image\/(png|jpe?g|gif|webp);base64,[A-Za-z0-9+/=]*$)/i.test(v.trim())) continue;
      if (key === 'style' && /url\s*\(|expression\s*\(|javascript:|@import|\\|&|behavior|-moz-binding/i.test(v)) continue;
      attrs += ` ${key}="${v.replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;')}"`;
    }
    out += `<${tag}${attrs}>`;
  }
  return out;
}

/** Plain text as editor HTML (lines become breaks). */
export function textToEditorHtml(text: string): string {
  return escapeHtml(text.replace(/\r\n?/g, '\n')).replace(/\n/g, '<br>');
}

// ----------------------------------------------------------------------------------------------- paragraphs

/** The blocks 365's Styles / Quote / Spacing / text direction commands act on. */
export type BlockStyle = 'normal' | 'h1' | 'h2' | 'h3' | 'quote';

export const BLOCK_STYLES: { id: BlockStyle; label: string; tag: string }[] = [
  { id: 'normal', label: 'Normal', tag: 'div' },
  { id: 'h1', label: 'Heading 1', tag: 'h1' },
  { id: 'h2', label: 'Heading 2', tag: 'h2' },
  { id: 'h3', label: 'Heading 3', tag: 'h3' },
];

const BLOCK_SELECTOR = 'p,div,li,h1,h2,h3,h4,h5,h6,blockquote';

/** The innermost blocks the range touches in `root` (the paragraphs the paragraph commands act on). */
export function selectedBlocks(root: HTMLElement, range: Range): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(BLOCK_SELECTOR)).filter((el) => range.intersectsNode(el) && el.querySelector(BLOCK_SELECTOR) === null);
}

/** The style of the block at the selection (queryCommandValue('formatBlock') says `h1`, `blockquote`, `div`...). */
export function blockStyleOf(value: string): BlockStyle {
  const v = value.toLowerCase().replace(/[<>]/g, '');
  return v === 'h1' || v === 'h2' || v === 'h3' ? v : v === 'blockquote' ? 'quote' : 'normal';
}

/** Applies a style to the selection's paragraphs (execCommand formatBlock). */
export function setBlockStyle(doc: ExecDoc, style: BlockStyle): boolean {
  if (style === 'quote') return doc.execCommand('formatBlock', false, 'blockquote');
  return doc.execCommand('formatBlock', false, BLOCK_STYLES.find((s) => s.id === style)?.tag ?? 'div');
}

/** The space Outlook's "Add space before/after paragraph" puts: one line of 12pt text. */
export const PARAGRAPH_SPACE = '12pt';

export interface Spacing {
  line: 'single' | 'double';
  before: boolean;
  after: boolean;
}

/** The spacing of the first block. */
export function spacingOf(blocks: HTMLElement[]): Spacing {
  const b = blocks[0];
  return { line: b && b.style.lineHeight === '2' ? 'double' : 'single', before: !!b && b.style.marginTop === PARAGRAPH_SPACE, after: !!b && b.style.marginBottom === PARAGRAPH_SPACE };
}

/** Sets the line spacing of the blocks (single clears it). */
export function setLineSpacing(blocks: HTMLElement[], line: Spacing['line']): void {
  for (const b of blocks) b.style.lineHeight = line === 'double' ? '2' : '';
}

/** Adds or removes the space before/after the blocks. */
export function setParagraphSpace(blocks: HTMLElement[], where: 'before' | 'after', on: boolean): void {
  for (const b of blocks) {
    if (where === 'before') b.style.marginTop = on ? PARAGRAPH_SPACE : '';
    else b.style.marginBottom = on ? PARAGRAPH_SPACE : '';
  }
}

/** Text direction of the blocks (Left-to-right / Right-to-left). */
export function setDirection(blocks: HTMLElement[], dir: 'ltr' | 'rtl'): void {
  for (const b of blocks) b.setAttribute('dir', dir);
}

/** The direction of the first block (the nearest `dir`). */
export function directionOf(blocks: HTMLElement[]): 'ltr' | 'rtl' {
  const d = blocks[0]?.closest('[dir]')?.getAttribute('dir');
  return d === 'rtl' ? 'rtl' : 'ltr';
}
