import { useEffect, useMemo, useRef, useState } from 'react';
import { BrainCircuit, GitCompare, RefreshCw, X } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
import { EmptyList } from '@/components/EmptyList';
import { HealthBadge } from '@/components/StatusBadge';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import { AiContextManifest } from '@/components/ai/AiContextManifest';
import { AiAnalysisCard } from '@/components/ai/AiAnalysisCard';
import { AiConversation } from '@/components/ai/AiConversation';
import { useAiSession } from '@/components/ai/useAiSession';
import type {
  AiAvailability,
  ContextInfo,
  ErrorDetail,
  Generation,
  HelmListResult,
  HelmReleaseSummary,
  HelmRevisionDiff,
  NamespaceScope,
  RequestState,
} from '@/types/ipc';
import {
  allowsNumericCount,
  formatOutcomeLabel,
  formatRelativeTime,
  formatUtcTimestamp,
  scopeLabel,
  missingEvidence,
} from '@/types/ipc';

interface HelmViewProps {
  context: ContextInfo | null;
  generation: Generation;
  aiGeneration?: Generation;
  scope: NamespaceScope;
  density?: 'comfortable' | 'compact';
  aiAvailability?: AiAvailability;
  onOpenRbac: () => void;
  onOpenAiSettings?: () => void;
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
  aiGeneration,
  scope,
  density = 'comfortable',
  aiAvailability = 'unconfigured',
  onOpenRbac,
  onOpenAiSettings,
  onFreshness,
}: HelmViewProps) {
  const aiReady = aiAvailability === 'ready';
  const effectiveAiGen = aiGeneration ?? generation;
  const [state, setState] = useState<RequestState>('idle');
  const [result, setResult] = useState<HelmListResult | null>(null);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [search, setSearch] = useState('');
  const [selected, setSelected] = useState<HelmReleaseSummary | null>(null);
  const [revisions, setRevisions] = useState<HelmReleaseSummary[]>([]);
  const [fromRev, setFromRev] = useState<number | null>(null);
  const [toRev, setToRev] = useState<number | null>(null);
  const [revDiff, setRevDiff] = useState<HelmRevisionDiff | null>(null);
  const aiSession = useAiSession(
    context?.id ?? null,
    effectiveAiGen,
    `${selected?.namespace}/${selected?.name} ${selected?.revision} ${fromRev} ${toRev}`,
  );
  const { preparing, streaming, streamText, result: answer, manifest } = aiSession.state;
  const aiInUseRef = useRef(false);
  aiInUseRef.current = preparing || streaming || Boolean(streamText || answer || manifest);
  const [loadingDiff, setLoadingDiff] = useState(false);
  const searchInputRef = useRef<HTMLInputElement>(null);

  // Load revision history when a Helm release is selected
  useEffect(() => {
    setRevisions([]);
    setFromRev(null);
    setToRev(null);
    setRevDiff(null);
    if (!selected || !context) return;
    let cancelled = false;
    (async () => {
      try {
        const list = await getApi().listHelmRevisions(context.id, selected.namespace, selected.name);
        if (cancelled) return;
        setRevisions(list);
        if (list.length >= 2) {
          setToRev(list[0]!.revision);
          setFromRev(list[1]!.revision);
        } else if (list.length === 1) {
          setToRev(list[0]!.revision);
          setFromRev(list[0]!.revision);
        }
      } catch {
        if (!cancelled) setRevisions([]);
      }
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [context?.id, selected?.namespace, selected?.name, selected?.revision]);

  // Compute deterministic redacted revision diff when From/To revisions change
  useEffect(() => {
    if (!selected || !context || fromRev === null || toRev === null || fromRev === toRev) {
      setRevDiff(null);
      return;
    }
    let cancelled = false;
    setLoadingDiff(true);
    (async () => {
      try {
        const d = await getApi().diffHelmRevisions(
          context.id,
          selected.namespace,
          selected.name,
          fromRev,
          toRev,
        );
        if (!cancelled) setRevDiff(d);
      } catch {
        if (!cancelled) setRevDiff(null);
      } finally {
        if (!cancelled) setLoadingDiff(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [context, selected, fromRev, toRev]);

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
      setSelected((open) => {
        // A failed read does not say that the release is gone
        if (!open || !res.data) return open;
        const found = res.data.releases.find((r) => r.namespace === open.namespace && r.name === open.name);
        const isOutside = scope.kind === 'single' && scope.namespace !== open.namespace;
        // Keeps the AI answer, which belongs to the release and not to the namespace filter
        return found ?? (isOutside && aiInUseRef.current ? open : null);
      });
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
              <span className="tabular" style={{ color: 'var(--wackops-ink-muted)', fontWeight: 500 }}>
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
            <EmptyList
              items="Helm v3 releases"
              scope={scopeLabel(scope)}
              total={releases.length}
              onClearFilters={() => setSearch('')}
            >
              Verified against the API server: zero Secrets with label owner=helm exist in this scope.
            </EmptyList>
          }
        />
      )}

      {selected && (
        <section className="card" style={{ maxHeight: 380, overflow: 'auto', display: 'flex', flexDirection: 'column', gap: 10 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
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

          {revisions.length > 1 && (
            <div
              style={{
                padding: 10,
                borderRadius: 6,
                background: 'var(--wackops-bg-sunken)',
                display: 'flex',
                flexDirection: 'column',
                gap: 8,
              }}
            >
              <div className="toolbar-row" style={{ justifyContent: 'space-between' }}>
                <div className="toolbar-row">
                  <GitCompare size={14} aria-hidden="true" />
                  <strong style={{ fontSize: '0.8rem' }}>Revision Diff (Secrets redacted)</strong>
                  <label style={{ fontSize: '0.76rem' }}>
                    From
                    <select
                      className="select tabular"
                      style={{ marginLeft: 5 }}
                      value={fromRev ?? ''}
                      onChange={(e) => setFromRev(Number(e.target.value))}
                    >
                      {revisions.map((r) => (
                        <option key={r.revision} value={r.revision}>
                          rev {r.revision} ({r.chartVersion})
                        </option>
                      ))}
                    </select>
                  </label>
                  <label style={{ fontSize: '0.76rem' }}>
                    To
                    <select
                      className="select tabular"
                      style={{ marginLeft: 5 }}
                      value={toRev ?? ''}
                      onChange={(e) => setToRev(Number(e.target.value))}
                    >
                      {revisions.map((r) => (
                        <option key={r.revision} value={r.revision}>
                          rev {r.revision} ({r.chartVersion})
                        </option>
                      ))}
                    </select>
                  </label>
                </div>

                {aiReady && revDiff && context && (
                  <button
                    type="button"
                    className="btn btn-ai"
                    disabled={loadingDiff || aiSession.state.preparing || aiSession.state.streaming}
                    onClick={() =>
                      void aiSession.prepare({
                        contextId: context.id,
                        generation: effectiveAiGen,
                        taskKind: 'analyzeHelmDiff',
                        userPrompt: `Analyze upgrade risk for Helm release '${selected.name}' from revision ${revDiff.fromRevision} to ${revDiff.toRevision}. Highlight breaking changes, rollout risks, and rollback cautions.`,
                        attachments: [
                          {
                            kind: 'helmDiff',
                            namespace: selected.namespace,
                            releaseName: selected.name,
                            fromRevision: revDiff.fromRevision,
                            toRevision: revDiff.toRevision,
                            diff: revDiff,
                          },
                        ],
                      })
                    }
                  >
                    <BrainCircuit size={13} aria-hidden="true" />
                    Explain Upgrade Risk
                  </button>
                )}
              </div>

              {loadingDiff && (
                <div style={{ fontSize: '0.77rem', color: 'var(--wackops-ink-muted)' }}>
                  Computing redacted revision diff...
                </div>
              )}

              {revDiff && (
                <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                  <div style={{ fontSize: '0.76rem', color: 'var(--wackops-ink-muted)' }}>
                    Chart: <span className="mono">{revDiff.fromChartVersion} -&gt; {revDiff.toChartVersion}</span> · Values changes:{' '}
                    <strong className="tabular">{revDiff.valuesDiff.length}</strong> · Resource diffs:{' '}
                    <strong className="tabular">{revDiff.resourceDiffs.length}</strong>
                    {revDiff.secretsRedactedCount > 0
                      ? ` · ${revDiff.secretsRedactedCount} Secret manifest(s) redacted`
                      : ''}
                  </div>
                  {revDiff.valuesDiff.length > 0 && (
                    <div style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
                      {revDiff.valuesDiff.slice(0, 20).map((d, i) => (
                        <div key={i} className={`diff-line ${d.kind}`}>
                          {d.display}
                        </div>
                      ))}
                    </div>
                  )}
                  {revDiff.resourceDiffs.length > 0 && (
                    <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                      {revDiff.resourceDiffs.slice(0, 12).map((rd, idx) => (
                        <div key={idx} style={{ fontSize: '0.76rem' }}>
                          <span className="status-pill stale mono">{rd.changeType}</span>{' '}
                          <strong className="mono">
                            {rd.kind}/{rd.name}
                          </strong>{' '}
                          ({rd.diffLines.length} field change{rd.diffLines.length === 1 ? '' : 's'})
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              )}
            </div>
          )}

          {aiReady && <AiConversation turns={aiSession.state.turns} onStartOver={() => void aiSession.clear()} />}

          {aiReady &&
            aiSession.state.manifest &&
            !aiSession.state.manifestConsumed &&
            !aiSession.state.streaming &&
            !aiSession.state.result && (
              <AiContextManifest
                manifest={aiSession.state.manifest}
                preparing={aiSession.state.preparing}
                onToggleAttachment={(id, enabled) => void aiSession.toggleAttachment(id, enabled)}
                onToggleScrubPii={(enabled) => void aiSession.toggleScrubPii(enabled)}
                onRaiseLimit={(limit) => void aiSession.raiseLimit(limit)}
                onSend={() =>
                  aiSession.state.manifest && void aiSession.sendManifest(aiSession.state.manifest)
                }
                onCancel={() => void aiSession.cancelQuestion()}
              />
            )}

          {aiReady &&
            (aiSession.state.streaming ||
              aiSession.state.result ||
              aiSession.state.streamText ||
              aiSession.state.stopped ||
              aiSession.state.errorDetail) && (
              <AiAnalysisCard
                title={`Helm Upgrade Risk (${selected.name})`}
                question={aiSession.state.turns.length > 0 ? aiSession.state.question : null}
                names={aiSession.names}
                missing={missingEvidence(aiSession.state.manifest)}
                roomierLimit={aiSession.state.manifest?.roomierLimit}
                onRaiseLimit={(limit) => void aiSession.raiseLimit(limit)}
                modelLabel={aiSession.state.manifest?.model}
                endpointHost={aiSession.state.manifest?.endpointHost}
                streaming={aiSession.state.streaming}
                stopped={aiSession.state.stopped}
                streamText={aiSession.state.streamText}
                result={aiSession.state.result}
                errorState={aiSession.state.errorState}
                errorDetail={aiSession.state.errorDetail}
                usage={aiSession.state.usage}
                durationMs={aiSession.state.durationMs}
                answerEnd={aiSession.state.answerEnd}
                reviewFirst={aiSession.state.manifest?.egressPolicy === 'ask'}
                onStop={() => void aiSession.stopStream()}
                onRegenerate={() => void aiSession.regenerate()}
                onClear={() => void aiSession.clear()}
                onAsk={(question) => void aiSession.followUp(question)}
                onOpenSettings={onOpenAiSettings}
              />
            )}

          {selected.notes && (
            <div>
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
