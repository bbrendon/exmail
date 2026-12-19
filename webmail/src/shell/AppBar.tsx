// The app bar (analysis/95-webmail.md §2.1): a 48px rail on the page background with 40x40 icon-only toggle buttons
// (4px inset, 46px pitch, radius 4). The selected app has no background, only its filled icon; hover shows
// colorNeutralBackground3; each button has a tooltip.

import { Tooltip, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import {
  CalendarLtr24Filled,
  CalendarLtr24Regular,
  Mail24Filled,
  Mail24Regular,
  People24Filled,
  People24Regular,
  TaskListSquareLtr24Filled,
  TaskListSquareLtr24Regular,
  bundleIcon,
} from '@fluentui/react-icons';
import { useLocation, useNavigate } from 'react-router-dom';
import { owa } from '../theme';

const MailIcon = bundleIcon(Mail24Filled, Mail24Regular);
const CalendarIcon = bundleIcon(CalendarLtr24Filled, CalendarLtr24Regular);
const PeopleIcon = bundleIcon(People24Filled, People24Regular);
const TodoIcon = bundleIcon(TaskListSquareLtr24Filled, TaskListSquareLtr24Regular);

const useStyles = makeStyles({
  root: {
    width: '48px',
    display: 'flex',
    flexDirection: 'column',
    alignItems: 'center',
    backgroundColor: tokens.colorNeutralBackground4,
  },
  item: {
    width: '40px',
    height: '40px',
    margin: '3px 0',
    padding: '1px',
    boxSizing: 'border-box',
    display: 'inline-flex',
    alignItems: 'center',
    justifyContent: 'center',
    border: 'none',
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: 'transparent',
    color: tokens.colorNeutralForeground2,
    cursor: 'pointer',
    ':hover': { backgroundColor: owa('appBarHover'), color: tokens.colorNeutralForeground2Hover },
    ':focus-visible': { outline: `${tokens.strokeWidthThick} solid ${tokens.colorStrokeFocus2}`, outlineOffset: '-2px' },
  },
  selected: { color: tokens.colorNeutralForeground1, ':hover': { color: tokens.colorNeutralForeground1 } },
});

const apps = [
  { to: '/inbox', label: 'Mail', Icon: MailIcon, isActive: (p: string) => !/^\/(calendar|people|todo)(\/|$)/.test(p) },
  { to: '/calendar', label: 'Calendar', Icon: CalendarIcon, isActive: (p: string) => /^\/calendar(\/|$)/.test(p) },
  { to: '/people', label: 'People', Icon: PeopleIcon, isActive: (p: string) => /^\/people(\/|$)/.test(p) },
  { to: '/todo', label: 'To Do', Icon: TodoIcon, isActive: (p: string) => /^\/todo(\/|$)/.test(p) },
];

export function AppBar({ className }: { className?: string }) {
  const styles = useStyles();
  const { pathname } = useLocation();
  const navigate = useNavigate();
  return (
    <nav className={mergeClasses(styles.root, className)} aria-label="left-rail-appbar">
      {apps.map(({ to, label, Icon, isActive }) => {
        const active = isActive(pathname);
        return (
          <Tooltip key={to} content={label} relationship="label" positioning="after">
            <button type="button" className={mergeClasses(styles.item, active && styles.selected)} aria-pressed={active} onClick={() => navigate(to)}>
              <Icon filled={active} aria-hidden />
            </button>
          </Tooltip>
        );
      })}
    </nav>
  );
}
