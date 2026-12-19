// The title bar (analysis/95-webmail.md §1.6, §2.0, §2.1): app launcher and product name on the left, the search box
// lined up with the message list, then the "more" menu and the account button. It has the page background in both
// themes (no coloured band).

import {
  Avatar,
  Button,
  Menu,
  MenuDivider,
  MenuItem,
  MenuList,
  MenuPopover,
  MenuTrigger,
  Persona,
  SearchBox,
  Tooltip,
  makeStyles,
  mergeClasses,
  tokens,
} from '@fluentui/react-components';
import {
  CalendarLtr20Regular,
  GridDots20Regular,
  Mail20Regular,
  MoreHorizontal20Regular,
  People20Regular,
  Search20Regular,
  Settings20Regular,
  SignOut20Regular,
  WeatherMoon20Regular,
  WeatherSunny20Regular,
} from '@fluentui/react-icons';
import { useEffect, useState } from 'react';
import { Link, useLocation, useNavigate } from 'react-router-dom';
import { MAX_QUERY, SEARCH_LABEL, scopeOf, useShellSearch } from './search';
import { MailSearchBox } from '../mail/search/MailSearchBox';
import type { User } from '../api/types';
import { owa, type ThemeName } from '../theme';
import { NARROW, useNarrow } from './media';

const useStyles = makeStyles({
  root: {
    height: '48px',
    display: 'grid',
    // The search starts at the folder pane's right edge (x 264) and is as wide as the message list.
    gridTemplateColumns: '264px var(--wm-list-w) minmax(0, 1fr)',
    alignItems: 'center',
    backgroundColor: owa('headerBackground'),
    color: owa('headerTextIcons'),
    [NARROW]: { gridTemplateColumns: 'auto minmax(0, 1fr) auto' },
  },
  rootCalendar: { gridTemplateColumns: '290px 356px minmax(0, 1fr)' },
  rootPeople: { gridTemplateColumns: '308px 356px minmax(0, 1fr)' },
  left: { display: 'flex', alignItems: 'center', minWidth: 0, height: '48px' },
  launcher: {
    width: '48px',
    height: '48px',
    minWidth: '48px',
    borderRadius: 0,
    color: owa('headerTextIcons'),
    ':hover': { backgroundColor: owa('headerButtonsHover'), color: owa('headerTextIcons') },
  },
  name: {
    color: owa('headerBrandText'),
    fontSize: tokens.fontSizeBase400,
    lineHeight: tokens.lineHeightBase400,
    fontWeight: tokens.fontWeightSemibold,
    textDecorationLine: 'none',
    whiteSpace: 'nowrap',
    overflow: 'hidden',
    textOverflow: 'ellipsis',
    padding: `0 ${tokens.spacingHorizontalS} 0 ${tokens.spacingHorizontalXS}`,
    ':hover': { textDecorationLine: 'underline' },
  },
  search: { minWidth: 0, display: 'flex', alignItems: 'center' },
  searchBox: {
    width: '100%',
    maxWidth: 'none',
    height: '32px',
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: owa('headerSearchBoxBackground'),
    border: 'none',
    '& svg': { color: owa('headerSearchBoxIcon') },
    '& input::placeholder': { color: owa('headerSearchBoxIcon') },
  },
  right: {
    display: 'flex',
    justifyContent: 'flex-end',
    alignItems: 'center',
    gap: tokens.spacingHorizontalXXS,
    paddingRight: tokens.spacingHorizontalS,
  },
  icon: {
    minWidth: '40px',
    height: '40px',
    color: owa('headerTextIcons'),
    ':hover': { backgroundColor: owa('headerButtonsHover'), color: owa('headerTextIcons') },
  },
  account: { minWidth: 'auto', height: '40px', padding: '4px' },
  card: { padding: tokens.spacingHorizontalM },
});

export interface HeaderProps {
  className?: string;
  productName: string;
  user: User;
  theme: ThemeName;
  onToggleTheme: () => void;
  onOpenSettings?: () => void;
  onSignOut: () => void;
}

export function Header({ className, productName, user, theme, onToggleTheme, onOpenSettings, onSignOut }: HeaderProps) {
  const styles = useStyles();
  const navigate = useNavigate();
  const narrow = useNarrow();
  // In the narrow layout the search box collapses to a button that opens it (§3).
  const [searchOpen, setSearchOpen] = useState(false);
  useEffect(() => {
    if (!narrow) setSearchOpen(false);
  }, [narrow]);
  const { pathname } = useLocation();
  const scope = scopeOf(pathname);
  const search = useShellSearch();
  const [text, setText] = useState(search.query);
  useEffect(() => setText(search.query), [search.query, scope]);
  const dark = theme === 'dark';
  const name = user.displayName || user.mail;
  return (
    <header className={mergeClasses(styles.root, scope === 'calendar' && styles.rootCalendar, scope === 'people' && styles.rootPeople, className)}>
      <div className={styles.left}>
        <Menu positioning="below-start">
          <MenuTrigger disableButtonEnhancement>
            <Tooltip content="App launcher" relationship="label">
              <Button appearance="subtle" className={styles.launcher} icon={<GridDots20Regular />} />
            </Tooltip>
          </MenuTrigger>
          <MenuPopover>
            <MenuList>
              <MenuItem icon={<Mail20Regular />} onClick={() => navigate('/inbox')}>
                Mail
              </MenuItem>
              <MenuItem icon={<CalendarLtr20Regular />} onClick={() => navigate('/calendar')}>
                Calendar
              </MenuItem>
              <MenuItem icon={<People20Regular />} onClick={() => navigate('/people')}>
                People
              </MenuItem>
            </MenuList>
          </MenuPopover>
        </Menu>
        {!(narrow && searchOpen) && (
          <Link to="/inbox" className={styles.name}>
            {productName}
          </Link>
        )}
      </div>
      <div className={styles.search} role="search">
        {narrow && !searchOpen ? (
          <Tooltip content="Search" relationship="label">
            <Button appearance="subtle" className={styles.icon} icon={<Search20Regular />} onClick={() => setSearchOpen(true)} />
          </Tooltip>
        ) : scope === 'mail' ? (
          <MailSearchBox autoFocus={narrow} onBlur={() => setSearchOpen(false)} />
        ) : (
          <SearchBox
            key={scope}
            className={styles.searchBox}
            placeholder={SEARCH_LABEL[scope].placeholder}
            aria-label={SEARCH_LABEL[scope].label}
            appearance="filled-lighter"
            autoFocus={narrow}
            value={text}
            onChange={(_, d) => {
              const v = d.value.slice(0, MAX_QUERY);
              setText(v);
              // People search as you type; Calendar on Enter (and when cleared).
              if (scope === 'people' || !v) search.setQuery(v.trim());
            }}
            onKeyDown={(k) => {
              if (k.key === 'Enter') search.setQuery(text.trim());
              else if (k.key === 'Escape') {
                setText('');
                search.setQuery('');
              }
            }}
            onBlur={() => setSearchOpen(false)}
          />
        )}
      </div>
      <div className={styles.right}>
        {onOpenSettings && (
          <Tooltip content="Settings" relationship="label">
            <Button appearance="subtle" className={styles.icon} icon={<Settings20Regular />} onClick={onOpenSettings} />
          </Tooltip>
        )}
        <Menu positioning="below-end">
          <MenuTrigger disableButtonEnhancement>
            <Tooltip content="Access additional features" relationship="label">
              <Button appearance="subtle" className={styles.icon} icon={<MoreHorizontal20Regular />} />
            </Tooltip>
          </MenuTrigger>
          <MenuPopover>
            <MenuList>
              <MenuItem icon={dark ? <WeatherSunny20Regular /> : <WeatherMoon20Regular />} onClick={onToggleTheme} data-testid="theme-toggle">
                {dark ? 'Switch to light theme' : 'Switch to dark theme'}
              </MenuItem>
            </MenuList>
          </MenuPopover>
        </Menu>
        <Menu positioning="below-end">
          <MenuTrigger disableButtonEnhancement>
            <Button appearance="subtle" className={mergeClasses(styles.icon, styles.account)} aria-label={`Account manager for ${name}`}>
              <Avatar name={name} size={32} color="colorful" />
            </Button>
          </MenuTrigger>
          <MenuPopover>
            <div className={styles.card}>
              <Persona name={name} secondaryText={user.mail} avatar={{ color: 'colorful' }} size="large" />
            </div>
            <MenuDivider />
            <MenuList>
              <MenuItem icon={<SignOut20Regular />} onClick={onSignOut}>
                Sign out of this account
              </MenuItem>
            </MenuList>
          </MenuPopover>
        </Menu>
      </div>
    </header>
  );
}
