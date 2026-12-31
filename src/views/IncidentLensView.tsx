import { useEffect, useRef, useState } from 'react';
import { AlertTriangle, Info, RefreshCw, ShieldAlert } from 'lucide-react';
import { getApi } from '@/api/client';
import { HealthBadge } from '@/components/StatusBadge';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import type {
  ContextInfo,
  ErrorDetail,
  Generation,
  IncidentFinding,
  NamespaceScope,
  RequestState,
  ResourceRef,
} from '@/types/ipc';
import { allowsNumericCount, scopeLabel } from '@/types/ipc';

interface IncidentLensViewProps {
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  onSelectResource: (ref: ResourceRef) => void;
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

export function IncidentLensView({
  context,
  generation,
  scope,
  onSelectResource,
  onFreshness,
}: IncidentLensViewProps) {
  const [state, setState] = useState<RequestState>('idle');
  const [findings, setFindings] = useState<IncidentFinding[]>([]);
  const [error, setError] = useState<ErrorDetail | null>(null);

  const seqRef = useRef(0);
  const prevCtxRef = useRef<string | null>(null);
  const load = async () => {
    if (!context) {
      setFindings([]);
      return;
    }
    const targetCtxId = context.id;
    const seq = ++seqRef.current;
    if (prevCtxRef.current !== targetCtxId) {
      prevCtxRef.current = targetCtxId;
      setFindings([]);
    }
    setState('loading');
    setError(null);
    try {
      const res = await getApi().getIncidents(targetCtxId, generation, scope);
      if (seq !== seqRef.current || res.contextId !== targetCtxId) return;
      setState(res.state);
      setError(res.error);
      setFindings(res.data ?? []);
      onFreshness?.(targetCtxId, res.state, res.lastSuccessAt, res.error);
    } catch (err) {
      if (seq !== seqRef.current) return;
      setState('error');
      setError({
        code: 'INCIDENTS_ERROR',
        message: String(err),
        httpStatus: null,
        retryable: true,
        nextStep: 'Retry incident analysis.',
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

  const incidents = findings.filter((f) => f.category === 'incident');
  const hygiene = findings.filter((f) => f.category === 'hygiene');

  return (
    <div className="main-scroll">
      <div className="view-header">
        <div>
          <h1 className="view-title">
            Incident Lens{' '}
            <span className="tabular" style={{ color: 'var(--isakoso-ink-muted)', fontWeight: 500 }}>
              ({allowsNumericCount(state) ? `${incidents.length} active · ${hygiene.length} hygiene` : '--'})
            </span>
          </h1>
          <p className="view-scope-subtitle">
            Evidence-backed runtime issues separated from advisory hygiene checks in{' '}
            <strong>{scopeLabel(scope)}</strong>.
          </p>
        </div>
        <button type="button" className="btn" onClick={() => void load()} disabled={!context}>
          <RefreshCw size={14} aria-hidden="true" />
          Re-analyze
        </button>
      </div>

      <RequestStateBanner
        state={state}
        resourceLabel="Incident Lens"
        scopeText={scopeLabel(scope)}
        error={error}
        onRetry={() => void load()}
      />

      {allowsNumericCount(state) && (
        <>
          <section style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            <h2 style={{ margin: 0, fontSize: '0.98rem', display: 'flex', alignItems: 'center', gap: 6 }}>
              <ShieldAlert size={16} aria-hidden="true" />
              Active Incidents ({incidents.length})
            </h2>
            {incidents.length === 0 ? (
              <div className="empty-state" style={{ padding: 18 }}>
                <h3>No active runtime incidents detected</h3>
                <p>Zero CrashLoopBackOff, OOMKilled, NotReady nodes, degraded replicas, or Warning events in this scope.</p>
              </div>
            ) : (
              incidents.map((f) => (
                <article key={f.id} className="card" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                  <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'flex-start', gap: 8, flexWrap: 'wrap' }}>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                      <HealthBadge
                        health={f.severity === 'critical' ? 'danger' : 'warning'}
                        label={f.severity.toUpperCase()}
                      />
                      <strong>{f.title}</strong>
                      <span className="tabular" style={{ fontSize: '0.75rem', color: 'var(--isakoso-ink-muted)' }}>
                        x{f.occurrenceCount}
                      </span>
                    </div>
                    <button
                      type="button"
                      className="btn"
                      onClick={() => onSelectResource(f.target)}
                    >
                      Inspect {f.target.kind}/{f.target.name}
                    </button>
                  </div>
                  <p style={{ margin: 0, fontSize: '0.84rem' }}>{f.summary}</p>
                  <div className="code-box wrap" style={{ fontSize: '0.75rem' }}>
                    {f.evidence.map((e, i) => (
                      <div key={i}>
                        Evidence [{e.source} · {e.field}]: {e.message}
                      </div>
                    ))}
                  </div>
                  <div style={{ fontSize: '0.8rem', color: 'var(--isakoso-ink-muted)' }}>
                    <strong>Next step:</strong> {f.guidance}
                  </div>
                </article>
              ))
            )}
          </section>

          <section style={{ display: 'flex', flexDirection: 'column', gap: 10, marginTop: 6 }}>
            <h2 style={{ margin: 0, fontSize: '0.98rem', display: 'flex', alignItems: 'center', gap: 6 }}>
              <Info size={16} aria-hidden="true" />
              Advisory Hygiene ({hygiene.length})
            </h2>
            <p style={{ margin: 0, fontSize: '0.8rem', color: 'var(--isakoso-ink-muted)' }}>
              Best-practice configuration checks. These never inflate active incident counts or Critical severity.
            </p>
            {hygiene.length === 0 ? (
              <div className="card" style={{ fontSize: '0.83rem', color: 'var(--isakoso-ink-muted)' }}>
                No advisory hygiene findings in this scope.
              </div>
            ) : (
              hygiene.map((f) => (
                <article key={f.id} className="card" style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                  <div>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                      <HealthBadge health="info" label="Advisory" />
                      <strong>{f.title}</strong>
                    </div>
                    <div style={{ fontSize: '0.8rem', color: 'var(--isakoso-ink-muted)', marginTop: 4 }}>
                      {f.summary} - {f.guidance}
                    </div>
                  </div>
                  <button type="button" className="btn btn-quiet" onClick={() => onSelectResource(f.target)}>
                    <AlertTriangle size={13} aria-hidden="true" />
                    Inspect
                  </button>
                </article>
              ))
            )}
          </section>
        </>
      )}
    </div>
  );
}
