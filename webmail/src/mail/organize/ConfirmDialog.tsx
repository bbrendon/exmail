// Outlook's confirmation dialog (analysis/95-webmail.md §2.9: Fluent Dialog with default metrics; the primary action
// focused by default), for deleting and emptying folders.

import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle } from '@fluentui/react-components';

export interface Confirm {
  title: string;
  text: string;
  action: string;
  onConfirm: () => void;
}

export function ConfirmDialog({ confirm, onClose }: { confirm: Confirm | null; onClose: () => void }) {
  return (
    <Dialog open={confirm !== null} onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface>
        <DialogBody>
          <DialogTitle>{confirm?.title}</DialogTitle>
          <DialogContent>{confirm?.text}</DialogContent>
          <DialogActions>
            <Button
              appearance="primary"
              autoFocus
              onClick={() => {
                confirm?.onConfirm();
                onClose();
              }}
            >
              {confirm?.action}
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
