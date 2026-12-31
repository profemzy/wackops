import { useEffect, useMemo, useRef, useState } from 'react';
import { RefreshCw, X } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
import { HealthBadge } from '@/components/StatusBadge';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import type {
  ContextInfo,
  ErrorDetail,
  Generation,
  HelmListResult,
  HelmReleaseSummary,
  NamespaceScope,
  RequestState,
} from '@/types/ipc';
import {
  allowsNumericCount,
  formatOutcomeLabel,
  formatRelativeTime,
  formatUtcTimestamp,
  scopeLabel,
} from '@/types/ipc';

interface HelmViewProps {
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  density?: 'comfortable' | 'compact';
  onOpenRbac: () => void;
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

export function HelmView({
  context,
  generation,
  scope,
  density = 'comfortable',
  onOpenRbac,
  onFreshness,
}: HelmViewProps) {
  const [state, setState] = useState<RequestState>('idle');
  const [result, setResult] = useState<HelmListResult | null>(null);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [search, setSearch] = useState('');
  const [selected, setSelected] = useState<HelmReleaseSummary | null>(null);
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
      setResult(null);
      return;
    }
    const targetCtxId = context.id;
    const seq = ++seqRef.current;
    if (prevCtxRef.current !== targetCtxId) {
      prevCtxRef.current = targetCtxId;
      setResult(null);
      setSelected(null);
    }
    setState('loading');
    setError(null);
    try {
      const res = await getApi().listHelmReleases(targetCtxId, generation, scope);
      if (seq !== seqRef.current || res.contextId !== targetCtxId) return;
      setState(res.state);
      setError(res.error);
      setResult(res.data);
      setSelected(null);
      if (res.state !== 'unauthorized') {
        onFreshness?.(targetCtxId, res.state, res.lastSuccessAt, res.error);
      }
    } catch (err) {
      if (seq !== seqRef.current) return;
      setState('error');
      setError({
        code: 'HELM_ERROR',
        message: String(err),
        httpStatus: null,
        retryable: true,
        nextStep: 'Retry Helm release discovery.',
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

  const releases = useMemo(() => result?.releases ?? [], [result]);
  const filteredReleases = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return releases;
    return releases.filter((r) =>
      `${r.name} ${r.namespace} ${r.chartName} ${r.chartVersion} ${r.appVersion} ${r.status}`
        .toLowerCase()
        .includes(q),
    );
  }, [releases, search]);

  const columns: ColumnDef<HelmReleaseSummary>[] = [
    {
      id: 'name',
      header: 'Release',
      sortable: true,
      width: '19%',
      sortValue: (r) => r.name,
      render: (r) => (
        <strong className="mono" title={r.name}>
          {r.name}
        </strong>
      ),
    },
    {
      id: 'namespace',
      header: 'Namespace',
      sortable: true,
      width: '17%',
      sortValue: (r) => r.namespace,
      render: (r) => (
        <span className="mono cell-secondary" title={r.namespace}>
          {r.namespace}
        </span>
      ),
    },
    {
      id: 'status',
      header: 'Status',
      sortable: true,
      width: '12%',
      sortValue: (r) => r.status,
      render: (r) => (
        <HealthBadge
          health={r.status === 'deployed' ? 'healthy' : r.status === 'failed' ? 'danger' : 'warning'}
          label={formatOutcomeLabel(r.status)}
        />
      ),
    },
    {
      id: 'chart',
      header: 'Chart',
      sortable: true,
      width: '25%',
      sortValue: (r) => `${r.chartName}-${r.chartVersion}`,
      render: (r) => (
        <span className="mono" title={`${r.chartName}-${r.chartVersion}`}>
          {r.chartName}-{r.chartVersion}
        </span>
      ),
    },
    {
      id: 'appVersion',
      header: 'App Version',
      width: '10%',
      render: (r) => (
        <span className="mono cell-secondary" title={r.appVersion || undefined}>
          {r.appVersion || '-'}
        </span>
      ),
    },
    {
      id: 'revision',
      header: 'Rev',
      sortable: true,
      type: 'number',
      width: '7%',
      sortValue: (r) => r.revision,
      render: (r) => <span className="tabular">{r.revision}</span>,
    },
    {
      id: 'updated',
      header: 'Updated',
      sortable: true,
      type: 'number',
      width: '10%',
      sortValue: (r) => (r.updatedAt ? Date.parse(r.updatedAt) || 0 : 0),
      render: (r) => (
        <span className="tabular cell-secondary" title={r.updatedAt ? formatUtcTimestamp(r.updatedAt) : undefined}>
          {formatRelativeTime(r.updatedAt)}
        </span>
      ),
    },
  ];

  return (
    <>
      <div className="view-header">
        <div>
          <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
            <h1 className="view-title">
              Helm Releases{' '}
              <span className="tabular" style={{ color: 'var(--isakoso-ink-muted)', fontWeight: 500 }}>
                ({allowsNumericCount(state) ? filteredReleases.length : '--'})
              </span>
            </h1>
            <span className="status-pill info">{result?.modeLabel ?? 'View-only (Helm v3 Secrets)'}</span>
          </div>
          <p className="view-scope-subtitle">
            Decoded natively from Kubernetes <code className="mono">helm.sh/release.v1</code> Secrets in{' '}
            <strong>{scopeLabel(scope)}</strong> (no <code className="mono">helm</code> CLI required).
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
          aria-label="Filter Helm releases"
          placeholder="Filter releases by name, namespace, or chart (/ to filter)..."
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
      </div>

      <RequestStateBanner
        state={state}
        resourceLabel="Helm releases"
        scopeText={scopeLabel(scope)}
        error={error}
        onRetry={() => void load()}
        onOpenRbac={onOpenRbac}
      />

      {result && result.decodeWarnings.length > 0 && (
        <div className="state-banner warning" role="status">
          <span>
            Partial decode warning: {result.decodeWarnings.length} release secret(s) could not be decoded.
          </span>
        </div>
      )}

      {allowsNumericCount(state) && (
        <DataTable
          caption="Helm v3 Releases"
          rows={filteredReleases}
          columns={columns}
          getRowId={(r) => `${r.namespace}/${r.name}`}
          selectedRowId={selected ? `${selected.namespace}/${selected.name}` : null}
          onSelectRow={setSelected}
          defaultSort={{ colId: 'name', dir: 'ascending' }}
          rowHeight={density === 'compact' ? 34 : 40}
          tableLayout="fixed"
          emptyContent={
            <div className="empty-state">
              <h2>No Helm v3 releases in {scopeLabel(scope)}</h2>
              <p>
                {search.trim()
                  ? 'No Helm releases matched the active filter.'
                  : 'Verified against the API server: zero Secrets with label owner=helm exist in this scope.'}
              </p>
            </div>
          }
        />
      )}

      {selected && (
        <section className="card" style={{ maxHeight: 260, overflow: 'auto' }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 8 }}>
            <h2 style={{ margin: 0, fontSize: '0.94rem' }}>
              Release detail: <span className="mono">{selected.namespace}/{selected.name}</span> (rev {selected.revision})
            </h2>
            <button
              type="button"
              className="dialog-close-btn"
              aria-label="Close release detail"
              onClick={() => setSelected(null)}
            >
              <X size={15} aria-hidden="true" />
            </button>
          </div>
          {selected.notes && (
            <div style={{ marginBottom: 8 }}>
              <strong style={{ fontSize: '0.8rem' }}>Notes</strong>
              <pre className="code-box wrap" style={{ marginTop: 4 }}>{selected.notes}</pre>
            </div>
          )}
          {selected.valuesJson && (
            <div>
              <strong style={{ fontSize: '0.8rem' }}>Values (secrets redacted)</strong>
              <pre className="code-box wrap" style={{ marginTop: 4 }}>{selected.valuesJson}</pre>
            </div>
          )}
        </section>
      )}
    </>
  );
}
