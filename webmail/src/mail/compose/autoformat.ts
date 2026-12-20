// "Auto format options" of the compose ribbon (365 locale keys `DYxsib` "Auto format options", `Ef0l$b` "Control auto format options.",
// `GOK5kc` "Apply as you type": `_iVbie` "Automatically create bulleted list.", `pviD$d` "Automatically create numbered list.";
// `AAbPv` "Replace as you type": `cZJjne` ordinals, `oznFQ` hyphens, `VP_Yse` fractions; the component's chunk is not in the saved
// bundles, so what exactly triggers each rule is this client's own reading of those texts). Pure functions: what the typed space
// turns the text before the caret into; Compose.tsx applies the result with execCommand so the browser's undo keeps working.

export interface AutoFormatPrefs {
  autoBullets: boolean;
  autoNumbers: boolean;
  autoOrdinals: boolean;
  autoHyphens: boolean;
  autoFractions: boolean;
}

export type AutoFormatResult =
  /** The text before the caret is a list marker ("* ", "- ", "1. "): remove it and start a list. */
  | { kind: 'list'; list: 'bullets' | 'numbering'; remove: number }
  /** Replace the last `remove` characters before the caret with `html` (which ends in the typed space). */
  | { kind: 'replace'; remove: number; html: string };

const FRACTIONS: Record<string, string> = { '1/2': '½', '1/4': '¼', '3/4': '¾' };
const ORDINAL = /(^|[\s(])(\d+)(st|nd|rd|th)$/;

/**
 * `before` is the text from the start of the caret's line to the caret (the space is about to be typed); `lineStart` tells that
 * nothing but this text is in the block, which a list marker needs.
 */
export function autoFormatAtSpace(before: string, lineStart: boolean, prefs: AutoFormatPrefs): AutoFormatResult | null {
  if (lineStart) {
    if (prefs.autoBullets && (before === '*' || before === '-' || before === '•')) return { kind: 'list', list: 'bullets', remove: before.length };
    if (prefs.autoNumbers && /^\d{1,3}[.)]$/.test(before)) return { kind: 'list', list: 'numbering', remove: before.length };
  }
  if (prefs.autoOrdinals) {
    const m = ORDINAL.exec(before);
    if (m && ordinalFits(Number(m[2]), m[3])) return { kind: 'replace', remove: m[3].length, html: `<sup>${m[3]}</sup>&nbsp;` };
  }
  const word = /[^\s]+$/.exec(before)?.[0] ?? '';
  if (prefs.autoFractions && FRACTIONS[word] && (before.length === word.length || /\s$/.test(before.slice(0, before.length - word.length)))) {
    return { kind: 'replace', remove: word.length, html: `${FRACTIONS[word]}&nbsp;` };
  }
  if (prefs.autoHyphens) {
    if (/^[^\s-]+--[^\s-][^\s]*$/.test(word) && !word.includes('---')) {
      return { kind: 'replace', remove: word.length, html: `${escapeHtml(word.replace('--', '\u2014'))}&nbsp;` };
    }
  }
  return null;
}

function ordinalFits(n: number, suffix: string): boolean {
  const last = n % 10;
  const teen = n % 100 >= 11 && n % 100 <= 13;
  const want = teen || last === 0 || last > 3 ? 'th' : last === 1 ? 'st' : last === 2 ? 'nd' : 'rd';
  return suffix === want;
}

function escapeHtml(s: string): string {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}
