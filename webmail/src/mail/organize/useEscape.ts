// Escape closes a context menu opened at the pointer (row menu, folder menu). Fluent's Menu handles Escape only when focus is
// inside its popover, and a menu opened by a right click leaves focus on the row, so the key did nothing until the user clicked
// elsewhere. 365 closes its context menus on Escape and gives the focus back to the element that had it.
// Escape inside a submenu is left to Fluent (it closes only that submenu).

import { useEffect, useRef } from 'react';

export function useEscapeToClose(open: boolean, onClose: () => void): void {
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    if (!open) return;
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      const a = document.activeElement;
      // A focused menu (main or submenu) takes the key itself.
      if (a instanceof HTMLElement && a.closest('[role="menu"]')) return;
      e.preventDefault();
      close.current();
    };
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('keydown', onKey);
      // Back to where the user was (the row or folder), unless something else took the focus meanwhile.
      const a = document.activeElement;
      if (opener?.isConnected && (!a || a === document.body)) opener.focus({ preventScroll: true });
    };
  }, [open]);
}
