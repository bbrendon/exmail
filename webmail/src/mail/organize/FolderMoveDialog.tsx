// "Move" of the folder menu (365: locale kzaKVb "Move folder"): a list of the folders the folder can go into.

import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Tree, TreeItem, TreeItemLayout } from '@fluentui/react-components';
import { Folder20Regular } from '@fluentui/react-icons';
import { useState } from 'react';
import type { MailFolder } from '../../api/types';
import { moveTargets } from './folderOps';

export function FolderMoveDialog({ folder, all, onMove, onClose }: { folder: MailFolder | null; all: readonly MailFolder[]; onMove: (f: MailFolder, dest: MailFolder) => void; onClose: () => void }) {
  const [dest, setDest] = useState<MailFolder | null>(null);
  const targets = folder ? moveTargets(folder, all) : [];
  return (
    <Dialog open={folder !== null} onOpenChange={(_, d) => !d.open && (setDest(null), onClose())}>
      <DialogSurface>
        <DialogBody>
          <DialogTitle>Move folder</DialogTitle>
          <DialogContent>
            <Tree aria-label={`Move ${folder?.displayName ?? ''} to`} data-testid="folder-move-list">
              {targets.map((t) => (
                <TreeItem key={t.id} itemType="leaf" value={t.id} aria-selected={dest?.id === t.id} onClick={() => setDest(t)}>
                  <TreeItemLayout iconBefore={<Folder20Regular />} style={dest?.id === t.id ? { fontWeight: 600 } : undefined}>
                    {t.displayName}
                  </TreeItemLayout>
                </TreeItem>
              ))}
            </Tree>
          </DialogContent>
          <DialogActions>
            <Button
              appearance="primary"
              disabled={!dest}
              onClick={() => {
                if (folder && dest) onMove(folder, dest);
                setDest(null);
                onClose();
              }}
            >
              Move
            </Button>
            <Button onClick={() => (setDest(null), onClose())}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
