import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Boxes, CircleDashed, Cpu, GitBranch, Hourglass, ListOrdered, MemoryStick, RefreshCw, Rocket } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
import { LiveGpus, LiveSwitch } from '@/components/GpuLiveData';
import { GpuNodeBody } from '@/components/GpuNodeBody';
import { StartTimeline } from '@/components/GpuStartTimeline';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import { HealthBadge } from '@/components/StatusBadge';
import { useGpuLive, type GpuLiveState } from '@/components/useGpuLive';
import {
  describeFree,
  describeNode,
  describePlace,
  describeQueue,
  describeQuota,
  describeScaler,
  describeWaiting,
  listRequests,
  partNoun,
  plural,
  sum,
} from '@/components/gpuText';
import type {
  AppRoute,
  ContextInfo,
  ErrorDetail,
  Generation,
  GpuNode,
  GpuOverview,
  GpuWorkload,
  NamespaceScope,
  RequestState,
  ResourceRef,
  WorkloadScaler,
} from '@/types/ipc';
import { allowsNumericCount, gitOpsDriftWarning, gitOpsOwnerName, scopeLabel } from '@/types/ipc';

interface GpuAiViewProps {
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  selectedUid?: string | null;
  onSelectResource: (ref: ResourceRef) => void;
  onNavigate: (route: AppRoute) => void;
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

const ROW_HEIGHT = 58;
const MAX_VISIBLE_ROWS = 10;
/** Table header and borders. */
const TABLE_FRAME_HEIGHT = 37;
const NODES_SHOWN_FIRST = 12;
const WAITING_SHOWN_FIRST = 5;

/** Why a number is missing. */
function missingReason(state: RequestState): string {
  if (state === 'loading' || state === 'idle') return 'Loading...';
  if (state === 'offline') return 'Offline';
  if (state === 'unauthorized') return 'No access';
  return 'Could not be read';
}

function needsAttention(node: GpuNode): boolean {
  return (
    !node.acceptsPods ||
    node.health !== 'healthy' ||
    node.slots.every((s) => s.capacity === 0) ||
    node.slots.some((s) => s.allocatable < s.capacity) ||
    node.pods.some((p) => !p.ready) ||
    node.platform.some((p) => p.health !== 'healthy')
  );
}

/** Hundreds of jobs can wait, and the rest of the page comes after them. */
function WaitingList<T>({
  label,
  noun,
  items,
  renderItem,
}: {
  label: string;
  noun: string;
  items: T[];
  renderItem: (item: T) => ReactNode;
}) {
  const [allShown, setAllShown] = useState(false);
  if (items.length === 0) return null;
  return (
    <>
      <ul className="gpu-waiting" aria-label={label}>
        {(allShown ? items : items.slice(0, WAITING_SHOWN_FIRST)).map(renderItem)}
      </ul>
      {items.length > WAITING_SHOWN_FIRST && (
        <button
          type="button"
          className="btn"
          style={{ alignSelf: 'flex-start' }}
          aria-expanded={allShown}
          onClick={() => setAllShown(!allShown)}
        >
          {allShown ? 'Show fewer' : `Show all ${items.length}`} {noun}
        </button>
      )}
    </>
  );
}

function NodeCard({
  node,
  live,
  onSelect,
}: {
  node: GpuNode;
  live: GpuLiveState;
  onSelect: (ref: ResourceRef) => void;
}) {
  return (
    <section className="card gpu-node" aria-label={`GPU node ${node.target.name}`}>
      <div className="gpu-node-head">
        <div className="gpu-node-title">
          <h3 className="gpu-node-model">{node.model ?? 'GPU model not reported'}</h3>
          <div className="gpu-node-facts">
            <button type="button" className="card-link-btn mono" onClick={() => onSelect(node.target)}>
              {node.target.name}
            </button>
            {describeNode(node).map((fact) => (
              <span key={fact}>{fact}</span>
            ))}
          </div>
        </div>
        <HealthBadge health={node.health} label={node.statusLabel} />
      </div>

      <GpuNodeBody node={node} onSelect={onSelect}>
        <LiveGpus node={node.target.name} live={live} />
      </GpuNodeBody>
    </section>
  );
}

/** Opens the ScaledObject, while a click on the rest of the row opens the workload. */
function Scaler({ scaler, onOpen }: { scaler: WorkloadScaler; onOpen: (ref: ResourceRef) => void }) {
  const { text, detail } = describeScaler(scaler);
  return (
    <button
      type="button"
      className={`gpu-cell-sub gpu-cell-link${scaler.state === 'notReady' ? ' danger' : ''}`}
      title={detail}
      onClick={(e) => {
        e.stopPropagation();
        onOpen(scaler.target);
      }}
    >
      {text}
    </button>
  );
}

const workloadColumns = (onOpen: (ref: ResourceRef) => void): ColumnDef<GpuWorkload>[] => [
  {
    id: 'name',
    header: 'Workload',
    sortable: true,
    width: '28%',
    sortValue: (w) => w.target.name,
    render: (w) => (
      <>
        <strong className="mono gpu-cell-main" title={w.target.name}>
          {w.target.name}
        </strong>
        <div className="gpu-cell-sub">
          {[w.target.kind, w.server, w.target.namespace].filter(Boolean).join(' · ')}
        </div>
        {w.gitopsOwner && (
          <div
            className="gpu-cell-sub gpu-cell-owner"
            title={`Managed by ${gitOpsOwnerName(w.gitopsOwner)}. ${gitOpsDriftWarning(w.gitopsOwner)}`}
          >
            <GitBranch size={11} aria-hidden="true" />
            <span className="visually-hidden">Managed by </span>
            {gitOpsOwnerName(w.gitopsOwner)}
          </div>
        )}
      </>
    ),
  },
  {
    id: 'status',
    header: 'Status',
    sortable: true,
    width: '19%',
    sortValue: (w) => w.statusLabel,
    render: (w) => (
      <>
        <HealthBadge health={w.health} label={w.statusLabel} />
        {w.loadFailure && (
          <div className="gpu-cell-sub wrap danger" title={w.loadFailure}>
            {w.loadFailure}
          </div>
        )}
      </>
    ),
  },
  {
    id: 'gpus',
    header: 'GPUs',
    type: 'number',
    width: '11%',
    render: (w) => <span className="tabular">{w.pods?.gpus ?? '--'}</span>,
  },
  {
    id: 'pods',
    header: 'Ready',
    width: '18%',
    render: (w) =>
      w.pods ? (
        <>
          <span className="tabular">{`${w.pods.ready} / ${w.pods.total}`}</span>
          <div className="gpu-cell-sub mono" title={w.pods.nodes.join(', ')}>
            {w.pods.nodes.length > 1 ? plural(w.pods.nodes.length, 'node') : w.pods.nodes[0]}
          </div>
          {w.scaler && <Scaler scaler={w.scaler} onOpen={onOpen} />}
        </>
      ) : (
        <>--{w.scaler && <Scaler scaler={w.scaler} onOpen={onOpen} />}</>
      ),
  },
  {
    id: 'start',
    header: 'Last start',
    width: '24%',
    render: (w) => {
      if (!w.pods) return '--';
      return w.pods.total > 0 ? <StartTimeline start={w.pods.start} /> : 'No Pods';
    },
  },
];

export function GpuAiView({
  context,
  generation,
  scope,
  selectedUid = null,
  onSelectResource,
  onNavigate,
  onFreshness,
}: GpuAiViewProps) {
  const [state, setState] = useState<RequestState>('idle');
  const [overview, setOverview] = useState<GpuOverview | null>(null);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [lastSuccessAt, setLastSuccessAt] = useState<string | null>(null);
  const [allNodesShown, setAllNodesShown] = useState(false);
  const columns = useMemo(() => workloadColumns(onSelectResource), [onSelectResource]);
  const seqRef = useRef(0);
  const prevQueryRef = useRef<string | null>(null);
  const { live, refresh: refreshLive, turn: turnLive } = useGpuLive(context?.id ?? null, generation);

  const shown = allowsNumericCount(state) ? overview : null;

  const load = async () => {
    if (!context) {
      setOverview(null);
      return;
    }
    const contextId = context.id;
    const seq = ++seqRef.current;
    const query = `${contextId}|${scope.kind === 'single' ? scope.namespace : scope.kind}`;
    const refreshing = prevQueryRef.current === query && shown !== null;
    if (!refreshing) {
      prevQueryRef.current = query;
      setOverview(null);
      setAllNodesShown(false);
    }
    setState(refreshing ? 'refreshing' : 'loading');
    setError(null);
    try {
      const res = await getApi().getGpuOverview(contextId, generation, scope);
      if (seq !== seqRef.current || res.contextId !== contextId) return;
      setState(res.state);
      setError(res.error);
      setOverview(res.data);
      setLastSuccessAt(res.lastSuccessAt);
      onFreshness?.(contextId, res.state, res.lastSuccessAt, res.error);
    } catch (err) {
      if (seq !== seqRef.current) return;
      setOverview(null);
      setState('error');
      setError({
        code: 'GPU_OVERVIEW_ERROR',
        message: String(err),
        httpStatus: null,
        retryable: true,
        nextStep: 'Retry.',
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

  const refreshAll = () => {
    void load();
    void refreshLive();
  };

  const totals = shown?.totals ?? null;
  const usageKnown = totals !== null && totals.requested !== null;
  const nodes = [...(shown?.nodes ?? [])].sort((a, b) => Number(needsAttention(b)) - Number(needsAttention(a)));
  const visibleNodes = allNodesShown ? nodes : nodes.slice(0, NODES_SHOWN_FIRST);
  const waiting = shown?.waiting ?? [];
  const queues = shown?.queues ?? [];
  const queued = shown?.queued ?? [];
  const workloads = shown?.workloads ?? [];
  const unread = shown?.unread ?? [];
  const idleHolders = nodes.flatMap((n) => n.pods).filter((p) => !p.ready);
  const idleGpus = sum(idleHolders.map((p) => p.gpus));
  const part = partNoun(nodes.flatMap((n) => n.slots.map((s) => s.unit)));
  const services = workloads.filter((w) => !['Pod', 'Deployment', 'StatefulSet'].includes(w.target.kind));
  const servicesReady = services.filter((w) => w.health === 'healthy').length;
  const nothingFound =
    totals !== null && [nodes, waiting, workloads, queues, queued, unread].every((list) => list.length === 0);

  return (
    <div className="main-scroll">
      <div className="view-header">
        <div>
          <h1 className="view-title">GPU &amp; AI</h1>
          <p className="view-scope-subtitle">
            Who holds the GPUs, what waits for them and how AI models start. GPU use counts all namespaces, and
            workloads are from <strong>{scopeLabel(scope)}</strong>.
          </p>
        </div>
        <button type="button" className="btn" onClick={refreshAll} disabled={!context || state === 'refreshing'}>
          <RefreshCw size={14} aria-hidden="true" />
          Refresh
        </button>
      </div>

      <RequestStateBanner
        state={state === 'refreshing' ? 'live' : state}
        resourceLabel="GPUs and AI workloads"
        scopeText={scopeLabel(scope)}
        error={error}
        lastSuccessAt={lastSuccessAt}
        onRetry={() => void load()}
        onOpenRbac={() => onNavigate('rbac')}
      />

      {unread.length > 0 && (
        <div className="state-banner warning" role="status">
          <div style={{ minWidth: 0, overflowWrap: 'anywhere' }}>
            <div>Some information is missing or out of date, because WackOps could not read everything.</div>
            {unread.map((u) => (
              <div key={u.resource} style={{ marginTop: 4, fontSize: '0.76rem' }}>
                {u.resource}: {u.error.message}
              </div>
            ))}
          </div>
        </div>
      )}

      {nothingFound ? (
        <div className="empty-state">
          <h2>Kubernetes reports no GPUs</h2>
          <p>
            No node offers a GPU, no Pod asks for one, and there are no known AI services or servers in{' '}
            {scopeLabel(scope)}. If a node does have a GPU, install the device plugin of its vendor so that
            Kubernetes can see it.
          </p>
          <div className="toolbar-row" style={{ marginTop: 6 }}>
            <button type="button" className="btn" onClick={() => onNavigate('nodes')}>
              Open Nodes
            </button>
            <button type="button" className="btn" onClick={() => onNavigate('crds')}>
              Open Custom Resources
            </button>
          </div>
        </div>
      ) : (
        <>
          <div className="gpu-kpis">
            <div className="gpu-kpi-grid">
              <div className="card">
                <div className="kpi-label">
                  <span>{part ? `GPUs and ${part}s in use` : 'GPUs in use'}</span>
                  <Cpu size={15} aria-hidden="true" />
                </div>
                <div className="kpi-value">{totals ? `${totals.requested ?? '--'} / ${totals.allocatable}` : '--'}</div>
                <div className="kpi-sub">
                  {totals === null ? missingReason(state) : describeFree(totals, part ?? 'share')}
                </div>
              </div>
              <div className="card">
                <div className="kpi-label">
                  <span>Held but not ready</span>
                  <CircleDashed size={15} aria-hidden="true" />
                </div>
                <div className={`kpi-value${usageKnown && idleGpus > 0 ? ' warning' : ''}`}>
                  {usageKnown ? idleGpus : '--'}
                </div>
                <div className="kpi-sub">
                  {!usageKnown
                    ? missingReason(state)
                    : idleGpus > 0
                      ? `By ${plural(idleHolders.length, 'Pod')} that ${idleHolders.length === 1 ? 'does' : 'do'} not serve`
                      : 'Every held GPU has a ready Pod'}
                </div>
              </div>
              <div className="card">
                <div className="kpi-label">
                  <span>Waiting for a GPU</span>
                  <Hourglass size={15} aria-hidden="true" />
                </div>
                <div className={`kpi-value${waiting.length > 0 ? ' warning' : ''}`}>
                  {shown?.podsComplete ? waiting.length : waiting.length > 0 ? `${waiting.length}+` : '--'}
                </div>
                <div className="kpi-sub">
                  {waiting.length > 0
                    ? describeWaiting(waiting.length, sum(waiting.map((p) => p.gpus)))
                    : shown?.podsComplete
                      ? 'No GPU Pod is waiting'
                      : missingReason(state)}
                </div>
              </div>
              <div className="card">
                <div className="kpi-label">
                  <span>AI services ready</span>
                  <Rocket size={15} aria-hidden="true" />
                </div>
                <div className="kpi-value">{shown?.servicesComplete ? `${servicesReady} / ${services.length}` : '--'}</div>
                <div className="kpi-sub">
                  {!shown?.servicesComplete
                    ? missingReason(state)
                    : services.length === 0
                      ? 'No KServe, NIM or Ray services'
                      : 'KServe, NIM and Ray'}
                </div>
              </div>
            </div>
          </div>

          {(queues.length > 0 || queued.length > 0) && (
            <>
              <div className="gpu-section-head">
                <h2>
                  <ListOrdered size={15} aria-hidden="true" />
                  GPU queues (Kueue)
                </h2>
              </div>
              <ul className="gpu-waiting" aria-label="GPU queues">
                {queues.map((queue) => (
                  <li key={queue.target.uid} className="card">
                    <button type="button" className="card-link-btn mono" onClick={() => onSelectResource(queue.target)}>
                      {queue.target.name}
                    </button>
                    <HealthBadge health={queue.health} label={queue.statusLabel} />
                    {queue.quotas.map((quota) => (
                      <span key={quota.resource} className="tabular">
                        {describeQuota(quota)}
                      </span>
                    ))}
                    <p>{[queue.problem, describeQueue(queue)].filter(Boolean).join(' ')}</p>
                  </li>
                ))}
              </ul>
              <WaitingList
                label="Waiting in a queue"
                noun="waiting workloads"
                items={queued}
                renderItem={(workload) => (
                  <li key={workload.target.uid} className="card">
                    <button type="button" className="card-link-btn mono" onClick={() => onSelectResource(workload.target)}>
                      {workload.target.namespace}/{workload.target.name}
                    </button>
                    <span className="tabular">
                      {workload.owner && `${workload.owner} `}waits{describePlace(workload)} for{' '}
                      {listRequests(workload.requests)}
                    </span>
                    <p>{workload.reason ?? 'Kueue has not given a reason yet.'}</p>
                  </li>
                )}
              />
            </>
          )}

          {waiting.length > 0 && (
            <>
              <div className="gpu-section-head">
                <h2>
                  <Hourglass size={15} aria-hidden="true" />
                  Waiting for a GPU
                </h2>
              </div>
              <WaitingList
                label="Waiting for a GPU"
                noun="waiting Pods"
                items={waiting}
                renderItem={(pod) => (
                  <li key={pod.target.uid} className="card">
                    <button type="button" className="card-link-btn mono" onClick={() => onSelectResource(pod.target)}>
                      {pod.target.namespace}/{pod.target.name}
                    </button>
                    <span className="tabular">asks for {listRequests(pod.requests)}</span>
                    <p>{pod.unscheduledReason ?? 'The scheduler has not given a reason yet.'}</p>
                  </li>
                )}
              />
            </>
          )}

          {nodes.length > 0 && (
            <>
              <div className="gpu-section-head">
                <h2>
                  <MemoryStick size={15} aria-hidden="true" />
                  GPU nodes
                </h2>
                <LiveSwitch live={live} onTurn={(on) => void turnLive(on)} />
              </div>
              <div className="gpu-nodes">
                {visibleNodes.map((node) => (
                  <NodeCard key={node.target.uid} node={node} live={live} onSelect={onSelectResource} />
                ))}
              </div>
              {visibleNodes.length < nodes.length && (
                <button
                  type="button"
                  className="btn"
                  style={{ alignSelf: 'flex-start' }}
                  onClick={() => setAllNodesShown(true)}
                >
                  Show all {nodes.length} GPU nodes
                </button>
              )}
            </>
          )}

          {shown && (
            <>
              <div className="gpu-section-head">
                <h2>
                  <Boxes size={15} aria-hidden="true" />
                  AI services and GPU Pods
                </h2>
              </div>
              <div
                className="gpu-workloads"
                style={
                  workloads.length > 0
                    ? { height: Math.min(workloads.length, MAX_VISIBLE_ROWS) * ROW_HEIGHT + TABLE_FRAME_HEIGHT }
                    : undefined
                }
              >
                <DataTable
                  caption="AI services and GPU Pods"
                  rows={workloads}
                  columns={columns}
                  getRowId={(w) => w.target.uid}
                  selectedRowId={selectedUid}
                  onSelectRow={(w) => onSelectResource(w.target)}
                  rowHeight={ROW_HEIGHT}
                  emptyContent={
                    <div className="empty-state">
                      <h3>
                        {unread.length > 0
                          ? 'No AI services or GPU Pods in what could be read'
                          : `No AI services or GPU Pods in ${scopeLabel(scope)}`}
                      </h3>
                    </div>
                  }
                />
              </div>
            </>
          )}
        </>
      )}
    </div>
  );
}
