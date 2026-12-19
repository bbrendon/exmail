// "Import contacts" and "Export contacts" (365 locale strings of the People ribbon), over transfer.ts.

import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, MessageBar, MessageBarBody, Radio, RadioGroup, Text } from '@fluentui/react-components';
import { useRef, useState } from 'react';
import type { Contact, ContactInput } from './api';
import { MAX_IMPORT_BYTES, contactsToCsv, contactsToVCard, download, parseImport } from './transfer';

export function ImportDialog({ onImport, onClose }: { onImport: (list: ContactInput[], progress: (done: number) => void) => Promise<number>; onClose: () => void }) {
  const file = useRef<HTMLInputElement>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ intent: 'error' | 'success'; text: string } | null>(null);

  const pick = async (f: File | undefined) => {
    if (!f) return;
    if (f.size > MAX_IMPORT_BYTES) {
      setMessage({ intent: 'error', text: 'We weren’t able to import your contacts. Please try again later.' });
      return;
    }
    setBusy(true);
    setMessage(null);
    try {
      const list = parseImport(f.name, await f.text());
      if (!list.length) throw new Error('none');
      const done = await onImport(list, () => undefined);
      setMessage({ intent: done === list.length ? 'success' : 'error', text: `Imported ${done} of ${list.length} contacts.` });
    } catch {
      setMessage({ intent: 'error', text: 'We weren’t able to import your contacts. Please try again later.' });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface style={{ maxWidth: '480px' }}>
        <DialogBody>
          <DialogTitle>Import contacts</DialogTitle>
          <DialogContent style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            <Text>You can import contacts from other email apps using a comma separated values file (CSV) or a vCard file (VCF). For best results, make sure that the file has UTF-8 encoding.</Text>
            <Text>The contacts you import will not overwrite any of your existing contacts.</Text>
            {message && (
              <MessageBar intent={message.intent}>
                <MessageBarBody>{message.text}</MessageBarBody>
              </MessageBar>
            )}
            <input ref={file} type="file" accept=".csv,.vcf,text/csv,text/vcard" hidden aria-label="Contacts file" onChange={(e) => void pick(e.target.files?.[0])} />
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={busy} onClick={() => file.current?.click()}>
              {busy ? 'Importing contacts' : 'Browse'}
            </Button>
            <Button onClick={onClose}>Close</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

export function ExportDialog({ contacts, onClose }: { contacts: Contact[]; onClose: () => void }) {
  const [format, setFormat] = useState<'csv' | 'vcf'>('csv');
  const run = () => {
    if (format === 'csv') download('contacts.csv', `\uFEFF${contactsToCsv(contacts)}`, 'text/csv;charset=utf-8');
    else download('contacts.vcf', contactsToVCard(contacts), 'text/vcard;charset=utf-8');
    onClose();
  };
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface style={{ maxWidth: '440px' }}>
        <DialogBody>
          <DialogTitle>Export contacts</DialogTitle>
          <DialogContent>
            <Text>Exporting your contacts creates a comma separated values file (CSV) that you can use to upload your contacts to the other app.</Text>
            <RadioGroup value={format} onChange={(_, d) => setFormat(d.value as 'csv' | 'vcf')} aria-label="Export contacts">
              <Radio value="csv" label="CSV" />
              <Radio value="vcf" label="vCard (VCF)" />
            </RadioGroup>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={!contacts.length} onClick={run}>
              {`Export contacts (${contacts.length})`}
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
