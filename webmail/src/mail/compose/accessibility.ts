// The compose ribbon's "Check accessibility": a modest checker over the body in the editor. Its categories are the ones
// 365's checker names (strings of owa.consolidated.mail.runtime): "Missing alt text" ("Inline images must have alt text"),
// "Missing table header" ("Tables must use header rows"), "Hard-to-read text contrast" ("Text color contrast is too low")
// and, from heading order (WCAG 1.3.1), headings that skip a level. Empty links are reported too.
// Nothing else is checked: no reading order, no colour-only meaning, no language.

export interface A11yIssue {
  kind: 'alt' | 'table' | 'contrast' | 'heading' | 'link';
  title: string;
  /** What is wrong and how to fix it. */
  detail: string;
  el: Element;
}

export const A11Y_PASS = 'Your content passes all checks for accessibility issues.';

/** WCAG relative luminance of an `rgb()`/`#rrggbb` colour; null when it is not one. */
export function luminance(color: string): number | null {
  const c = color.trim();
  let rgb: number[] | null = null;
  const hex = /^#([0-9a-f]{6})$/i.exec(c);
  if (hex) rgb = [0, 2, 4].map((i) => parseInt(hex[1].slice(i, i + 2), 16));
  const short = /^#([0-9a-f]{3})$/i.exec(c);
  if (short) rgb = [...short[1]].map((x) => parseInt(x + x, 16));
  const fn = /^rgba?\(\s*(\d+)[,\s]+(\d+)[,\s]+(\d+)/i.exec(c);
  if (fn) rgb = [Number(fn[1]), Number(fn[2]), Number(fn[3])];
  if (!rgb) return null;
  const [r, g, b] = rgb.map((v) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** Contrast ratio of two colours (1..21); null when one is not a plain colour. */
export function contrast(a: string, b: string): number | null {
  const la = luminance(a);
  const lb = luminance(b);
  if (la === null || lb === null) return null;
  return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05);
}

/** The issues of the body `root` (text colours are checked against `background`, the editor's). */
export function checkAccessibility(root: Element, background = '#ffffff'): A11yIssue[] {
  const out: A11yIssue[] = [];
  for (const img of Array.from(root.querySelectorAll('img'))) {
    const alt = img.getAttribute('alt');
    if (alt === null || alt.trim() === '') out.push({ kind: 'alt', title: 'Missing alt text', detail: 'Inline images must have alt text. Add a short description of the picture.', el: img });
  }
  for (const t of Array.from(root.querySelectorAll('table'))) {
    if (t.querySelector('th') === null) out.push({ kind: 'table', title: 'Missing table header', detail: 'Tables must use header rows. Make the first row a header row.', el: t });
  }
  for (const a of Array.from(root.querySelectorAll('a[href]'))) {
    if ((a.textContent ?? '').trim() === '' && !a.querySelector('img[alt]:not([alt=""])')) out.push({ kind: 'link', title: 'Empty link', detail: 'A link needs text that says where it goes.', el: a });
  }
  let last = 0;
  for (const h of Array.from(root.querySelectorAll('h1,h2,h3,h4,h5,h6'))) {
    const level = Number(h.tagName[1]);
    if (last && level > last + 1) out.push({ kind: 'heading', title: 'Heading order', detail: `Heading ${level} follows heading ${last}: do not skip heading levels.`, el: h });
    last = level;
  }
  for (const el of Array.from(root.querySelectorAll<HTMLElement>('[style*="color"], font[color]'))) {
    if (!(el.textContent ?? '').trim()) continue;
    const bg = el.style.backgroundColor ? getComputedStyle(el).backgroundColor : background;
    const ratio = contrast(getComputedStyle(el).color, bg);
    if (ratio !== null && ratio < 4.5) out.push({ kind: 'contrast', title: 'Hard-to-read text contrast', detail: 'Text color contrast is too low. Consider a high contrast color so that the text is clearly visible.', el });
  }
  return out;
}
