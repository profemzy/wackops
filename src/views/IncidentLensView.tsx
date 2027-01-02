import { useEffect, useMemo, useRef, useState } from 'react';
import { ArrowRight, BrainCircuit, ChevronDown, ChevronRight, Eye, RefreshCw, ShieldAlert, Sparkles } from 'lucide-react';
import { getApi } from '@/api/client';
import { HealthBadge } from '@/components/StatusBadge';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import { AiContextManifest } from '@/components/ai/AiContextManifest';
import { AiAnalysisCard } from '@/components/ai/AiAnalysisCard';
import { buildClusterCheck } from '@/components/ai/evidence';
import { AiConversation } from '@/components/ai/AiConversation';
import { useAiSession } from '@/components/ai/useAiSession';
import type {
  AiAvailability,
  AiCitation,
  ContextInfo,
  ErrorDetail,
  Generation,
  IncidentFinding,
  IncidentReport,
  MutationRequest,
  NamespaceScope,
  RequestState,
  ResourceRef,
} from '@/types/ipc';
import { allowsNumericCount, formatRelativeTime, incidentGapNote, scopeLabel } from '@/types/ipc';

interface IncidentLensViewProps {
  context: ContextInfo | null;
  generation: Generation;
  aiGeneration?: Generation;
  scope: NamespaceScope;
  selectedUid?: string | null;
  aiAvailability?: AiAvailability;
  /** Starts the check-up. */
  checkRequested?: boolean;
  onCheckHandled?: () => void;
  onSelectResource: (ref: ResourceRef) => void;
  onExplainIncident?: (finding: IncidentFinding) => void;
  onPreviewMutation?: (req: MutationRequest) => void;
  onOpenAiSettings?: () => void;
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

function hygieneRuleKey(f: IncidentFinding): string {
  if (f.id.includes(':no-mem-limit:') || /^Container .+ has no memory limit$/i.test(f.title)) {
    return 'Container missing memory limit';
  }
  if (f.id.includes(':mutable-tag:') || /^Mutable image tag on .+$/i.test(f.title)) {
    return 'Mutable container image tag';
  }
  if (f.id.includes(':no-cpu-req:') || /^Container .+ has no CPU request$/i.test(f.title)) {
    return 'Container missing CPU request';
  }
  const idx = f.title.indexOf(':');
  return idx > 0 ? f.title.slice(0, idx).trim() : f.title;
}

function hygieneItemTarget(f: IncidentFinding): string {
  const memMatch = /^Container (.+) has no memory limit$/i.exec(f.title);
  if (memMatch) return `${f.target.name}/${memMatch[1]}`;
  const tagMatch = /^Mutable image tag on (.+)$/i.exec(f.title);
  if (tagMatch) return `${f.target.name}/${tagMatch[1]}`;
  const cpuMatch = /^Container (.+) has no CPU request$/i.exec(f.title);
  if (cpuMatch) return `${f.target.name}/${cpuMatch[1]}`;
  const idx = f.title.indexOf(':');
  return idx > 0 ? f.title.slice(idx + 1).trim() : f.target.name;
}

export function IncidentLensView({
  context,
  generation,
  aiGeneration,
  scope,
  selectedUid = null,
  aiAvailability = 'unconfigured',
  checkRequested = false,
  onCheckHandled,
  onSelectResource,
  onExplainIncident,
  onPreviewMutation,
  onOpenAiSettings,
  onFreshness,
}: IncidentLensViewProps) {
  const aiReady = aiAvailability === 'ready';
  const effectiveAiGen = aiGeneration ?? generation;
  const aiSession = useAiSession(context?.id ?? null, effectiveAiGen, scopeLabel(scope));
  const [state, setState] = useState<RequestState>('idle');
  const [report, setReport] = useState<IncidentReport | null>(null);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [search, setSearch] = useState('');
  const [nsFilter, setNsFilter] = useState('all');
  const [categoryFilter, setCategoryFilter] = useState<'all' | 'incident' | 'past' | 'hygiene'>('all');
  /** `null` until the user opens or closes the earlier warnings. A new filter or search resets it. */
  const [pastShown, setPastShown] = useState<boolean | null>(null);
  const [collapsedRules, setCollapsedRules] = useState<Record<string, boolean>>({});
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
  const prevKeyRef = useRef<string | null>(null);
  const loadingRef = useRef<Promise<IncidentReport | null> | null>(null);
  const read = async (): Promise<IncidentReport | null> => {
    if (!context) {
      setReport(null);
      return null;
    }
    const targetCtxId = context.id;
    const key = `${targetCtxId}\n${scope.kind}\n${scopeLabel(scope)}`;
    const seq = ++seqRef.current;
    const isRefresh = prevKeyRef.current === key && report !== null;
    prevKeyRef.current = key;
    // The findings of another cluster or scope must not be shown as those of this one
    if (!isRefresh) setReport(null);
    setState(isRefresh ? 'refreshing' : 'loading');
    setError(null);
    try {
      const res = await getApi().getIncidents(targetCtxId, generation, scope);
      if (res.contextId !== targetCtxId) return null;
      if (seq === seqRef.current) {
        setState(res.state);
        setError(res.error);
        setReport(res.data);
        onFreshness?.(targetCtxId, res.state, res.lastSuccessAt, res.error);
      }
      // Findings of an earlier read would reach the AI as if they were true now
      return res.state === 'live' ? res.data : null;
    } catch (err) {
      if (seq === seqRef.current) {
        setReport(null);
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
      return null;
    }
  };
  const load = () => {
    const loading = read();
    loadingRef.current = loading;
    void loading.finally(() => {
      if (loadingRef.current === loading) loadingRef.current = null;
    });
    return loading;
  };
  // A retry must read with the current connection, not with that of the first try
  const loadRef = useRef(load);
  loadRef.current = load;

  useEffect(() => {
    void load();
    return () => {
      seqRef.current += 1;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [context?.id, generation, scope.kind, scope.kind === 'single' ? scope.namespace : '']);

  const shown = allowsNumericCount(state) && report !== null;
  const findings = useMemo(() => report?.findings ?? [], [report]);
  const unread = report?.unread ?? [];

  const availableNamespaces = useMemo(() => {
    const set = new Set<string>();
    for (const f of findings) {
      if (f.target.namespace) set.add(f.target.namespace);
    }
    return Array.from(set).sort();
  }, [findings]);

  const filteredFindings = useMemo(() => {
    const q = search.trim().toLowerCase();
    return findings.filter((f) => {
      if (nsFilter !== 'all' && (f.target.namespace ?? '') !== nsFilter) return false;
      if (!q) return true;
      return `${f.title} ${f.summary} ${f.guidance} ${f.target.name} ${f.target.namespace ?? ''}`
        .toLowerCase()
        .includes(q);
    });
  }, [findings, nsFilter, search]);

  const incidents = useMemo(
    () => filteredFindings.filter((f) => f.category === 'incident'),
    [filteredFindings],
  );
  const past = useMemo(() => filteredFindings.filter((f) => f.category === 'past'), [filteredFindings]);
  const hygiene = useMemo(
    () => filteredFindings.filter((f) => f.category === 'hygiene'),
    [filteredFindings],
  );

  const groupedHygiene = useMemo(() => {
    const map = new Map<string, { rule: string; guidance: string; items: IncidentFinding[] }>();
    for (const f of hygiene) {
      const rule = hygieneRuleKey(f);
      const entry = map.get(rule) ?? { rule, guidance: f.guidance, items: [] };
      entry.items.push(f);
      map.set(rule, entry);
    }
    return Array.from(map.values()).sort((a, b) => b.items.length - a.items.length || a.rule.localeCompare(b.rule));
  }, [hygiene]);

  const totalIncidents = findings.filter((f) => f.category === 'incident').length;
  const totalPast = findings.filter((f) => f.category === 'past').length;
  const pastOpen = pastShown ?? (categoryFilter === 'past' || search.trim() !== '');
  const totalHygiene = findings.filter((f) => f.category === 'hygiene').length;

  const gapNote = unread.length > 0 ? incidentGapNote(unread.map((u) => u.resource)) : null;
  const askAboutCluster = (question: string, followsUp = false) => {
    if (!context) return;
    void aiSession.prepare(
      (current) =>
        buildClusterCheck({
          contextId: context.id,
          generation: current,
          scope,
          readReport: () => loadingRef.current ?? loadRef.current(),
          question,
          taskKind: followsUp ? 'askQuestion' : 'checkCluster',
        }),
      { mode: followsUp ? 'followUp' : 'new' },
    );
  };
  const checkCluster = () =>
    askAboutCluster(
      `Check up ${scope.kind === 'single' ? `the namespace ${scope.namespace}` : 'the cluster'}: what is wrong, what is most urgent, and how do I fix it?`,
    );

  // Home asks for the check-up
  useEffect(() => {
    if (!checkRequested) return;
    onCheckHandled?.();
    if (aiReady) checkCluster();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [checkRequested]);

  const toggleRule = (rule: string) => {
    setCollapsedRules((prev) => ({ ...prev, [rule]: !prev[rule] }));
  };

  return (
    <div className="main-scroll">
      <div className="view-header">
        <div>
          <h1 className="view-title">
            Incident Lens{' '}
            <span className="tabular" style={{ color: 'var(--wackops-ink-muted)', fontWeight: 500 }}>
              ({shown ? `${totalIncidents} active · ${totalHygiene} hygiene` : '--'})
            </span>
          </h1>
          <p className="view-scope-subtitle">
            Evidence-backed runtime issues separated from advisory hygiene checks in{' '}
            <strong>{scopeLabel(scope)}</strong>.
          </p>
        </div>
        <div className="toolbar-row">
          {aiReady && shown && context && (
            <button
              type="button"
              className="btn btn-ai"
              disabled={aiSession.state.preparing || aiSession.state.streaming}
              onClick={checkCluster}
            >
              <BrainCircuit size={14} aria-hidden="true" />
              {scope.kind === 'single' ? 'Check Namespace' : 'Check Cluster'}
            </button>
          )}
          <button type="button" className="btn" onClick={() => void load()} disabled={!context}>
            <RefreshCw size={14} aria-hidden="true" />
            Re-analyze
          </button>
        </div>
      </div>

      <div className="toolbar-row">
        <input
          ref={searchInputRef}
          type="search"
          className="input"
          style={{ minWidth: 240, flex: '0 1 320px' }}
          aria-label="Filter incident and hygiene findings"
          placeholder="Filter by pod, rule, or namespace (/ to filter)..."
          value={search}
          onChange={(e) => {
            setSearch(e.target.value);
            setPastShown(null);
          }}
        />
        {availableNamespaces.length > 1 && (
          <select
            className="select mono"
            aria-label="Filter findings by namespace"
            value={nsFilter}
            onChange={(e) => {
              setNsFilter(e.target.value);
              setPastShown(null);
            }}
          >
            <option value="all">All namespaces ({availableNamespaces.length})</option>
            {availableNamespaces.map((ns) => (
              <option key={ns} value={ns}>
                {ns}
              </option>
            ))}
          </select>
        )}
        <div className="segmented-group" role="group" aria-label="Finding category filter">
          {(
            [
              ['all', 'All', filteredFindings.length],
              ['incident', 'Active Incidents', incidents.length],
              ['past', 'Earlier', past.length],
              ['hygiene', 'Hygiene', hygiene.length],
            ] as const
          ).map(([key, label, count]) => (
            <button
              key={key}
              type="button"
              className="segmented-btn"
              aria-pressed={categoryFilter === key}
              aria-label={shown ? `${label}, ${count}` : label}
              onClick={() => {
                setCategoryFilter(key);
                setPastShown(null);
              }}
            >
              <span>{label}</span>
              <span className="seg-count" aria-hidden="true">
                {shown ? count : '--'}
              </span>
            </button>
          ))}
        </div>
      </div>

      <RequestStateBanner
        state={state}
        resourceLabel="Incident Lens"
        scopeText={scopeLabel(scope)}
        error={error}
        onRetry={() => void load()}
      />

      {shown && gapNote && (
        <div className="state-banner warning" role="status">
          <div style={{ minWidth: 0, overflowWrap: 'anywhere' }}>
            <div>{gapNote}</div>
            {unread.map((u) => (
              <div key={u.resource} style={{ marginTop: 4, fontSize: '0.76rem' }}>
                {u.resource}: {u.error.message}
              </div>
            ))}
          </div>
        </div>
      )}

      {aiReady && (
        <div className="ai-preparing">
          <span role="status">{aiSession.state.preparing && 'Reading what the answer needs...'}</span>
          {aiSession.state.preparing && (
            <button type="button" className="btn btn-quiet" onClick={() => void aiSession.cancelQuestion()}>
              Cancel
            </button>
          )}
        </div>
      )}

      {aiSession.state.gaps.length > 0 && (
        <div className="state-banner warning" role="status">
          <ul className="ai-gaps" aria-label="Missing from this question">
            {aiSession.state.gaps.map((gap) => (
              <li key={gap}>{gap}</li>
            ))}
          </ul>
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
            title={`Check-up (${scopeLabel(scope)})`}
            question={aiSession.state.turns.length > 0 ? aiSession.state.question : null}
            names={aiSession.names}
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
            isStaleGeneration={
              aiSession.state.startedGeneration !== null &&
              aiSession.state.startedGeneration !== effectiveAiGen
            }
            onStop={() => void aiSession.stopStream()}
            onRegenerate={() => void aiSession.regenerate()}
            onClear={() => void aiSession.clear()}
            onAsk={(question) => askAboutCluster(question, true)}
            onClickCitation={(cite: AiCitation) => {
              const logs = aiSession.lastRequest()?.attachments.find((a) => a.kind === 'podLogs');
              const [kind, name, namespace] =
                cite.kind === 'log' && logs
                  ? ['Pod', logs.podName, logs.namespace]
                  : [cite.resourceKind, cite.resourceName, cite.resourceNamespace];
              if (!kind || !name) return;
              const same = (a: string | null, b: string) => a?.toLowerCase() === b.toLowerCase();
              const targets = findings
                .map((f) => f.target)
                .filter((t) => same(t.kind, kind) && same(t.name, name) && (!namespace || same(t.namespace, namespace)));
              if (new Set(targets.map((t) => t.namespace)).size === 1) {
                onSelectResource(targets[0]!);
              } else if (targets.length > 1) {
                // The answer does not say which one it means, so show them all
                setNsFilter('all');
                setCategoryFilter('all');
                setSearch(name);
                searchInputRef.current?.focus();
              }
            }}
            onPreviewDraftMutation={
              onPreviewMutation
                ? (req) => {
                    const ctxId = req.contextId || context?.id || '';
                    if (!ctxId) return;
                    onPreviewMutation({
                      ...req,
                      contextId: ctxId,
                      target: {
                        ...req.target,
                        contextId: req.target.contextId || ctxId,
                      },
                    });
                  }
                : undefined
            }
            onOpenSettings={onOpenAiSettings}
          />
        )}

      {shown && (
        <>
          {(categoryFilter === 'all' || categoryFilter === 'incident') && (
            <section style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
              <h2 style={{ margin: 0, fontSize: '0.98rem', display: 'flex', alignItems: 'center', gap: 6 }}>
                <ShieldAlert size={16} aria-hidden="true" />
                Active Incidents ({incidents.length})
              </h2>
              {incidents.length === 0 ? (
                <div className="empty-state" style={{ padding: 18 }}>
                  <h3>
                    {totalIncidents > 0
                      ? 'No incidents match the filter'
                      : unread.length > 0
                      ? 'No incidents found in what could be read'
                      : 'No active runtime incidents detected'}
                  </h3>
                  {totalIncidents === 0 && unread.length === 0 && (
                    <p>
                      Zero CrashLoopBackOff, OOMKilled, NotReady nodes, degraded replicas, or lasting Warning events
                      match this scope.
                    </p>
                  )}
                </div>
              ) : (
                incidents.map((f) => {
                  const isActive = selectedUid === f.target.uid;
                  return (
                    <article
                      key={f.id}
                      className="card"
                      style={{
                        display: 'flex',
                        flexDirection: 'column',
                        gap: 8,
                        borderColor: isActive ? 'var(--wackops-brand-accent)' : undefined,
                        background: isActive ? 'var(--wackops-bg-selected)' : undefined,
                      }}
                    >
                      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'flex-start', gap: 8, flexWrap: 'wrap' }}>
                        <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                          <HealthBadge
                            health={f.severity === 'critical' ? 'danger' : 'warning'}
                            label={f.severity === 'critical' ? 'Critical' : 'Warning'}
                          />
                          <strong>{f.title}</strong>
                          {f.target.namespace && (
                            <span className="status-pill stale mono">{f.target.namespace}</span>
                          )}
                          <span className="tabular" style={{ fontSize: '0.75rem', color: 'var(--wackops-ink-muted)' }}>
                            x{f.occurrenceCount}
                          </span>
                        </div>
                        <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                          {aiReady && onExplainIncident && (
                            <button
                              type="button"
                              className="btn btn-ai"
                              aria-label={`Explain ${f.target.kind} ${f.target.name} with AI`}
                              onClick={() => onExplainIncident(f)}
                            >
                              <BrainCircuit size={13} aria-hidden="true" />
                              Explain
                            </button>
                          )}
                          <button
                            type="button"
                            className="btn"
                            aria-label={`Inspect ${f.target.kind} ${f.target.name}`}
                            onClick={() => onSelectResource(f.target)}
                          >
                            <Eye size={13} aria-hidden="true" />
                            Inspect {f.target.kind}/{f.target.name}
                          </button>
                        </div>
                      </div>
                      <p style={{ margin: 0, fontSize: '0.84rem' }}>{f.summary}</p>
                      <div className="code-box wrap" style={{ fontSize: '0.75rem' }}>
                        {f.evidence.map((e, i) => (
                          <div key={i}>
                            Evidence [{e.source} · {e.field}]: {e.message}
                          </div>
                        ))}
                      </div>
                      <div style={{ fontSize: '0.8rem', color: 'var(--wackops-ink-muted)' }}>
                        <strong>Next step:</strong> {f.guidance}
                      </div>
                    </article>
                  );
                })
              )}
            </section>
          )}

          {categoryFilter === 'past' && past.length === 0 && (
            <div className="empty-state" style={{ padding: 18 }}>
              <h3>{totalPast > 0 ? 'No earlier warnings match the filter' : 'No earlier warnings'}</h3>
            </div>
          )}

          {(categoryFilter === 'all' || categoryFilter === 'past') && past.length > 0 && (
            <section className="hygiene-group" style={{ flexShrink: 0 }} aria-label="Earlier warnings">
              <button
                type="button"
                className="hygiene-group-header"
                aria-expanded={pastOpen}
                onClick={() => setPastShown(!pastOpen)}
              >
                <div style={{ display: 'flex', flexDirection: 'column', gap: 4, minWidth: 0 }}>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                    {pastOpen ? (
                      <ChevronDown size={15} aria-hidden="true" />
                    ) : (
                      <ChevronRight size={15} aria-hidden="true" />
                    )}
                    <strong style={{ fontSize: '0.9rem' }}>Earlier warnings</strong>
                    <span className="status-pill stale tabular">{past.length}</span>
                  </div>
                  <span style={{ fontSize: '0.79rem', color: 'var(--wackops-ink-muted)', paddingLeft: 23 }}>
                    Nothing shows that these problems still last, so they do not count as incidents. Kubernetes keeps
                    events for about an hour.
                  </span>
                </div>
              </button>
              {pastOpen &&
                past.map((f) => (
                  <div key={f.id} className="hygiene-item-row">
                    <div style={{ minWidth: 0, flex: 1, overflowWrap: 'anywhere' }}>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                        <strong>{f.title}</strong>
                        {f.severity === 'critical' && <span className="status-pill stale">Was critical</span>}
                        {f.target.namespace && (
                          <span className="status-pill stale mono" style={{ fontSize: '0.71rem' }}>
                            {f.target.namespace}
                          </span>
                        )}
                        {f.lastSeen && (
                          <span className="tabular" style={{ color: 'var(--wackops-ink-muted)' }}>
                            {formatRelativeTime(f.lastSeen)} ago
                          </span>
                        )}
                      </div>
                      <div style={{ marginTop: 3, color: 'var(--wackops-ink-muted)' }}>{f.summary}</div>
                      <div style={{ marginTop: 3 }}>{f.guidance}</div>
                    </div>
                    {/* Without a version, the object was not found or not read */}
                    {f.target.resourceVersion && (
                      <button
                        type="button"
                        className="btn btn-quiet"
                        style={{ flexShrink: 0, padding: '3px 9px' }}
                        aria-label={`Inspect ${f.target.kind} ${f.target.name}`}
                        onClick={() => onSelectResource(f.target)}
                      >
                        <Eye size={13} aria-hidden="true" />
                        Inspect
                      </button>
                    )}
                  </div>
                ))}
            </section>
          )}

          {(categoryFilter === 'all' || categoryFilter === 'hygiene') && (
            <section style={{ display: 'flex', flexDirection: 'column', gap: 10, marginTop: 4 }}>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
                <h2 style={{ margin: 0, fontSize: '0.98rem', display: 'flex', alignItems: 'center', gap: 6 }}>
                  <Sparkles size={16} aria-hidden="true" style={{ color: 'var(--wackops-hygiene-icon)' }} />
                  Advisory Hygiene ({hygiene.length})
                </h2>
                <span style={{ fontSize: '0.78rem', color: 'var(--wackops-ink-muted)' }}>
                  Grouped by rule · never inflates active incident counts
                </span>
              </div>
              {groupedHygiene.length === 0 ? (
                <div className="card" style={{ fontSize: '0.83rem', color: 'var(--wackops-ink-muted)' }}>
                  No advisory hygiene findings match the active filter.
                </div>
              ) : (
                groupedHygiene.map((group) => {
                  const isCollapsed = Boolean(collapsedRules[group.rule]);
                  return (
                    <div key={group.rule} className="hygiene-group">
                      <button
                        type="button"
                        className="hygiene-group-header"
                        aria-expanded={!isCollapsed}
                        onClick={() => toggleRule(group.rule)}
                      >
                        <div style={{ display: 'flex', flexDirection: 'column', gap: 4, minWidth: 0 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                            {isCollapsed ? (
                              <ChevronRight size={15} aria-hidden="true" />
                            ) : (
                              <ChevronDown size={15} aria-hidden="true" />
                            )}
                            <HealthBadge health="hygiene" label="Hygiene" />
                            <strong style={{ fontSize: '0.9rem' }}>{group.rule}</strong>
                            <span className="status-pill stale tabular">
                              {group.items.length} {group.items.length === 1 ? 'finding' : 'findings'}
                            </span>
                          </div>
                          <span style={{ fontSize: '0.79rem', color: 'var(--wackops-ink-muted)', paddingLeft: 23 }}>
                            {group.guidance}
                          </span>
                        </div>
                      </button>

                      {!isCollapsed && (
                        <div>
                          {group.items.map((f) => {
                            const targetLabel = hygieneItemTarget(f);
                            const isActive = selectedUid === f.target.uid;
                            return (
                              <div
                                key={f.id}
                                className={`hygiene-item-row${isActive ? ' active' : ''}`}
                              >
                                <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0, flex: 1 }}>
                                  <span
                                    className="mono"
                                    style={{
                                      fontWeight: 600,
                                      overflow: 'hidden',
                                      textOverflow: 'ellipsis',
                                      whiteSpace: 'nowrap',
                                    }}
                                    title={targetLabel}
                                  >
                                    {targetLabel}
                                  </span>
                                  {f.target.namespace && (
                                    <span className="status-pill stale mono" style={{ flexShrink: 0, fontSize: '0.71rem' }}>
                                      {f.target.namespace}
                                    </span>
                                  )}
                                </div>
                                <button
                                  type="button"
                                  className="btn btn-quiet"
                                  style={{ flexShrink: 0, padding: '3px 9px' }}
                                  aria-label={`Inspect ${f.target.kind} ${targetLabel}`}
                                  onClick={() => onSelectResource(f.target)}
                                >
                                  <Eye size={13} aria-hidden="true" />
                                  Inspect
                                  <ArrowRight size={12} aria-hidden="true" />
                                </button>
                              </div>
                            );
                          })}
                        </div>
                      )}
                    </div>
                  );
                })
              )}
            </section>
          )}
        </>
      )}
    </div>
  );
}
