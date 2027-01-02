import { useEffect, useRef, useState } from 'react';
import {
  Activity,
  AlertTriangle,
  ArrowRight,
  Box,
  BrainCircuit,
  CheckCircle2,
  Layers,
  Server,
  ShieldAlert,
  Sparkles,
} from 'lucide-react';
import { getApi } from '@/api/client';
import { BrandMark } from '@/components/BrandMark';
import { GpuSummaryStrip } from '@/components/GpuSummaryStrip';
import { HealthBadge } from '@/components/StatusBadge';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import type {
  AppRoute,
  ContextInfo,
  Generation,
  HomeOverview,
  NamespaceScope,
  ResourceRef,
} from '@/types/ipc';
import { allowsNumericCount, formatOutcomeLabel, formatUtcTimestamp, incidentGapNote, scopeLabel } from '@/types/ipc';

interface HomeViewProps {
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  syncing: boolean;
  onNavigate: (route: AppRoute) => void;
  onSync: () => void;
  onEnableDemo: () => void;
  onSelectResource: (ref: ResourceRef) => void;
  /** Only if the AI can be used. */
  onCheckCluster?: () => void;
  onOverviewLoaded?: (overview: HomeOverview) => void;
  onFreshness: (
    contextId: string,
    state: HomeOverview['connectionState'],
    lastContactAt: string | null,
    error?: HomeOverview['error'],
  ) => void;
}

function HealthRing({
  incidentCount: count,
  effectiveState,
}: {
  incidentCount: number | null;
  effectiveState: HomeOverview['connectionState'];
}) {
  const radius = 34;
  const circumference = 2 * Math.PI * radius;
  const hasIncidents = count !== null && count > 0;
  const ratio = count === null ? 0 : count === 0 ? 1 : Math.min(1, Math.max(0.18, count / 10));
  const strokeDashoffset = circumference * (1 - ratio);
  const subLabel =
    count !== null
      ? hasIncidents
        ? 'Active'
        : 'Clear'
      : effectiveState === 'offline'
        ? 'Offline'
        : effectiveState === 'loading' || effectiveState === 'refreshing'
          ? 'Loading'
          : effectiveState === 'unauthorized'
            ? 'No Access'
            : 'Unavailable';

  return (
    <svg
      className="health-ring-svg"
      width="84"
      height="84"
      viewBox="0 0 84 84"
      aria-hidden="true"
    >
      <circle
        cx="42"
        cy="42"
        r={radius}
        fill="none"
        stroke="var(--wackops-border-subtle)"
        strokeWidth="7"
        strokeDasharray={count === null ? '4 4' : undefined}
      />
      {count !== null && (
        <circle
          cx="42"
          cy="42"
          r={radius}
          fill="none"
          stroke={hasIncidents ? 'var(--wackops-danger-icon)' : 'var(--wackops-healthy-icon)'}
          strokeWidth="7"
          strokeLinecap="round"
          strokeDasharray={circumference}
          strokeDashoffset={strokeDashoffset}
          transform="rotate(-90 42 42)"
        />
      )}
      <text
        x="42"
        y="40"
        textAnchor="middle"
        fill="var(--wackops-ink-primary)"
        fontSize="18"
        fontWeight="700"
      >
        {count === null ? '--' : count}
      </text>
      <text
        x="42"
        y="55"
        textAnchor="middle"
        fill="var(--wackops-ink-muted)"
        fontSize="9"
        fontWeight="600"
      >
        {subLabel}
      </text>
    </svg>
  );
}

export function HomeView({
  context,
  generation,
  scope,
  syncing,
  onNavigate,
  onSync,
  onEnableDemo,
  onSelectResource,
  onCheckCluster,
  onOverviewLoaded,
  onFreshness,
}: HomeViewProps) {
  const [overview, setOverview] = useState<HomeOverview | null>(null);
  const [loading, setLoading] = useState(false);

  const seqRef = useRef(0);
  const prevQueryKeyRef = useRef<string | null>(null);

  const load = async () => {
    if (!context) {
      setOverview(null);
      setLoading(false);
      return;
    }
    const targetCtxId = context.id;
    const queryKey = `${targetCtxId}|${scope.kind}|${scope.kind === 'single' ? scope.namespace : ''}`;
    const seq = ++seqRef.current;
    if (prevQueryKeyRef.current !== queryKey) {
      prevQueryKeyRef.current = queryKey;
      setOverview(null);
    }
    setLoading(true);
    try {
      const data = await getApi().getHomeOverview(targetCtxId, generation, scope);
      if (seq !== seqRef.current || data.contextId !== targetCtxId) return;
      setOverview(data);
      onOverviewLoaded?.(data);
      onFreshness(targetCtxId, data.connectionState, data.lastContactAt, data.error ?? null);
    } catch (err) {
      if (seq !== seqRef.current) return;
      setOverview(null);
      onFreshness(targetCtxId, 'error', null, {
        code: 'OVERVIEW_ERROR',
        message: String(err),
        httpStatus: null,
        retryable: true,
        nextStep: 'Retry cluster sync.',
        correlationId: 'local',
      });
    } finally {
      if (seq === seqRef.current) {
        setLoading(false);
      }
    }
  };

  useEffect(() => {
    void load();
    return () => {
      seqRef.current += 1;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [context?.id, generation, scope.kind, scope.kind === 'single' ? scope.namespace : '']);

  if (!context) {
    return (
      <div className="main-scroll home-view">
        <div className="view-header">
          <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
            <BrandMark size={38} variant="tile" />
            <div>
              <h1 className="view-title">WackOps - Kubernetes &amp; AI Operations</h1>
              <p className="view-scope-subtitle">Select a Kubernetes context to begin observing your cluster.</p>
            </div>
          </div>
        </div>
        <div className="empty-state">
          <h2>No active cluster context</h2>
          <p>
            WackOps reads contexts from <code className="mono">KUBECONFIG</code> or{' '}
            <code className="mono">~/.kube/config</code> directly via its native Rust Kubernetes client
            without requiring <code className="mono">kubectl</code>.
          </p>
          <p>
            You can add a kubeconfig path in Settings, or explicitly launch the local Demo Sandbox
            (clearly labeled fixture data) to evaluate multi-context isolation, RBAC, and guarded changes.
          </p>
          <div className="toolbar-row" style={{ marginTop: 6 }}>
            <button type="button" className="btn btn-action" onClick={onEnableDemo}>
              <Sparkles size={15} aria-hidden="true" />
              Launch Demo Sandbox (opt-in)
            </button>
            <button type="button" className="btn" onClick={() => onNavigate('settings')}>
              Configure kubeconfig in Settings
            </button>
          </div>
        </div>
      </div>
    );
  }

  const scopedOverview = overview && overview.contextId === context.id ? overview : null;
  const busy = syncing || loading;
  const effectiveState =
    context.connectionState === 'offline'
      ? 'offline'
      : busy && !scopedOverview
        ? 'loading'
        : scopedOverview?.connectionState ?? context.connectionState;
  const effectiveLastContact = context.lastContactAt ?? scopedOverview?.lastContactAt ?? null;
  const effectiveError = scopedOverview?.error ?? context.lastError ?? null;
  const isOffline = effectiveState === 'offline';

  const canRead = (state: HomeOverview['podsState'] | undefined) =>
    Boolean(scopedOverview && !isOffline && state && allowsNumericCount(state));

  const fmtCount = (state: HomeOverview['podsState'] | undefined, val: number | null | undefined) =>
    canRead(state) && val !== null && val !== undefined ? String(val) : '--';

  const podsReadable = canRead(scopedOverview?.podsState);
  const podsTotal = podsReadable ? scopedOverview?.podsTotal ?? 0 : 0;
  const podsRunning = podsReadable ? scopedOverview?.podsRunning ?? 0 : 0;
  const podsSucceeded = podsReadable ? scopedOverview?.podsSucceeded ?? 0 : 0;
  const podsPending = podsReadable ? scopedOverview?.podsPending ?? 0 : 0;
  const podsFailing = podsReadable ? scopedOverview?.podsFailing ?? 0 : 0;

  const workloadsReadable = canRead(scopedOverview?.workloadsState);
  const primaryWorkloadsTotal = workloadsReadable
    ? (scopedOverview?.primaryWorkloadsTotal ?? scopedOverview?.workloadsTotal ?? 0)
    : 0;
  const deployTotal = workloadsReadable ? scopedOverview?.workloadsTotal ?? 0 : 0;
  const stsTotal = workloadsReadable ? scopedOverview?.statefulsetsTotal ?? 0 : 0;
  const dsTotal = workloadsReadable ? scopedOverview?.daemonsetsTotal ?? 0 : 0;
  const cjTotal = workloadsReadable ? scopedOverview?.cronjobsTotal ?? 0 : 0;
  const workloadsDegraded = workloadsReadable
    ? (scopedOverview?.workloadsDegraded ?? 0) +
      (scopedOverview?.statefulsetsDegraded ?? 0) +
      (scopedOverview?.daemonsetsDegraded ?? 0)
    : 0;
  const workloadsUnread = workloadsReadable ? scopedOverview?.workloadsUnread ?? [] : [];
  const healthKnown = workloadsReadable && workloadsUnread.every((kind) => kind === 'CronJobs');
  const workloadsHealthy = Math.max(0, primaryWorkloadsTotal - workloadsDegraded);

  const nodesReadable = canRead(scopedOverview?.nodesState);
  const nodesTotal = nodesReadable ? scopedOverview?.nodesTotal ?? 0 : 0;
  const nodesReady = nodesReadable ? scopedOverview?.nodesReady ?? 0 : 0;
  const nodesNotReady = Math.max(0, nodesTotal - nodesReady);

  const contacted = Boolean(scopedOverview && !isOffline);
  const eventsReadable = canRead(scopedOverview?.eventsState);
  // If something could not be read, finding no incident does not mean that there is none.
  const incidentsUnread = scopedOverview?.incidentsUnread ?? [];
  const foundIncidents = podsReadable ? scopedOverview?.incidentCount ?? null : null;
  const incidentCount = incidentsUnread.length === 0 || foundIncidents ? foundIncidents : null;
  const topIncidents = podsReadable ? scopedOverview?.topIncidents ?? [] : [];
  const topHygieneRules = podsReadable ? scopedOverview?.topHygieneRules ?? [] : [];

  return (
    <div className="main-scroll home-view">
      <div className="view-header">
        <div>
          <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
            <h1 className="view-title">Cluster Overview</h1>
            {context.isDemo && <span className="status-pill warning">Demo Sandbox Fixture</span>}
          </div>
          <p className="view-scope-subtitle">
            Context: <strong className="mono">{context.name}</strong> · Scope:{' '}
            <strong>{scopeLabel(scope)}</strong> · Kubernetes:{' '}
            <span className="mono">
              {!isOffline ? scopedOverview?.kubernetesVersion ?? context.kubernetesVersion ?? 'Unknown' : 'Unavailable'}
            </span>
          </p>
        </div>
        {onCheckCluster && contacted && (
          <div className="toolbar-row">
            <button type="button" className="btn btn-ai" onClick={onCheckCluster}>
              <BrainCircuit size={14} aria-hidden="true" />
              {scope.kind === 'single' ? 'Check Namespace' : 'Check Cluster'}
            </button>
          </div>
        )}
      </div>

      <RequestStateBanner
        state={effectiveState}
        resourceLabel="cluster overview"
        scopeText={`${context.name} (${scopeLabel(scope)})`}
        error={effectiveError}
        lastSuccessAt={effectiveLastContact}
        onRetry={onSync}
        onOpenDiagnostics={() => onNavigate('diagnostics')}
        onOpenRbac={() => onNavigate('rbac')}
      />

      {/* Tier 1: Executive SRE KPI Band */}
      <div className="home-kpi-grid">
        {/* 1. Incident & Advisory Summary (Donut exclusively tracks Active Incidents) */}
        <button
          type="button"
          className="card kpi-card-btn"
          onClick={() => onNavigate('incidents')}
        >
          <div className="kpi-label">
            <span>Incident Lens</span>
            <ShieldAlert size={15} aria-hidden="true" />
          </div>
          <div className="health-ring-layout">
            <HealthRing
              incidentCount={incidentCount}
              effectiveState={effectiveState}
            />
            <div className="health-ring-list tabular">
              <div className="health-ring-row">
                <span className="health-ring-label">
                  <span
                    className={`stat-dot ${
                      incidentCount === null ? 'info' : incidentCount > 0 ? 'danger' : 'healthy'
                    }`}
                    aria-hidden="true"
                  />
                  Active Incidents
                </span>
                <strong>{incidentCount ?? '--'}</strong>
              </div>
              <div
                style={{
                  borderTop: '1px solid var(--wackops-border-subtle)',
                  margin: '2px 0',
                }}
                aria-hidden="true"
              />
              <div className="health-ring-row">
                <span className="health-ring-label">Hygiene Checks</span>
                <strong style={{ color: 'var(--wackops-hygiene-text)' }}>
                  {fmtCount(scopedOverview?.podsState, scopedOverview?.hygieneCount)}
                </strong>
              </div>
              <div className="health-ring-row">
                <span className="health-ring-label">Warning Events</span>
                <strong>{eventsReadable ? scopedOverview?.warningEvents.length ?? 0 : '--'}</strong>
              </div>
            </div>
          </div>
        </button>

        {/* 2. Pods in Scope */}
        <button
          type="button"
          className="card kpi-card-btn"
          onClick={() => onNavigate('pods')}
        >
          <div className="kpi-label">
            <span>Pods</span>
            <Box size={15} aria-hidden="true" />
          </div>
          <div className="kpi-value-row">
            <span className="kpi-value">{fmtCount(scopedOverview?.podsState, scopedOverview?.podsTotal)}</span>
            {podsReadable && (
              <span className={`kpi-callout ${podsFailing > 0 ? 'danger' : 'healthy'}`}>
                {podsFailing > 0 ? `${podsFailing} Failing` : 'Healthy'}
              </span>
            )}
          </div>
          <div className="health-bar" aria-hidden="true">
            {podsReadable && podsTotal > 0 && (
              <>
                {podsRunning > 0 && (
                  <div className="health-seg healthy" style={{ flex: podsRunning }} />
                )}
                {podsSucceeded > 0 && (
                  <div className="health-seg info" style={{ flex: podsSucceeded }} />
                )}
                {podsPending > 0 && (
                  <div className="health-seg warning" style={{ flex: podsPending }} />
                )}
                {podsFailing > 0 && (
                  <div className="health-seg danger" style={{ flex: podsFailing }} />
                )}
              </>
            )}
          </div>
          <div className="kpi-stat-list">
            <span className="kpi-stat-token">
              <span className="stat-dot healthy" aria-hidden="true" />
              Running: {fmtCount(scopedOverview?.podsState, scopedOverview?.podsRunning)}
            </span>
            {podsReadable && podsSucceeded > 0 && (
              <span className="kpi-stat-token">
                <span className="stat-dot info" aria-hidden="true" />
                Succeeded: {podsSucceeded}
              </span>
            )}
            <span className="kpi-stat-token">
              <span className="stat-dot danger" aria-hidden="true" />
              Failing: {fmtCount(scopedOverview?.podsState, scopedOverview?.podsFailing)}
            </span>
            <span className="kpi-stat-token">
              <span className="stat-dot warning" aria-hidden="true" />
              Pending: {fmtCount(scopedOverview?.podsState, scopedOverview?.podsPending)}
            </span>
          </div>
        </button>

        {/* 3. Workloads (Matches Sidebar Workloads badge truthfully) */}
        <button
          type="button"
          className="card kpi-card-btn"
          onClick={() => onNavigate('workloads')}
        >
          <div className="kpi-label">
            <span>Workloads</span>
            <Layers size={15} aria-hidden="true" />
          </div>
          <div className="kpi-value-row">
            <span className="kpi-value">
              {workloadsReadable ? String(primaryWorkloadsTotal) : '--'}
            </span>
            {workloadsDegraded > 0 ? (
              <span className="kpi-callout warning">{workloadsDegraded} Degraded</span>
            ) : (
              healthKnown && (
                <span className="kpi-callout healthy">None Degraded</span>
              )
            )}
          </div>
          <div className="health-bar" aria-hidden="true">
            {workloadsReadable && primaryWorkloadsTotal > 0 && (
              <>
                {workloadsHealthy > 0 && (
                  <div
                    className={`health-seg ${healthKnown ? 'healthy' : 'info'}`}
                    style={{ flex: workloadsHealthy }}
                  />
                )}
                {workloadsDegraded > 0 && (
                  <div className="health-seg warning" style={{ flex: workloadsDegraded }} />
                )}
              </>
            )}
          </div>
          <div className="kpi-stat-list">
            <span className="kpi-stat-token">
              <span className="stat-dot healthy" aria-hidden="true" />
              Deploy: {workloadsReadable ? deployTotal : '--'}
            </span>
            {workloadsReadable && stsTotal > 0 && (
              <span className="kpi-stat-token">STS: {stsTotal}</span>
            )}
            {workloadsReadable && dsTotal > 0 && (
              <span className="kpi-stat-token">DS: {dsTotal}</span>
            )}
            {workloadsReadable && cjTotal > 0 && (
              <span className="kpi-stat-token">CJ: {cjTotal}</span>
            )}
            {workloadsUnread.length > 0 && (
              <span className="kpi-stat-token">Could not read: {workloadsUnread.join(', ')}</span>
            )}
          </div>
        </button>

        {/* 4. Cluster Nodes */}
        <button
          type="button"
          className="card kpi-card-btn"
          onClick={() => onNavigate('nodes')}
        >
          <div className="kpi-label">
            <span>Cluster Nodes</span>
            <Server size={15} aria-hidden="true" />
          </div>
          <div className="kpi-value-row">
            <span className="kpi-value">
              {nodesReadable
                ? `${fmtCount(scopedOverview?.nodesState, scopedOverview?.nodesReady)} / ${fmtCount(scopedOverview?.nodesState, scopedOverview?.nodesTotal)}`
                : '--'}
            </span>
            {nodesReadable && (
              <span className={`kpi-callout ${nodesNotReady > 0 ? 'danger' : 'healthy'}`}>
                {nodesNotReady > 0 ? `${nodesNotReady} Not Ready` : 'Ready'}
              </span>
            )}
          </div>
          <div className="health-bar" aria-hidden="true">
            {nodesReadable && nodesTotal > 0 && (
              <>
                {nodesReady > 0 && (
                  <div className="health-seg healthy" style={{ flex: nodesReady }} />
                )}
                {nodesNotReady > 0 && (
                  <div className="health-seg danger" style={{ flex: nodesNotReady }} />
                )}
              </>
            )}
          </div>
          <div className="kpi-sub">
            Ready / Total ·{' '}
            <span className="mono">
              {!isOffline ? scopedOverview?.kubernetesVersion ?? context.kubernetesVersion ?? 'Unknown' : 'Unavailable'}
            </span>
          </div>
        </button>
      </div>

      {scopedOverview?.gpus && !isOffline && (
        <GpuSummaryStrip summary={scopedOverview.gpus} scope={scope} onOpen={() => onNavigate('gpu')} />
      )}

      {/* Tier 2: Actionable Triage Split */}
      <div className="home-lower-grid">
        {/* Left: Top Active Incidents + Top Hygiene Rules when clear */}
        <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
          <div className="home-card-head">
            <h2 style={{ margin: 0, fontSize: '0.96rem', display: 'flex', alignItems: 'center', gap: 6 }}>
              <ShieldAlert size={15} aria-hidden="true" />
              Top Active Incidents
            </h2>
            <button type="button" className="card-link-btn" onClick={() => onNavigate('incidents')}>
              Open Incident Lens
              <ArrowRight size={13} aria-hidden="true" />
            </button>
          </div>
          {podsReadable && incidentsUnread.length > 0 && (
            <p style={{ margin: 0, color: 'var(--wackops-ink-muted)', fontSize: '0.83rem' }}>
              {topIncidents.length === 0 && 'No incidents found in what could be read. '}
              {incidentGapNote(incidentsUnread)}
            </p>
          )}
          {!podsReadable ? (
            <p style={{ margin: 0, color: 'var(--wackops-ink-muted)', fontSize: '0.83rem' }}>
              {contacted
                ? 'Incident findings unavailable because Pods could not be read.'
                : 'Incident findings unavailable until cluster contact succeeds.'}
            </p>
          ) : topIncidents.length === 0 ? (
            <>
              {incidentsUnread.length === 0 && (
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 8,
                    padding: '10px 12px',
                    borderRadius: 8,
                    background: 'var(--wackops-healthy-bg)',
                    color: 'var(--wackops-healthy-text)',
                    fontSize: '0.83rem',
                    fontWeight: 500,
                  }}
                >
                  <CheckCircle2 size={15} aria-hidden="true" style={{ flexShrink: 0 }} />
                  <span>No active runtime incidents detected in {scopeLabel(scope)}.</span>
                </div>
              )}

              {topHygieneRules.length > 0 && (
                <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                  <div
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      fontSize: '0.78rem',
                      fontWeight: 600,
                      color: 'var(--wackops-ink-muted)',
                      textTransform: 'uppercase',
                      letterSpacing: '0.04em',
                    }}
                  >
                    <span>Top Advisory Hygiene Rules</span>
                    <span className="tabular">{scopedOverview?.hygieneCount ?? 0} total checks</span>
                  </div>
                  {topHygieneRules.map((rule) => (
                    <button
                      key={rule.ruleKey}
                      type="button"
                      className="incident-row"
                      onClick={() => onNavigate('incidents')}
                    >
                      <div className="incident-row-main">
                        <div className="incident-row-title">
                          <span className="stat-dot hygiene" aria-hidden="true" />
                          <span className="incident-row-name">
                            <span>{rule.title}</span>{' '}
                            <span className="status-pill hygiene tabular" style={{ fontSize: '0.7rem', padding: '1px 7px' }}>
                              {rule.count} {rule.count === 1 ? 'item' : 'items'}
                            </span>
                          </span>
                        </div>
                        <div className="incident-row-summary">
                          Advisory check · click to inspect affected containers in Incident Lens
                        </div>
                      </div>
                      <ArrowRight size={14} aria-hidden="true" style={{ flexShrink: 0, color: 'var(--wackops-ink-muted)' }} />
                    </button>
                  ))}
                </div>
              )}
            </>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
              {topIncidents.map((inc) => (
                <button
                  key={inc.id}
                  type="button"
                  className="incident-row"
                  onClick={() => onSelectResource(inc.target)}
                >
                  <div className="incident-row-main">
                    <div className="incident-row-title">
                      <span
                        className={`stat-dot ${inc.severity === 'critical' ? 'danger' : 'warning'}`}
                        aria-hidden="true"
                      />
                      <span className="incident-row-name">
                        <span>{inc.title}</span>{' '}
                        {inc.target.namespace && (
                          <span className="status-pill stale mono" style={{ fontSize: '0.7rem', padding: '1px 6px' }}>
                            {inc.target.namespace}
                          </span>
                        )}
                      </span>
                    </div>
                    <div className="incident-row-summary">{inc.summary}</div>
                  </div>
                  <ArrowRight size={14} aria-hidden="true" style={{ flexShrink: 0, color: 'var(--wackops-ink-muted)' }} />
                </button>
              ))}
            </div>
          )}
        </section>

        {/* Right: Stacked Warning Events + Session Activity */}
        <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
          <section className="card">
            <div className="home-card-head" style={{ marginBottom: 10 }}>
              <h2 style={{ margin: 0, fontSize: '0.96rem', display: 'flex', alignItems: 'center', gap: 6 }}>
                <AlertTriangle size={15} aria-hidden="true" />
                Recent Warning Events
              </h2>
              <button type="button" className="card-link-btn" onClick={() => onNavigate('events')}>
                View all
                <ArrowRight size={13} aria-hidden="true" />
              </button>
            </div>
            {!scopedOverview || isOffline || scopedOverview.warningEvents.length === 0 ? (
              eventsReadable ? (
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 8,
                    padding: '10px 12px',
                    borderRadius: 8,
                    background: 'var(--wackops-healthy-bg)',
                    color: 'var(--wackops-healthy-text)',
                    fontSize: '0.83rem',
                    fontWeight: 500,
                  }}
                >
                  <CheckCircle2 size={15} aria-hidden="true" style={{ flexShrink: 0 }} />
                  <span>No Warning events in {scopeLabel(scope)}.</span>
                </div>
              ) : (
                <p style={{ margin: 0, color: 'var(--wackops-ink-muted)', fontSize: '0.83rem' }}>
                  {contacted
                    ? 'Events could not be read, so there may be Warning events you cannot see.'
                    : 'Event data unavailable until cluster contact succeeds.'}
                </p>
              )
            ) : (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
                {scopedOverview.warningEvents.slice(0, 5).map((ev) => (
                  <div
                    key={ev.uid}
                    style={{
                      padding: '8px 10px',
                      borderRadius: 6,
                      background: 'var(--wackops-bg-sunken)',
                      fontSize: '0.8rem',
                    }}
                  >
                    <div style={{ display: 'flex', flexWrap: 'wrap', justifyContent: 'space-between', alignItems: 'center', gap: '4px 8px' }}>
                      <HealthBadge health="warning" label={ev.reason} />
                      <span className="mono" style={{ minWidth: 0, color: 'var(--wackops-ink-muted)', fontSize: '0.73rem' }}>
                        {ev.involvedKind}/{ev.involvedName} (x{ev.count})
                      </span>
                    </div>
                    <div style={{ marginTop: 4 }}>{ev.message}</div>
                  </div>
                ))}
              </div>
            )}
          </section>

          <section className="card" style={{ flex: 1 }}>
            <div className="home-card-head" style={{ marginBottom: 10 }}>
              <h2 style={{ margin: 0, fontSize: '0.96rem', display: 'flex', alignItems: 'center', gap: 6 }}>
                <Activity size={15} aria-hidden="true" />
                Recent Session Activity
              </h2>
              <button type="button" className="card-link-btn" onClick={() => onNavigate('activity')}>
                Open Activity
                <ArrowRight size={13} aria-hidden="true" />
              </button>
            </div>
            {!scopedOverview || scopedOverview.recentActivity.length === 0 ? (
              <p style={{ margin: 0, color: 'var(--wackops-ink-muted)', fontSize: '0.83rem' }}>
                No write operations recorded in this context yet. WackOps defaults to Read-Only mode.
              </p>
            ) : (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                {scopedOverview.recentActivity.slice(0, 5).map((act) => (
                  <div key={act.id} className="activity-row">
                    <div style={{ minWidth: 0 }}>
                      <strong className="mono" style={{ fontSize: '0.78rem' }}>
                        {act.action} {act.kind}/{act.name}
                      </strong>
                      <div style={{ color: 'var(--wackops-ink-muted)', fontSize: '0.74rem' }}>
                        {formatUtcTimestamp(act.timestamp)} · {act.summary}
                        {act.correlationId ? ` · Ref ${act.correlationId.slice(0, 8)}` : ''}
                      </div>
                    </div>
                    <HealthBadge
                      health={act.outcome === 'succeeded' ? 'healthy' : ['blocked', 'unknown', 'partial'].includes(act.outcome) ? 'warning' : 'danger'}
                      label={formatOutcomeLabel(act.outcome)}
                    />
                  </div>
                ))}
              </div>
            )}
          </section>
        </div>
      </div>
    </div>
  );
}
