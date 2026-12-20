import { describe, expect, it } from 'vitest';
import { autoFormatAtSpace, type AutoFormatPrefs } from './autoformat';

const on: AutoFormatPrefs = { autoBullets: true, autoNumbers: true, autoOrdinals: true, autoHyphens: true, autoFractions: true };

describe('autoFormatAtSpace', () => {
  it('starts a list from a marker at the start of a line', () => {
    expect(autoFormatAtSpace('*', true, on)).toEqual({ kind: 'list', list: 'bullets', remove: 1 });
    expect(autoFormatAtSpace('1.', true, on)).toEqual({ kind: 'list', list: 'numbering', remove: 2 });
    expect(autoFormatAtSpace('*', false, on)).toBeNull();
  });
  it('replaces ordinals, fractions and hyphens', () => {
    expect(autoFormatAtSpace('on the 1st', false, on)).toEqual({ kind: 'replace', remove: 2, html: '<sup>st</sup>&nbsp;' });
    expect(autoFormatAtSpace('the 1th', false, on)).toBeNull();
    expect(autoFormatAtSpace('add 1/2', false, on)).toEqual({ kind: 'replace', remove: 3, html: '\u00bd&nbsp;' });
    expect(autoFormatAtSpace('wait--what', false, on)).toEqual({ kind: 'replace', remove: 10, html: 'wait\u2014what&nbsp;' });
  });
  it('does nothing with a rule switched off', () => {
    const off = { ...on, autoBullets: false, autoOrdinals: false, autoFractions: false, autoHyphens: false };
    expect(autoFormatAtSpace('*', true, off)).toBeNull();
    expect(autoFormatAtSpace('the 2nd', false, off)).toBeNull();
    expect(autoFormatAtSpace('1/4', false, off)).toBeNull();
    expect(autoFormatAtSpace('a--b', false, off)).toBeNull();
  });
});
