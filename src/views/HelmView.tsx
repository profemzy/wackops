import { useEffect, useRef, useState } from 'react';
import { RefreshCw } from 'lucide-react';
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
import { allowsNumericCount, scopeLabel } from '@/types/ipc';

interface HelmViewProps {
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  onOpenRbac: () => void;
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

export function HelmView({ context, generation, scope, onOpenRbac, onFreshness }: HelmViewProps) {
  const [state, setState] = useState<RequestState>('idle');
  const [result, setResult] = useState<HelmListResult | null>(null);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [selected, setSelected] = useState<HelmReleaseSummary | null>(null);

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

  const columns: ColumnDef<HelmReleaseSummary>[] = [
    {
      id: 'name',
      header: 'Release',
      sortable: true,
      sortValue: (r) => r.name,
      render: (r) => <strong className="mono">{r.name}</strong>,
    },
    {
      id: 'namespace',
      header: 'Namespace',
      sortable: true,
      sortValue: (r) => r.namespace,
      render: (r) => <span className="mono">{r.namespace}</span>,
    },
    {
      id: 'status',
      header: 'Status',
      sortable: true,
      sortValue: (r) => r.status,
      render: (r) => (
        <HealthBadge
          health={r.status === 'deployed' ? 'healthy' : r.status === 'failed' ? 'danger' : 'warning'}
          label={r.status}
        />
      ),
    },
    {
      id: 'chart',
      header: 'Chart',
      sortable: true,
      sortValue: (r) => `${r.chartName}-${r.chartVersion}`,
      render: (r) => <span className="mono">{r.chartName}-{r.chartVersion}</span>,
    },
    {
      id: 'appVersion',
      header: 'App Version',
      render: (r) => <span className="mono">{r.appVersion}</span>,
    },
    {
      id: 'revision',
      header: 'Rev',
      sortable: true,
      type: 'number',
      sortValue: (r) => r.revision,
      render: (r) => <span className="tabular">{r.revision}</span>,
    },
  ];

  const releases = result?.releases ?? [];

  return (
    <>
      <div className="view-header">
        <div>
          <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
            <h1 className="view-title">
              Helm Releases{' '}
              <span className="tabular" style={{ color: 'var(--isakoso-ink-muted)', fontWeight: 500 }}>
                ({allowsNumericCount(state) ? releases.length : '--'})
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
          rows={releases}
          columns={columns}
          getRowId={(r) => `${r.namespace}/${r.name}`}
          selectedRowId={selected ? `${selected.namespace}/${selected.name}` : null}
          onSelectRow={setSelected}
          emptyContent={
            <div className="empty-state">
              <h2>No Helm v3 releases in {scopeLabel(scope)}</h2>
              <p>Verified against the API server: zero Secrets with label owner=helm exist in this scope.</p>
            </div>
          }
        />
      )}

      {selected && (
        <section className="card" style={{ maxHeight: 280, overflow: 'auto' }}>
          <h2 style={{ margin: '0 0 8px', fontSize: '0.94rem' }}>
            Release detail: <span className="mono">{selected.namespace}/{selected.name}</span> (rev {selected.revision})
          </h2>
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
