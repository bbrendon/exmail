// A small modal question with a few answers: "This event / All events in the series", "Delete / Cancel".

import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, RadioGroup, Radio } from '@fluentui/react-components';
import { useState } from 'react';

export interface ChoiceDialogProps<T extends string> {
  title: string;
  text?: string;
  /** Radio choices (the first is picked), or none for a plain confirmation. */
  choices?: { value: T; label: string }[];
  confirm: string;
  onConfirm: (choice: T | null) => void;
  onCancel: () => void;
}

export function ChoiceDialog<T extends string>({ title, text, choices, confirm, onConfirm, onCancel }: ChoiceDialogProps<T>) {
  const [value, setValue] = useState<T | null>(choices?.[0]?.value ?? null);
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onCancel()}>
      <DialogSurface style={{ maxWidth: '420px' }}>
        <DialogBody>
          <DialogTitle>{title}</DialogTitle>
          <DialogContent>
            {text}
            {choices && (
              <RadioGroup value={value ?? undefined} onChange={(_, d) => setValue(d.value as T)} aria-label={title}>
                {choices.map((c) => (
                  <Radio key={c.value} value={c.value} label={c.label} />
                ))}
              </RadioGroup>
            )}
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={() => onConfirm(value)}>
              {confirm}
            </Button>
            <Button onClick={onCancel}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
