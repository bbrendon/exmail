// The Flag submenu (365 locale: "Today" / "Tomorrow" / "This week" / "Next week" / "No date" / "Custom" (`bkpro`), "Add reminder" (`e5heHc`), "Mark complete"
// `b$1J8d`, "Clear flag" `CSfWC`): in the row menu, the reading pane's menu and, as `flagEntries`, the ribbon's Flag button.

import { Menu, MenuItem, MenuList, MenuPopover, MenuTrigger } from '@fluentui/react-components';
import { Checkmark20Regular, Flag20Regular, FlagOff20Regular } from '@fluentui/react-icons';
import type { ReactElement } from 'react';
import type { MessageSummary } from '../../api/types';
import type { MenuEntry } from '../MailRibbon';
import type { FlagWhen } from './flagDates';
import type { MessageAutomation } from './MessageAutomation';

export const FLAG_CHOICES: { when: FlagWhen; label: string }[] = [
  { when: 'today', label: 'Today' },
  { when: 'tomorrow', label: 'Tomorrow' },
  { when: 'thisWeek', label: 'This week' },
  { when: 'nextWeek', label: 'Next week' },
  { when: 'noDate', label: 'No date' },
];

export interface FlagHandlers {
  automation: MessageAutomation;
  /** Mark complete (`true`) / Clear flag (`false`). */
  onComplete: (ms: MessageSummary[], complete: boolean) => void;
}

/** The Flag submenu items for the messages. */
export function FlagItems({ messages, automation, onComplete }: FlagHandlers & { messages: MessageSummary[] }) {
  const anyNotComplete = messages.some((m) => m.flag.flagStatus !== 'complete');
  const anyFlag = messages.some((m) => m.flag.flagStatus !== 'notFlagged');
  return (
    <>
      {FLAG_CHOICES.map((c) => (
        <MenuItem key={c.when} onClick={() => automation.flagWhen(messages, c.when)}>
          {c.label}
        </MenuItem>
      ))}
      <MenuItem onClick={() => automation.flagCustom(messages)}>Custom</MenuItem>
      <MenuItem onClick={() => automation.addReminder(messages)}>Add reminder</MenuItem>
      {anyNotComplete && (
        <MenuItem icon={<Checkmark20Regular />} onClick={() => onComplete(messages, true)}>
          Mark complete
        </MenuItem>
      )}
      {anyFlag && (
        <MenuItem icon={<FlagOff20Regular />} onClick={() => onComplete(messages, false)}>
          Clear flag
        </MenuItem>
      )}
    </>
  );
}

export function FlagSubmenu({ messages, label = 'Flag', icon, ...h }: FlagHandlers & { messages: MessageSummary[]; label?: string; icon?: ReactElement }) {
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <MenuItem icon={icon ?? <Flag20Regular />}>{label}</MenuItem>
      </MenuTrigger>
      <MenuPopover>
        <MenuList>
          <FlagItems messages={messages} {...h} />
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

/** The entries of the ribbon's Flag menu. */
export function flagEntries(messages: MessageSummary[], { automation, onComplete }: FlagHandlers): MenuEntry[] {
  const anyNotComplete = messages.some((m) => m.flag.flagStatus !== 'complete');
  const anyFlag = messages.some((m) => m.flag.flagStatus !== 'notFlagged');
  return [
    ...FLAG_CHOICES.map((c) => ({ id: `flag-${c.when}`, label: c.label, radio: true, onClick: () => automation.flagWhen(messages, c.when) })),
    { id: 'flag-custom', label: 'Custom', radio: true, onClick: () => automation.flagCustom(messages) },
    { id: 'flag-reminder', label: 'Add reminder', radio: true, dividerBefore: true, onClick: () => automation.addReminder(messages) },
    { id: 'flag-complete', label: 'Mark complete', radio: true, disabled: !anyNotComplete, onClick: () => onComplete(messages, true) },
    { id: 'flag-clear', label: 'Clear flag', disabled: !anyFlag, onClick: () => onComplete(messages, false) },
  ];
}
