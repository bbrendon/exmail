// 365's "Select folder" modal of the search folder form (live 365 2026-12-20, measured: 490 wide, radius 8, padding 24, H2 "Select
// folder" 20px/600, "Choose a folder.", the search box "Type folder or group name", a single-select folder tree with a 34px row
// pitch and the buttons New folder / Select (disabled until a folder is picked) / Cancel).

import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Input, Text, Tree, TreeItem, TreeItemLayout, makeStyles, tokens } from '@fluentui/react-components';
import { Folder20Regular, Search20Regular } from '@fluentui/react-icons';
import { useState } from 'react';
import type { MailFolder } from '../../api/types';

const useStyles = makeStyles({
  surface: {
    width: '490px',
    maxWidth: '490px',
    padding: '24px',
    borderRadius: '8px',
    boxSizing: 'border-box',
  },
  body: {
    display: 'flex',
    flexDirection: 'column',
    rowGap: '12px',
    padding: 0,
  },
  title: {
    fontSize: '20px',
    lineHeight: '28px',
    fontWeight: tokens.fontWeightSemibold,
    margin: 0,
  },
  tree: { maxHeight: '340px', overflowY: 'auto' },
  row: { minHeight: '34px' },
  actions: { display: 'flex', justifyContent: 'flex-start', columnGap: '8px' },
  grow: { flex: 1 },
});

type Entry = { folder: MailFolder; depth: number };

export function SelectFolderDialog({
  open,
  entries,
  onSelect,
  onClose,
  onNew,
}: {
  open: boolean;
  entries: Entry[];
  onSelect: (f: MailFolder) => void;
  onClose: () => void;
  onNew: (name: string) => Promise<MailFolder | undefined>;
}) {
  const styles = useStyles();
  const [picked, setPicked] = useState<string>();
  const [query, setQuery] = useState('');
  const [naming, setNaming] = useState(false);
  const [name, setName] = useState('');
  const q = query.trim().toLowerCase();
  const ids = new Set(entries.map((e) => e.folder.id));
  const kids = (id: string | null) => entries.filter((e) => (e.folder.parentFolderId && ids.has(e.folder.parentFolderId) ? e.folder.parentFolderId : null) === id);
  const finish = () => {
    setPicked(undefined);
    setQuery('');
    setNaming(false);
    setName('');
    onClose();
  };
  const node = (e: Entry) => {
    const sub = kids(e.folder.id);
    const layout = (
      <TreeItemLayout className={styles.row} iconBefore={<Folder20Regular />} style={picked === e.folder.id ? { fontWeight: 600 } : undefined} onClick={() => setPicked(e.folder.id)}>
        {e.folder.displayName}
      </TreeItemLayout>
    );
    return sub.length ? (
      <TreeItem key={e.folder.id} itemType="branch" value={e.folder.id} aria-selected={picked === e.folder.id}>
        {layout}
        <Tree>{sub.map(node)}</Tree>
      </TreeItem>
    ) : (
      <TreeItem key={e.folder.id} itemType="leaf" value={e.folder.id} aria-selected={picked === e.folder.id}>
        {layout}
      </TreeItem>
    );
  };
  const flat = entries.filter((e) => e.folder.displayName.toLowerCase().includes(q));
  const createFolder = async () => {
    const n = name.trim();
    if (!n) return;
    const f = await onNew(n);
    if (f) {
      setPicked(f.id);
      setNaming(false);
      setName('');
    }
  };
  return (
    <Dialog open={open} onOpenChange={(_, d) => !d.open && finish()}>
      <DialogSurface className={styles.surface} aria-label="Select folder">
        <DialogBody className={styles.body}>
          <DialogTitle as="h2" className={styles.title}>
            Select folder
          </DialogTitle>
          <DialogContent className={styles.body}>
            <Text size={300}>Choose a folder.</Text>
            <Input contentBefore={<Search20Regular />} placeholder="Type folder or group name" aria-label="Type folder or group name" value={query} onChange={(_, d) => setQuery(d.value)} />
            <Tree aria-label="Folders" className={styles.tree}>
              {q
                ? flat.map((e) => (
                    <TreeItem key={e.folder.id} itemType="leaf" value={e.folder.id} aria-selected={picked === e.folder.id}>
                      <TreeItemLayout className={styles.row} iconBefore={<Folder20Regular />} onClick={() => setPicked(e.folder.id)}>
                        {e.folder.displayName}
                      </TreeItemLayout>
                    </TreeItem>
                  ))
                : kids(null).map(node)}
            </Tree>
            {naming && <Input aria-label="Folder name" placeholder="Folder name" value={name} onChange={(_, d) => setName(d.value)} onKeyDown={(e) => e.key === 'Enter' && void createFolder()} />}
          </DialogContent>
          <DialogActions className={styles.actions}>
            <Button onClick={() => (naming ? void createFolder() : setNaming(true))}>New folder</Button>
            <Button
              appearance="primary"
              disabled={!picked}
              onClick={() => {
                const f = entries.find((e) => e.folder.id === picked)?.folder;
                if (f) onSelect(f);
                finish();
              }}
            >
              Select
            </Button>
            <Button onClick={finish}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
