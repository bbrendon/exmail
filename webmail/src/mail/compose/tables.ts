// Tables in the compose body: what 365's Insert > Table inserts and its "Table options" edit (strings "Insert table...",
// "Insert above/below/left/right", "Delete rows/columns/table" of owa.consolidated.mail.runtime). Merge/split cells
// ("Merge cells", "Split cells") are not built (see analysis/95-webmail.md §7.25).

export const MAX_TABLE_ROWS = 50;
export const MAX_TABLE_COLS = 20;
/** The size picker's grid. */
export const PICKER_ROWS = 8;
export const PICKER_COLS = 10;

const CELL_STYLE = 'border:1px solid #bdbdbd;padding:4px 8px;min-width:48px';

function clamp(n: number, max: number): number {
  return Number.isFinite(n) ? Math.min(max, Math.max(1, Math.trunc(n))) : 1;
}

function cellHtml(): string {
  return `<td style="${CELL_STYLE}"><br></td>`;
}

/** An empty table of rows x columns (bounded) followed by a line to continue writing in. */
export function tableHtml(rows: number, cols: number): string {
  const r = clamp(rows, MAX_TABLE_ROWS);
  const c = clamp(cols, MAX_TABLE_COLS);
  const row = `<tr>${cellHtml().repeat(c)}</tr>`;
  return `<table style="border-collapse:collapse;width:100%"><tbody>${row.repeat(r)}</tbody></table><div><br></div>`;
}

export type TableOp = 'insertAbove' | 'insertBelow' | 'insertLeft' | 'insertRight' | 'deleteRows' | 'deleteColumns' | 'deleteTable';

/** The table cell an editor node is in, if the cell is inside `root`. */
export function cellOf(node: Node | null, root: Node | null): HTMLTableCellElement | null {
  let n: Node | null = node;
  while (n && n !== root) {
    if (n.nodeType === 1 && ['TD', 'TH'].includes((n as Element).tagName)) return root?.contains(n) ? (n as HTMLTableCellElement) : null;
    n = n.parentNode;
  }
  return null;
}

function newCell(like: HTMLTableCellElement): HTMLTableCellElement {
  const td = like.ownerDocument.createElement('td');
  td.setAttribute('style', like.getAttribute('style') ?? CELL_STYLE);
  td.appendChild(like.ownerDocument.createElement('br'));
  return td;
}

/** Applies a table edit at `cell`; returns false when it cannot (a row cap, an irregular table). */
export function tableOp(cell: HTMLTableCellElement, op: TableOp): boolean {
  const row = cell.parentElement as HTMLTableRowElement | null;
  const table = cell.closest('table');
  if (!row || !table) return false;
  const rows = Array.from(table.rows);
  const col = cell.cellIndex;
  switch (op) {
    case 'insertAbove':
    case 'insertBelow': {
      if (rows.length >= MAX_TABLE_ROWS) return false;
      const tr = row.ownerDocument.createElement('tr');
      for (const c of Array.from(row.cells)) tr.appendChild(newCell(c));
      row.parentNode?.insertBefore(tr, op === 'insertAbove' ? row : row.nextSibling);
      return true;
    }
    case 'insertLeft':
    case 'insertRight': {
      if (row.cells.length >= MAX_TABLE_COLS) return false;
      for (const r of rows) {
        const at = r.cells[Math.min(col, r.cells.length - 1)];
        if (at) r.insertBefore(newCell(at), op === 'insertLeft' ? at : at.nextSibling);
      }
      return true;
    }
    case 'deleteRows':
      if (rows.length <= 1) table.remove();
      else row.remove();
      return true;
    case 'deleteColumns':
      if (row.cells.length <= 1) table.remove();
      else for (const r of rows) r.cells[Math.min(col, r.cells.length - 1)]?.remove();
      return true;
    case 'deleteTable':
      table.remove();
      return true;
  }
}
