// The compose ribbon's "Change case" (365's menu: Sentence case., lowercase, UPPERCASE, Capitalize Each Word; the strings
// of owa.consolidated.mail.runtime). The text of a selection reaches this in pieces (one per text node), so the state of
// the sentence/word carries from piece to piece.

export type CaseKind = 'sentence' | 'lower' | 'upper' | 'capitalize';

export const CASE_LABELS: Record<CaseKind, string> = {
  sentence: 'Sentence case.',
  lower: 'lowercase',
  upper: 'UPPERCASE',
  capitalize: 'Capitalize Each Word',
};

/** Where in a sentence/word the previous piece ended. */
export interface CaseState {
  /** The next letter starts a sentence. */
  sentence: boolean;
  /** The next letter starts a word. */
  word: boolean;
}

export const caseStart = (): CaseState => ({ sentence: true, word: true });

const isLetter = (c: string) => c.toLowerCase() !== c.toUpperCase();

/** One character's new form; a character whose case form is longer (the German sharp s) stays as it is. */
function swap(c: string, up: boolean): string {
  const r = up ? c.toUpperCase() : c.toLowerCase();
  return [...r].length === 1 ? r : c;
}

/** `text` in `kind`; returns the new text and the state for the next piece. */
export function changeCase(text: string, kind: CaseKind, state: CaseState = caseStart()): { text: string; state: CaseState } {
  let { sentence, word } = state;
  let out = '';
  for (const c of text) {
    if (kind === 'upper') out += swap(c, true);
    else if (kind === 'lower') out += swap(c, false);
    else if (isLetter(c)) {
      const up = kind === 'capitalize' ? word : sentence;
      out += swap(c, up);
      sentence = false;
      word = false;
    } else {
      out += c;
      if (/\s/.test(c)) word = true;
      else if (/[0-9]/.test(c)) {
        sentence = false;
        word = false;
      } else if (/[.!?]/.test(c)) sentence = true;
      // Punctuation inside a word (an apostrophe) keeps the word going; other marks start the next one.
      else if (!/['\u2019]/.test(c)) word = true;
    }
  }
  return { text: out, state: { sentence, word } };
}
