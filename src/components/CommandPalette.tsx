import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { Search, X } from 'lucide-react';
import { getApi } from '@/api/client';
import type { ContextId, NamespaceScope, SearchResultItem } from '@/types/ipc';
import { scopeLabel } from '@/types/ipc';

interface CommandPaletteProps {
  open: boolean;
  onClose: () => void;
  contextId: ContextId | null;
  scope: NamespaceScope;
  onSelect: (item: SearchResultItem) => void;
}

function groupNameFor(item: SearchResultItem): string {
  if (item.resourceRef) return 'Resources';
  const cat = item.category.toLowerCase();
  if (cat.includes('nav')) return 'Navigation';
  if (cat.includes('context')) return 'Contexts';
  if (cat.includes('namespace')) return 'Namespaces';
  return item.category || 'Actions';
}

export function CommandPalette({
  open,
  onClose,
  contextId,
  scope,
  onSelect,
}: CommandPaletteProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const didSelectRef = useRef(false);
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<SearchResultItem[]>([]);
  const [activeIndex, setActiveIndex] = useState(0);

  useEffect(() => {
    const el = dialogRef.current;
    if (!el) return;
    if (open && !el.open) {
      didSelectRef.current = false;
      previousFocusRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      el.showModal();
      setQuery('');
      setActiveIndex(0);
      setTimeout(() => inputRef.current?.focus(), 0);
    } else if (!open && el.open) {
      el.close();
      if (!didSelectRef.current) {
        previousFocusRef.current?.focus();
      }
      didSelectRef.current = false;
    }
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onWindowKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener('keydown', onWindowKeyDown, true);
    return () => window.removeEventListener('keydown', onWindowKeyDown, true);
  }, [open, onClose]);

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    const handle = window.setTimeout(async () => {
      try {
        const items = await getApi().searchPalette(contextId, scope, query, 30);
        if (!cancelled) {
          setResults(items);
          setActiveIndex(0);
        }
      } catch {
        if (!cancelled) setResults([]);
      }
    }, 30);
    return () => {
      cancelled = true;
      window.clearTimeout(handle);
    };
  }, [open, query, contextId, scope]);

  const grouped = useMemo(() => {
    const order = ['Navigation', 'Contexts', 'Namespaces', 'Resources', 'Actions'];
    const map = new Map<string, Array<{ item: SearchResultItem; flatIndex: number }>>();
    const orderedFlat: SearchResultItem[] = [];
    for (const item of results) {
      const grp = groupNameFor(item);
      if (!map.has(grp)) map.set(grp, []);
      map.get(grp)!.push({ item, flatIndex: 0 });
    }
    const sections: Array<{ group: string; items: Array<{ item: SearchResultItem; flatIndex: number }> }> = [];
    const sortedKeys = Array.from(map.keys()).sort((a, b) => {
      const ia = order.indexOf(a);
      const ib = order.indexOf(b);
      if (ia === -1 && ib === -1) return a.localeCompare(b);
      if (ia === -1) return 1;
      if (ib === -1) return -1;
      return ia - ib;
    });
    for (const grp of sortedKeys) {
      const bucket = map.get(grp)!;
      const mapped = bucket.map(({ item }) => {
        const flatIndex = orderedFlat.length;
        orderedFlat.push(item);
        return { item, flatIndex };
      });
      sections.push({ group: grp, items: mapped });
    }
    return { sections, orderedFlat };
  }, [results]);

  const handleKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    const total = grouped.orderedFlat.length;
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setActiveIndex((i) => Math.min(i + 1, Math.max(0, total - 1)));
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setActiveIndex((i) => Math.max(0, i - 1));
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const item = grouped.orderedFlat[activeIndex];
      if (item) {
        didSelectRef.current = true;
        onSelect(item);
        onClose();
      }
    }
  };

  return (
    <dialog
      ref={dialogRef}
      className="palette-dialog"
      aria-labelledby="palette-title"
      onClose={onClose}
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
    >
      <div className="dialog-inner">
        <div className="dialog-header" style={{ padding: '10px 14px' }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flex: 1 }}>
            <Search size={16} aria-hidden="true" />
            <h1 id="palette-title" className="visually-hidden">
              Command palette
            </h1>
            <input
              ref={inputRef}
              type="search"
              role="combobox"
              aria-expanded={open}
              aria-controls="command-palette-listbox"
              aria-activedescendant={
                grouped.orderedFlat[activeIndex] ? `palette-opt-${activeIndex}` : undefined
              }
              aria-label="Search resources, namespaces, contexts, and views"
              placeholder={`Jump to view, context, namespace, or resource (${scopeLabel(scope)})...`}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={handleKeyDown}
              style={{
                flex: 1,
                border: 0,
                outline: 'none',
                background: 'transparent',
                fontSize: '0.94rem',
              }}
            />
          </div>
          <button
            type="button"
            className="dialog-close-btn"
            aria-label="Close command palette"
            onClick={onClose}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>

        <div className="dialog-content" style={{ padding: '6px 8px', gap: 4 }}>
          <div role="status" aria-live="polite" className="visually-hidden">
            {`${grouped.orderedFlat.length} matching results`}
          </div>
          {grouped.orderedFlat.length === 0 ? (
            <div style={{ padding: 16, color: 'var(--isakoso-ink-muted)', fontSize: '0.84rem' }}>
              No matching views, namespaces, contexts, or resources in active scope.
            </div>
          ) : (
            <div
              id="command-palette-listbox"
              role="listbox"
              aria-label="Command palette results"
              className="dropdown-list"
            >
              {grouped.sections.map(({ group, items }) => (
                <div key={group} role="group" aria-label={group}>
                  <div className="palette-group-header">{group}</div>
                  {items.map(({ item, flatIndex }) => (
                    <button
                      key={item.id}
                      id={`palette-opt-${flatIndex}`}
                      type="button"
                      role="option"
                      aria-selected={flatIndex === activeIndex}
                      className="dropdown-item"
                      onMouseEnter={() => setActiveIndex(flatIndex)}
                      onClick={() => {
                        didSelectRef.current = true;
                        onSelect(item);
                        onClose();
                      }}
                    >
                      <div style={{ minWidth: 0 }}>
                        <div style={{ fontWeight: 600, overflow: 'hidden', textOverflow: 'ellipsis' }}>
                          {item.title}
                        </div>
                        <div style={{ fontSize: '0.75rem', color: 'var(--isakoso-ink-muted)' }}>
                          {item.subtitle}
                        </div>
                      </div>
                      {item.resourceRef && (
                        <span className="status-pill info" style={{ flexShrink: 0 }}>
                          {item.kind}
                        </span>
                      )}
                    </button>
                  ))}
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="palette-footer" aria-hidden="true">
          <span>
            <span className="kbd">↑↓</span> Navigate · <span className="kbd">Enter</span> Select ·{' '}
            <span className="kbd">Esc</span> Close
          </span>
          <span className="tabular">{grouped.orderedFlat.length} results</span>
        </div>
      </div>
    </dialog>
  );
}
