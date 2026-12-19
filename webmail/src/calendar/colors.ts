// Colours of calendars and categories. exmail's calendars come with `color: "auto"`, so the client assigns
// Outlook's calendar colour order (the default calendar first: Outlook's light blue); a category colours its event
// as in Outlook (the six preset categories by name, any other name by a stable hash into the same palette).

export interface Swatch {
  name: string;
  /** The colour of the bar, the checkbox and the event border. */
  color: string;
}

export const CALENDAR_COLORS: Swatch[] = [
  { name: 'lightBlue', color: '#479EF5' },
  { name: 'lightGreen', color: '#4DA64D' },
  { name: 'lightOrange', color: '#F7630C' },
  { name: 'lightPurple', color: '#8764B8' },
  { name: 'lightRed', color: '#E37D80' },
  { name: 'lightTeal', color: '#00B7C3' },
  { name: 'lightYellow', color: '#EAA300' },
  { name: 'lightGray', color: '#A0AEB2' },
];

const CATEGORY_PRESETS: Record<string, string> = {
  red: '#E74856',
  orange: '#F7630C',
  yellow: '#EAA300',
  green: '#4DA64D',
  blue: '#479EF5',
  purple: '#8764B8',
};

export function calendarColor(index: number): string {
  return CALENDAR_COLORS[((index % CALENDAR_COLORS.length) + CALENDAR_COLORS.length) % CALENDAR_COLORS.length].color;
}

function hash(s: string): number {
  let h = 0;
  for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0;
  return Math.abs(h);
}

/** "Red category" and "Red" are red; any other name gets a stable colour. */
export function categoryColor(name: string): string {
  const key = name.trim().toLowerCase().replace(/\s+category$/, '');
  if (CATEGORY_PRESETS[key]) return CATEGORY_PRESETS[key];
  const all = Object.values(CATEGORY_PRESETS);
  return all[hash(key) % all.length];
}

/** The colour of an event: its first category, else its calendar's. */
export function eventColor(categories: string[], calendar: string): string {
  return categories.length ? categoryColor(categories[0]) : calendar;
}
