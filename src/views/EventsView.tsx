import { useEffect, useMemo, useRef, useState } from 'react';
import { RefreshCw, X } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
import { EmptyList } from '@/components/EmptyList';
import { HealthBadge } from '@/components/StatusBadge';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import type {
  ContextInfo,
  ErrorDetail,
  EventSummary,
  Generation,
  NamespaceScope,
  RequestState,
} from '@/types/ipc';
import { allowsNumericCount, formatRelativeTime, formatUtcTimestamp, scopeLabel } from '@/types/ipc';

interface EventsViewProps {
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  density?: 'comfortable' | 'compact';
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

export function EventsView({
  context,
  generation,
  scope,
  density = 'comfortable',
  onFreshness,
}: EventsViewProps) {
  const [state, setState] = useState<RequestState>('idle');
  const [events, setEvents] = useState<EventSummary[]>([]);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [typeFilter, setTypeFilter] = useState<'all' | 'Warning' | 'Normal'>('all');
  const [search, setSearch] = useState('');
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const inEditable =
        e.target instanceof HTMLInputElement ||
        e.target instanceof HTMLTextAreaElement ||
        e.target instanceof HTMLSelectElement;
      if (e.key === '/' && !e.ctrlKey && !e.metaKey && !e.altKey && !inEditable) {
        if (document.querySelector('dialog[open]')) return;
        e.preventDefault();
        searchInputRef.current?.focus();
        searchInputRef.current?.select();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const seqRef = useRef(0);
  const prevCtxRef = useRef<string | null>(null);
  const load = async () => {
    if (!context) {
      setEvents([]);
      return;
    }
    const targetCtxId = context.id;
    const seq = ++seqRef.current;
    if (prevCtxRef.current !== targetCtxId) {
      prevCtxRef.current = targetCtxId;
      setEvents([]);
      setSelectedId(null);
    }
    setState('loading');
    setError(null);
    try {
      const res = await getApi().listEvents(targetCtxId, generation, scope);
      if (seq !== seqRef.current || res.contextId !== targetCtxId) return;
      setState(res.state);
      setError(res.error);
      setEvents(res.data ?? []);
      onFreshness?.(targetCtxId, res.state, res.lastSuccessAt, res.error);
    } catch (err) {
      if (seq !== seqRef.current) return;
      setState('error');
      setError({
        code: 'EVENTS_ERROR',
        message: String(err),
        httpStatus: null,
        retryable: true,
        nextStep: 'Retry loading events.',
        correlationId: 'local',
      });
    }
  };

  useEffect(() => {
    void load();
    return () => {
      seqRef.current += 1;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [context?.id, generation, scope.kind, scope.kind === 'single' ? scope.namespace : '']);

  const typeCounts = useMemo(() => {
    let warning = 0;
    let normal = 0;
    for (const e of events) {
      if (e.eventType === 'Warning') warning += 1;
      else normal += 1;
    }
    return { all: events.length, Warning: warning, Normal: normal };
  }, [events]);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return events.filter((e) => {
      if (typeFilter !== 'all' && e.eventType !== typeFilter) return false;
      if (!q) return true;
      return `${e.reason} ${e.involvedKind} ${e.involvedName} ${e.involvedNamespace ?? ''} ${e.message}`
        .toLowerCase()
        .includes(q);
    });
  }, [events, typeFilter, search]);

  const selectedEvent = useMemo(
    () => filtered.find((e) => e.uid === selectedId) ?? null,
    [filtered, selectedId],
  );

  const columns: ColumnDef<EventSummary>[] = [
    {
      id: 'type',
      header: 'Type',
      sortable: true,
      width: '11%',
      sortValue: (e) => e.eventType,
      render: (e) => (
        <HealthBadge health={e.eventType === 'Warning' ? 'warning' : 'info'} label={e.eventType} />
      ),
    },
    {
      id: 'reason',
      header: 'Reason',
      sortable: true,
      width: '13%',
      sortValue: (e) => e.reason,
      render: (e) => (
        <strong className="mono" title={e.reason}>
          {e.reason}
        </strong>
      ),
    },
    {
      id: 'object',
      header: 'Object',
      sortable: true,
      width: '19%',
      sortValue: (e) => `${e.involvedKind}/${e.involvedName}`,
      render: (e) => (
        <span className="mono" title={`${e.involvedKind}/${e.involvedName}`}>
          {e.involvedKind}/{e.involvedName}
        </span>
      ),
    },
    {
      id: 'namespace',
      header: 'Namespace',
      sortable: true,
      width: '12%',
      sortValue: (e) => e.involvedNamespace ?? '',
      render: (e) => <span className="mono cell-secondary">{e.involvedNamespace ?? '-'}</span>,
    },
    {
      id: 'count',
      header: 'Count',
      sortable: true,
      type: 'number',
      width: '8%',
      sortValue: (e) => e.count,
      render: (e) => <span className="tabular">{e.count}</span>,
    },
    {
      id: 'lastSeen',
      header: 'Last Seen',
      sortable: true,
      type: 'number',
      width: '11%',
      sortValue: (e) => {
        const ts = e.lastSeen ?? e.firstSeen;
        return ts ? Date.parse(ts) || 0 : 0;
      },
      render: (e) => {
        const ts = e.lastSeen ?? e.firstSeen;
        return (
          <span className="tabular cell-secondary" title={ts ? formatUtcTimestamp(ts) : undefined}>
            {formatRelativeTime(ts)}
          </span>
        );
      },
    },
    {
      id: 'message',
      header: 'Message',
      width: '26%',
      render: (e) => <span title={e.message}>{e.message}</span>,
    },
  ];

  return (
    <>
      <div className="view-header">
        <div>
          <h1 className="view-title">
            Events{' '}
            <span className="tabular" style={{ color: 'var(--wackops-ink-muted)', fontWeight: 500 }}>
              ({allowsNumericCount(state) ? filtered.length : '--'})
            </span>
          </h1>
          <p className="view-scope-subtitle">
            Kubernetes cluster events in <strong>{scopeLabel(scope)}</strong>
          </p>
        </div>
        <button type="button" className="btn" onClick={() => void load()} disabled={!context}>
          <RefreshCw size={14} aria-hidden="true" />
          Refresh
        </button>
      </div>

      <div className="toolbar-row">
        <input
          ref={searchInputRef}
          type="search"
          className="input"
          style={{ minWidth: 260, flex: '0 1 360px' }}
          aria-label="Filter events"
          placeholder="Filter by reason, object, or message (/ to filter)..."
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        <div className="segmented-group" role="group" aria-label="Event type filter">
          {(['all', 'Warning', 'Normal'] as const).map((t) => {
            const label = t === 'all' ? 'All' : t;
            const count = allowsNumericCount(state) ? typeCounts[t] : null;
            return (
              <button
                key={t}
                type="button"
                className="segmented-btn"
                aria-pressed={typeFilter === t}
                aria-label={count !== null ? `${label}, ${count}` : label}
                onClick={() => setTypeFilter(t)}
              >
                {t === 'Warning' && (count ?? 0) > 0 && typeFilter !== 'Warning' && (
                  <span className="stat-dot warning" aria-hidden="true" />
                )}
                <span>{label}</span>
                {count !== null && (
                  <span className="seg-count" aria-hidden="true">
                    {count}
                  </span>
                )}
              </button>
            );
          })}
        </div>
      </div>

      <RequestStateBanner
        state={state}
        resourceLabel="Events"
        scopeText={scopeLabel(scope)}
        error={error}
        onRetry={() => void load()}
      />

      {allowsNumericCount(state) && (
        <DataTable
          caption="Kubernetes Events"
          rows={filtered}
          columns={columns}
          getRowId={(e) => e.uid}
          selectedRowId={selectedId}
          onSelectRow={(e) => setSelectedId((prev) => (prev === e.uid ? null : e.uid))}
          defaultSort={{ colId: 'lastSeen', dir: 'descending' }}
          rowHeight={density === 'compact' ? 34 : 40}
          tableLayout="fixed"
          emptyContent={
            <EmptyList
              items="events"
              scope={scopeLabel(scope)}
              total={events.length}
              onClearFilters={() => {
                setSearch('');
                setTypeFilter('all');
              }}
            />
          }
        />
      )}

      {selectedEvent && (
        <section className="card" aria-label="Selected event details" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
              <HealthBadge
                health={selectedEvent.eventType === 'Warning' ? 'warning' : 'info'}
                label={selectedEvent.eventType}
              />
              <strong className="mono">{selectedEvent.reason}</strong>
              <span className="mono cell-secondary" style={{ fontSize: '0.8rem' }}>
                {selectedEvent.involvedKind}/{selectedEvent.involvedName}
                {selectedEvent.involvedNamespace ? ` (${selectedEvent.involvedNamespace})` : ''}
              </span>
              <span className="tabular cell-secondary" style={{ fontSize: '0.78rem' }}>
                x{selectedEvent.count} · {formatUtcTimestamp(selectedEvent.lastSeen ?? selectedEvent.firstSeen)}
              </span>
            </div>
            <button
              type="button"
              className="dialog-close-btn"
              aria-label="Close event details"
              onClick={() => setSelectedId(null)}
            >
              <X size={15} aria-hidden="true" />
            </button>
          </div>
          <pre className="code-box wrap" style={{ margin: 0, maxHeight: 140 }}>
            {selectedEvent.message}
          </pre>
        </section>
      )}
    </>
  );
}
