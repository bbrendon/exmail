// Category colours: Exchange's colour numbers 0..24 (`Category.Color`; -1 none) as Graph names them (`preset0`..
// `preset24`, `none`). The names are Graph's `categoryColor` members; the shades are ours (the capture holds no
// category colours), picked from Fluent's palette.

export interface CategoryColor {
  /** `preset0`..`preset24` or `none`. */
  id: string;
  name: string;
  /** Pill background. */
  bg: string;
  /** Pill text. */
  fg: string;
}

const PRESETS: [string, string][] = [
  ['Red', '#D13438'],
  ['Orange', '#F7630C'],
  ['Brown', '#8E562E'],
  ['Yellow', '#FDE300'],
  ['Green', '#107C10'],
  ['Teal', '#038387'],
  ['Olive', '#5C7E10'],
  ['Blue', '#0078D4'],
  ['Purple', '#8764B8'],
  ['Cranberry', '#C50F1F'],
  ['Steel', '#005B70'],
  ['Dark steel', '#004E8C'],
  ['Gray', '#7A7574'],
  ['Dark gray', '#525252'],
  ['Black', '#000000'],
  ['Dark red', '#750B1C'],
  ['Dark orange', '#8A3707'],
  ['Dark brown', '#4D291C'],
  ['Dark yellow', '#817400'],
  ['Dark green', '#0B6A0B'],
  ['Dark teal', '#006666'],
  ['Dark olive', '#3B5F0A'],
  ['Dark blue', '#003966'],
  ['Dark purple', '#401B6C'],
  ['Dark cranberry', '#6E0811'],
];

export const NO_COLOR: CategoryColor = { id: 'none', name: 'No color', bg: 'transparent', fg: 'inherit' };

export const CATEGORY_COLORS: CategoryColor[] = PRESETS.map(([name, bg], i) => ({ id: `preset${i}`, name, bg, fg: i === 3 ? '#000000' : '#FFFFFF' }));

export function categoryColor(id: string | undefined): CategoryColor {
  return CATEGORY_COLORS.find((c) => c.id === id) ?? NO_COLOR;
}
