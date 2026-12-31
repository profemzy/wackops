import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import { ArrowDown, ArrowUp, ArrowUpDown } from 'lucide-react';

export interface ColumnDef<T> {
  id: string;
  header: string;
  sortable?: boolean;
  type?: 'text' | 'number' | 'actions';
  width?: string;
  sortValue?: (row: T) => string | number;
  render: (row: T) => ReactNode;
}

export interface DefaultSort {
  colId: string;
  dir: 'ascending' | 'descending';
}

interface DataTableProps<T> {
  caption: string;
  rows: T[];
  columns: ColumnDef<T>[];
  getRowId: (row: T) => string;
  selectedRowId: string | null;
  onSelectRow: (row: T) => void;
  onSortedRowsChange?: (sortedRows: T[]) => void;
  defaultSort?: DefaultSort;
  rowHeight?: number;
  tableLayout?: 'auto' | 'fixed';
  emptyContent?: ReactNode;
}

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });

export function DataTable<T>({
  caption,
  rows,
  columns,
  getRowId,
  selectedRowId,
  onSelectRow,
  onSortedRowsChange,
  defaultSort,
  rowHeight = 40,
  tableLayout = 'fixed',
  emptyContent,
}: DataTableProps<T>) {
  const scrollRef = useRef<HTMLTableSectionElement>(null);
  const [sortCol, setSortCol] = useState<string | null>(defaultSort?.colId ?? null);
  const [sortDir, setSortDir] = useState<'ascending' | 'descending'>(defaultSort?.dir ?? 'ascending');
  const [announcement, setAnnouncement] = useState('');
  const [scrollbarWidth, setScrollbarWidth] = useState(0);

  const sortedRows = useMemo(() => {
    if (!sortCol) return rows;
    const col = columns.find((c) => c.id === sortCol);
    if (!col?.sortValue) return rows;
    const factor = sortDir === 'ascending' ? 1 : -1;
    const copy = [...rows];
    copy.sort((a, b) => {
      const av = col.sortValue!(a);
      const bv = col.sortValue!(b);
      if (typeof av === 'number' && typeof bv === 'number') {
        return factor * (av - bv);
      }
      return factor * collator.compare(String(av), String(bv));
    });
    return copy;
  }, [rows, columns, sortCol, sortDir]);

  useEffect(() => {
    onSortedRowsChange?.(sortedRows);
  }, [sortedRows, onSortedRowsChange]);

  // Keep header right-padding aligned with body vertical scrollbar width so the scrollbar starts
  // strictly below the header bottom border without shifting column alignment.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const measure = () => {
      const w = Math.max(0, el.offsetWidth - el.clientWidth);
      setScrollbarWidth((prev) => (prev === w ? prev : w));
    };
    measure();
    const raf = window.requestAnimationFrame(measure);
    if (typeof ResizeObserver === 'undefined') {
      return () => window.cancelAnimationFrame(raf);
    }
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => {
      window.cancelAnimationFrame(raf);
      ro.disconnect();
    };
  }, [rows.length, columns.length, rowHeight]);

  const virtualizer = useVirtualizer({
    count: sortedRows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => rowHeight,
    overscan: 10,
    initialRect: { width: 1000, height: 600 },
  });

  const handleSort = (col: ColumnDef<T>) => {
    if (!col.sortable) return;
    const nextDir: 'ascending' | 'descending' =
      sortCol === col.id && sortDir === 'ascending' ? 'descending' : 'ascending';
    setSortCol(col.id);
    setSortDir(nextDir);
    setAnnouncement(`Sorted by ${col.header}, ${nextDir}, ${rows.length} rows`);
  };

  const rowRefs = useRef<Map<string, HTMLTableRowElement>>(new Map());

  const focusRow = (row: T, index: number) => {
    virtualizer.scrollToIndex(index, { align: 'auto' });
    const id = getRowId(row);
    window.requestAnimationFrame(() => {
      rowRefs.current.get(id)?.focus();
    });
  };

  const handleRowKeyDown = (e: KeyboardEvent<HTMLTableRowElement>, index: number) => {
    // Do not intercept Enter/Space/Arrows when focus is on an interactive child button inside the row
    if (e.target !== e.currentTarget) return;
    if (e.key === 'ArrowDown' && index + 1 < sortedRows.length) {
      e.preventDefault();
      const next = sortedRows[index + 1];
      if (next) focusRow(next, index + 1);
    } else if (e.key === 'ArrowUp' && index > 0) {
      e.preventDefault();
      const prev = sortedRows[index - 1];
      if (prev) focusRow(prev, index - 1);
    } else if (e.key === 'Home' && sortedRows.length > 0) {
      e.preventDefault();
      const first = sortedRows[0];
      if (first) focusRow(first, 0);
    } else if (e.key === 'End' && sortedRows.length > 0) {
      e.preventDefault();
      const last = sortedRows[sortedRows.length - 1];
      if (last) focusRow(last, sortedRows.length - 1);
    } else if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      const curr = sortedRows[index];
      if (curr) onSelectRow(curr);
    }
  };

  if (rows.length === 0 && emptyContent) {
    return <>{emptyContent}</>;
  }

  const virtualItems = virtualizer.getVirtualItems();
  // Fallback for headless/test environments where ResizeObserver reports 0x0 viewport
  const renderIndices =
    virtualItems.length > 0
      ? virtualItems.map((v) => v.index)
      : sortedRows.slice(0, 50).map((_, i) => i);
  const topPad = virtualItems.length > 0 ? (virtualItems[0]?.start ?? 0) : 0;
  const totalHeight = virtualizer.getTotalSize();
  const bottomPad =
    virtualItems.length > 0
      ? Math.max(0, totalHeight - (virtualItems[virtualItems.length - 1]?.end ?? 0))
      : 0;

  return (
    <div className="table-shell">
      <div role="status" aria-live="polite" className="visually-hidden">
        {announcement}
      </div>
      <div className="table-viewport" role="region" aria-label={caption}>
        <table
          role="table"
          className={`data-table data-table-split${tableLayout === 'fixed' ? ' fixed-layout' : ''}`}
          aria-label={caption}
        >
          <caption className="visually-hidden">{caption}</caption>
          <thead
            role="rowgroup"
            className="data-table-head"
            style={scrollbarWidth > 0 ? { paddingRight: `${scrollbarWidth}px` } : undefined}
          >
            <tr role="row" className="data-table-tr">
              {columns.map((col) => {
                const isSorted = sortCol === col.id;
                const cellClass =
                  col.type === 'number'
                    ? 'col-num'
                    : col.type === 'actions'
                      ? 'col-actions'
                      : undefined;
                return (
                  <th
                    key={col.id}
                    role="columnheader"
                    scope="col"
                    className={cellClass}
                    style={col.width ? { width: col.width } : undefined}
                    aria-sort={isSorted ? sortDir : undefined}
                  >
                    {col.sortable ? (
                      <button
                        type="button"
                        className="sort-btn"
                        data-sorted={isSorted ? 'true' : undefined}
                        aria-description="Sortable"
                        onClick={() => handleSort(col)}
                      >
                        <span>{col.header}</span>
                        {isSorted ? (
                          sortDir === 'ascending' ? (
                            <ArrowUp size={13} aria-hidden="true" className="sort-icon-active" />
                          ) : (
                            <ArrowDown size={13} aria-hidden="true" className="sort-icon-active" />
                          )
                        ) : (
                          <ArrowUpDown size={12} aria-hidden="true" className="sort-icon-idle" />
                        )}
                      </button>
                    ) : (
                      col.header
                    )}
                  </th>
                );
              })}
            </tr>
          </thead>
          <tbody ref={scrollRef} role="rowgroup" className="data-table-body">
            {topPad > 0 && (
              <tr aria-hidden="true" className="data-table-spacer">
                <td colSpan={columns.length} style={{ height: `${topPad}px`, padding: 0, border: 0 }} />
              </tr>
            )}
            {renderIndices.map((rowIndex) => {
              const row = sortedRows[rowIndex];
              if (!row) return null;
              const rowId = getRowId(row);
              const isSelected = rowId === selectedRowId;
              return (
                <tr
                  key={rowId}
                  ref={(el) => {
                    if (el) rowRefs.current.set(rowId, el);
                    else rowRefs.current.delete(rowId);
                  }}
                  role="row"
                  className={`data-row data-table-tr${isSelected ? ' selected' : ''}`}
                  data-selected={isSelected ? 'true' : undefined}
                  style={{ height: `${rowHeight}px` }}
                  tabIndex={0}
                  onClick={() => onSelectRow(row)}
                  onKeyDown={(e) => handleRowKeyDown(e, rowIndex)}
                >
                  {columns.map((col) => {
                    const cellClass =
                      col.type === 'number'
                        ? 'col-num'
                        : col.type === 'actions'
                          ? 'col-actions'
                          : undefined;
                    return (
                      <td
                        key={col.id}
                        role="cell"
                        className={cellClass}
                        style={col.width ? { width: col.width } : undefined}
                      >
                        {col.render(row)}
                      </td>
                    );
                  })}
                </tr>
              );
            })}
            {bottomPad > 0 && (
              <tr aria-hidden="true" className="data-table-spacer">
                <td colSpan={columns.length} style={{ height: `${bottomPad}px`, padding: 0, border: 0 }} />
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}
