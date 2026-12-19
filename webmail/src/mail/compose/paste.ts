// Paste options (365's floating "Paste options" button after a paste: strings "Keep source formatting",
// "Merge formatting", "Keep text only", "Paste options are no longer available. Paste again to change formatting.").
import { sanitizePastedHtml, textToEditorHtml } from './editor';

export type PasteMode = 'source' | 'merge' | 'text';

/** The pasted content as HTML for a mode. `html` is the clipboard's text/html (may be empty), `text` its text/plain. */
export function pasteHtml(mode: PasteMode, html: string, text: string): string {
  if (mode === 'text' || !html.trim()) return textToEditorHtml(text);
  const clean = sanitizePastedHtml(html);
  if (mode === 'source') return clean;
  // Merge: the destination's look wins, the structure and emphasis stay (the input is already rebuilt from
  // whitelisted pieces: attributes are ` name="value"` with no quote inside the value).
  return clean
    .replace(/<\/?font\b[^>]*>/gi, '')
    .replace(/\s(?:style|face|size|color)="[^"]*"/gi, '')
    .replace(/<span>([\s\S]*?)<\/span>/gi, '$1');
}

/** A DOM position as child indices from a root (stays valid when the same HTML is put back). */
export interface DomPoint {
  path: number[];
  offset: number;
}

export function pointOf(root: Node, node: Node, offset: number): DomPoint | null {
  const path: number[] = [];
  let n: Node | null = node;
  while (n && n !== root) {
    const p: Node | null = n.parentNode;
    if (!p) return null;
    path.unshift(Array.prototype.indexOf.call(p.childNodes, n));
    n = p;
  }
  return n === root ? { path, offset } : null;
}

export function nodeAt(root: Node, point: DomPoint): [Node, number] | null {
  let n: Node | undefined = root;
  for (const i of point.path) n = n.childNodes[i];
  return n ? [n, Math.min(point.offset, n.nodeType === 3 ? (n.textContent ?? '').length : n.childNodes.length)] : null;
}

/** What "Paste options" re-renders: the editor as it was before the paste, the selection it replaced and the clipboard. */
export interface PasteSnapshot {
  before: string;
  start: DomPoint;
  end: DomPoint;
  html: string;
  text: string;
}

/** Puts the editor back to the snapshot and selects what the paste replaced. */
export function restoreSnapshot(root: HTMLElement, snap: PasteSnapshot, sel: Selection): boolean {
  root.innerHTML = snap.before;
  const a = nodeAt(root, snap.start);
  const b = nodeAt(root, snap.end);
  if (!a || !b) return false;
  const r = root.ownerDocument.createRange();
  r.setStart(a[0], a[1]);
  r.setEnd(b[0], b[1]);
  sel.removeAllRanges();
  sel.addRange(r);
  return true;
}
