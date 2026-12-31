import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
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

export function CommandPalette({
  open,
  onClose,
  contextId,
  scope,
  onSelect,
}: CommandPaletteProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<SearchResultItem[]>([]);
  const [activeIndex, setActiveIndex] = useState(0);

  useEffect(() => {
    const el = dialogRef.current;
    if (!el) return;
    if (open && !el.open) {
      el.showModal();
      setQuery('');
      setActiveIndex(0);
      setTimeout(() => inputRef.current?.focus(), 0);
    } else if (!open && el.open) {
      el.close();
    }
  }, [open]);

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

  const handleKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setActiveIndex((i) => Math.min(i + 1, Math.max(0, results.length - 1)));
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setActiveIndex((i) => Math.max(0, i - 1));
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const item = results[activeIndex];
      if (item) {
        onSelect(item);
        onClose();
      }
    }
  };

  return (
    <dialog
      ref={dialogRef}
      aria-labelledby="palette-title"
      onClose={onClose}
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
    >
      <div className="dialog-inner">
        <div className="dialog-header">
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
              aria-activedescendant={results[activeIndex] ? `palette-opt-${activeIndex}` : undefined}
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
                fontSize: '0.95rem',
              }}
            />
          </div>
          <button
            type="button"
            className="btn btn-quiet"
            aria-label="Close command palette"
            onClick={onClose}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>
        <div className="dialog-content" style={{ padding: 8, gap: 4 }}>
          <div role="status" aria-live="polite" className="visually-hidden">
            {results.length} matching results
          </div>
          {results.length === 0 ? (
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
              {results.map((item, idx) => (
                <button
                  key={item.id}
                  id={`palette-opt-${idx}`}
                  type="button"
                  role="option"
                  aria-selected={idx === activeIndex}
                  className="dropdown-item"
                  onMouseEnter={() => setActiveIndex(idx)}
                  onClick={() => {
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
                  <span className={item.resourceRef ? 'status-pill info' : 'status-pill stale'}>
                    {item.resourceRef ? item.kind : item.category}
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>
      </div>
    </dialog>
  );
}
