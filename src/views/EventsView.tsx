import { useEffect, useMemo, useRef, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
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
import { allowsNumericCount, scopeLabel } from '@/types/ipc';

interface EventsViewProps {
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

export function EventsView({ context, generation, scope, onFreshness }: EventsViewProps) {
  const [state, setState] = useState<RequestState>('idle');
  const [events, setEvents] = useState<EventSummary[]>([]);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [typeFilter, setTypeFilter] = useState<'all' | 'Warning' | 'Normal'>('all');
  const [search, setSearch] = useState('');
  const [selectedId, setSelectedId] = useState<string | null>(null);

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

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return events.filter((e) => {
      if (typeFilter !== 'all' && e.eventType !== typeFilter) return false;
      if (!q) return true;
      return `${e.reason} ${e.involvedKind} ${e.involvedName} ${e.message}`.toLowerCase().includes(q);
    });
  }, [events, typeFilter, search]);

  const columns: ColumnDef<EventSummary>[] = [
    {
      id: 'type',
      header: 'Type',
      sortable: true,
      sortValue: (e) => e.eventType,
      render: (e) => (
        <HealthBadge health={e.eventType === 'Warning' ? 'warning' : 'info'} label={e.eventType} />
      ),
    },
    {
      id: 'reason',
      header: 'Reason',
      sortable: true,
      sortValue: (e) => e.reason,
      render: (e) => <strong className="mono">{e.reason}</strong>,
    },
    {
      id: 'object',
      header: 'Object',
      sortable: true,
      sortValue: (e) => `${e.involvedKind}/${e.involvedName}`,
      render: (e) => (
        <span className="mono">
          {e.involvedKind}/{e.involvedName}
        </span>
      ),
    },
    {
      id: 'namespace',
      header: 'Namespace',
      sortable: true,
      sortValue: (e) => e.involvedNamespace ?? '',
      render: (e) => <span className="mono">{e.involvedNamespace ?? '-'}</span>,
    },
    {
      id: 'count',
      header: 'Count',
      sortable: true,
      type: 'number',
      sortValue: (e) => e.count,
      render: (e) => <span className="tabular">{e.count}</span>,
    },
    {
      id: 'message',
      header: 'Message',
      render: (e) => <span title={e.message}>{e.message}</span>,
    },
  ];

  return (
    <>
      <div className="view-header">
        <div>
          <h1 className="view-title">
            Events{' '}
            <span className="tabular" style={{ color: 'var(--isakoso-ink-muted)', fontWeight: 500 }}>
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
          type="search"
          className="input"
          style={{ minWidth: 260 }}
          aria-label="Filter events"
          placeholder="Filter by reason, object, or message..."
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        {(['all', 'Warning', 'Normal'] as const).map((t) => (
          <button
            key={t}
            type="button"
            className={typeFilter === t ? 'btn btn-primary' : 'btn'}
            aria-pressed={typeFilter === t}
            onClick={() => setTypeFilter(t)}
          >
            {t === 'all' ? 'All' : t}
          </button>
        ))}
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
          onSelectRow={(e) => setSelectedId(e.uid)}
          emptyContent={
            <div className="empty-state">
              <h2>No events in {scopeLabel(scope)}</h2>
              <p>No Kubernetes events matched the active filter.</p>
            </div>
          }
        />
      )}
    </>
  );
}
