import { useEffect, useRef, useState } from 'react';
import { Boxes, CircleDashed, Cpu, Hourglass, MemoryStick, RefreshCw, Rocket, TriangleAlert } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import { HealthBadge } from '@/components/StatusBadge';
import type {
  AppRoute,
  ContextInfo,
  ErrorDetail,
  Generation,
  GpuNode,
  GpuOverview,
  GpuPod,
  GpuSharing,
  GpuWorkload,
  NamespaceScope,
  RequestState,
  ResourceRef,
  StartStep,
} from '@/types/ipc';
import { allowsNumericCount, scopeLabel } from '@/types/ipc';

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

const ROW_HEIGHT = 54;
const MAX_VISIBLE_ROWS = 10;

const SHARING: Record<GpuSharing, { label: string; detail: string }> = {
  exclusive: { label: 'Not shared', detail: 'Each GPU belongs to one Pod at a time.' },
  timeSlicing: {
    label: 'Time-slicing',
    detail: 'Pods take turns on the same GPU. Its memory is not divided, so one Pod can use it all.',
  },
  mps: { label: 'MPS', detail: 'Pods run on the same GPU at the same time, each with a share of its memory.' },
  mig: { label: 'MIG', detail: 'Each GPU is split into partitions with their own memory.' },
};

function plural(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? '' : 's'}`;
}

/** What one slot of the node stands for. */
function slotNoun(sharing: GpuSharing | null): string {
  if (sharing === 'mig') return 'partition';
  return sharing === 'timeSlicing' || sharing === 'mps' ? 'share' : 'GPU';
}

function sum(values: number[]): number {
  return values.reduce((total, value) => total + value, 0);
}

export function formatDuration(seconds: number): string {
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ${seconds % 60}s`;
  return `${Math.floor(seconds / 3600)}h ${Math.floor((seconds % 3600) / 60)}m`;
}

function formatMemory(mib: number): string {
  return `${Math.round((mib / 1024) * 10) / 10} GiB`;
}

/** `nvidia.com/mig-1g.10gb` is a 1g.10gb partition. Other resources stand for a whole GPU or a share. */
function partitionName(resource: string): string | null {
  return resource.split('/mig-')[1] ?? null;
}

/** What happened in a start, in words. */
export function describeStart(start: StartStep[]): string | null {
  if (start.length === 0) return null;
  const after = (step: StartStep) => (step.seconds === null ? '' : ` for ${formatDuration(step.seconds)}`);
  const failed = start.find((s) => s.state === 'failed');
  if (failed) {
    const code = failed.exitCode === null ? '' : ` (exit code ${failed.exitCode})`;
    return `${failed.container} failed${code}`;
  }
  const running = start.find((s) => s.state === 'running');
  if (running) {
    const before = running.exitCode === null ? '' : `, last exit code ${running.exitCode}`;
    const what = running.kind === 'load' ? 'Not ready yet' : `${running.container} runs`;
    return `${what}${after(running)}${before}`;
  }
  if (start.some((s) => s.state === 'waiting')) return 'Waiting to start';
  const files = start.filter((s) => s.kind === 'modelFiles');
  const load = start.find((s) => s.kind === 'load');
  const parts = [
    files.length > 0 && files.every((s) => s.seconds !== null)
      ? `${formatDuration(sum(files.map((s) => s.seconds ?? 0)))} model files`
      : null,
    load && load.seconds !== null ? `${formatDuration(load.seconds)} until ready` : null,
  ].filter((part) => part !== null);
  return parts.length > 0 ? parts.join(' + ') : null;
}

function StartTimeline({ start }: { start: StartStep[] }) {
  const text = describeStart(start);
  if (!text) return <span className="cell-secondary">-</span>;
  return (
    <>
      <div className="gpu-start-bar" aria-hidden="true">
        {start.map((step) => (
          <span
            key={`${step.kind}-${step.container}`}
            className={`gpu-start-step ${step.kind} ${step.state}`}
            style={{ flexGrow: Math.max(1, step.seconds ?? 1) }}
          />
        ))}
      </div>
      <div className="gpu-cell-sub" title={stepList(start)}>
        {text}
      </div>
    </>
  );
}

function stepList(start: StartStep[]): string {
  return start
    .map((s) => `${s.container}: ${s.state}${s.seconds === null ? '' : `, ${formatDuration(s.seconds)}`}`)
    .join('\n');
}

function HolderTile({
  pod,
  noun,
  onSelect,
}: {
  pod: GpuPod;
  noun: string;
  onSelect: (ref: ResourceRef) => void;
}) {
  const held = plural(pod.gpus, noun);
  return (
    <button
      type="button"
      className={`gpu-tile held${pod.ready ? '' : ' not-ready'}`}
      style={{ gridColumn: `span ${Math.min(pod.gpus, 4)}` }}
      title={`${pod.target.namespace}/${pod.target.name}: ${pod.statusLabel}`}
      onClick={() => onSelect(pod.target)}
    >
      <span className="gpu-tile-name mono">{pod.service ?? pod.target.name}</span>
      <span className="gpu-tile-sub">
        {pod.ready ? (
          `${held} · ${pod.target.namespace}`
        ) : (
          <>
            <TriangleAlert size={12} aria-hidden="true" />
            {`${pod.statusLabel === 'Running' ? 'Not ready' : pod.statusLabel} · ${held}`}
          </>
        )}
      </span>
    </button>
  );
}

function NodeCard({ node, onSelect }: { node: GpuNode; onSelect: (ref: ResourceRef) => void }) {
  const sharing = node.sharing ? SHARING[node.sharing] : null;
  const allocatable = sum(node.slots.map((s) => s.allocatable));
  const facts = [
    node.gpuCount !== null ? plural(node.gpuCount, 'GPU') : null,
    node.memoryMib !== null ? `${formatMemory(node.memoryMib)} memory each` : null,
    node.driverVersion ? `Driver ${node.driverVersion}` : null,
    node.cudaVersion ? `CUDA ${node.cudaVersion}` : null,
  ].filter((fact) => fact !== null);

  return (
    <section className="card gpu-node" aria-label={`GPU node ${node.target.name}`}>
      <div className="gpu-node-head">
        <div style={{ minWidth: 0 }}>
          <h3 className="gpu-node-model">{node.model ?? 'GPU model not reported'}</h3>
          <div className="gpu-node-facts">
            <button type="button" className="card-link-btn mono" onClick={() => onSelect(node.target)}>
              {node.target.name}
            </button>
            {facts.map((fact) => (
              <span key={fact}>{fact}</span>
            ))}
          </div>
        </div>
        <HealthBadge health={node.health} label={node.statusLabel} />
      </div>

      {node.slots.length === 0 ? (
        <p className="gpu-node-note warning">
          <TriangleAlert size={13} aria-hidden="true" />
          This node has a GPU, but Kubernetes does not offer it to Pods. Check that the device plugin runs here.
        </p>
      ) : (
        <div className="gpu-tiles">
          {node.pods.map((pod) => (
            <HolderTile key={pod.target.uid} pod={pod} noun={slotNoun(node.sharing)} onSelect={onSelect} />
          ))}
          {node.slots.map((slot) => {
            const partition = partitionName(slot.resource);
            const unit = partition ? ` × ${partition}` : '';
            const free = slot.requested === null ? null : slot.allocatable - slot.requested;
            const lost = slot.capacity - slot.allocatable;
            return [
              free === null ? (
                <div key={`${slot.resource}-unknown`} className="gpu-tile free" style={{ gridColumn: 'span 2' }}>
                  <span className="gpu-tile-name">{`${slot.allocatable}${unit} in total`}</span>
                  <span className="gpu-tile-sub">Use by other Pods is unknown</span>
                </div>
              ) : free > 0 ? (
                <div
                  key={`${slot.resource}-free`}
                  className="gpu-tile free"
                  style={{ gridColumn: `span ${Math.min(free, 4)}` }}
                >
                  <span className="gpu-tile-name">{`${free}${unit} free`}</span>
                  <span className="gpu-tile-sub">
                    {node.statusLabel.includes('SchedulingDisabled') ? 'Node is cordoned' : 'Available to Pods'}
                  </span>
                </div>
              ) : null,
              lost > 0 ? (
                <div key={`${slot.resource}-lost`} className="gpu-tile lost" style={{ gridColumn: 'span 2' }}>
                  <span className="gpu-tile-name">{`${lost}${unit} not usable`}</span>
                  <span className="gpu-tile-sub">
                    <TriangleAlert size={12} aria-hidden="true" />
                    Check the device plugin
                  </span>
                </div>
              ) : null,
            ];
          })}
        </div>
      )}

      {sharing && (
        <p className="gpu-node-note">
          <strong>
            {sharing.label}
            {node.sharing !== 'mig' && node.gpuCount !== null && allocatable > node.gpuCount
              ? `, ${allocatable} shares of ${plural(node.gpuCount, 'GPU')}`
              : ''}
            .
          </strong>{' '}
          {sharing.detail}
        </p>
      )}

      {node.platform.length > 0 && (
        <div className="gpu-platform" aria-label="GPU software on this node" role="group">
          {node.platform.map((pod) => (
            <button
              key={pod.target.uid}
              type="button"
              className="gpu-platform-pod"
              title={`${pod.target.name}: ${pod.statusLabel}`}
              onClick={() => onSelect(pod.target)}
            >
              <HealthBadge
                health={pod.health}
                label={pod.health === 'healthy' ? pod.role : `${pod.role}: ${pod.statusLabel}`}
              />
            </button>
          ))}
        </div>
      )}
    </section>
  );
}

const WORKLOAD_COLUMNS: ColumnDef<GpuWorkload>[] = [
  {
    id: 'name',
    header: 'Workload',
    sortable: true,
    width: '31%',
    sortValue: (w) => w.target.name,
    render: (w) => (
      <>
        <strong className="mono gpu-cell-main" title={w.target.name}>
          {w.target.name}
        </strong>
        <div className="gpu-cell-sub">
          {[w.target.kind, w.server, w.target.namespace].filter(Boolean).join(' · ')}
        </div>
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
          <div className="gpu-cell-sub danger" title={w.loadFailure}>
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
    width: '9%',
    render: (w) => <span className="tabular">{w.pods?.gpus ?? '--'}</span>,
  },
  {
    id: 'pods',
    header: 'Ready',
    width: '15%',
    render: (w) =>
      w.pods ? (
        <>
          <span className="tabular">{`${w.pods.ready} / ${w.pods.total}`}</span>
          <div className="gpu-cell-sub mono" title={w.pods.nodes.join(', ')}>
            {w.pods.nodes.length > 1 ? plural(w.pods.nodes.length, 'node') : w.pods.nodes[0]}
          </div>
        </>
      ) : (
        '--'
      ),
  },
  {
    id: 'start',
    header: 'Last start',
    width: '26%',
    render: (w) => <StartTimeline start={w.pods?.start ?? []} />,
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
  const seqRef = useRef(0);
  const prevQueryRef = useRef<string | null>(null);

  const load = async () => {
    if (!context) {
      setOverview(null);
      return;
    }
    const contextId = context.id;
    const seq = ++seqRef.current;
    const query = `${contextId}|${scope.kind === 'single' ? scope.namespace : scope.kind}`;
    if (prevQueryRef.current !== query) {
      prevQueryRef.current = query;
      setOverview(null);
    }
    setState('loading');
    setError(null);
    try {
      const res = await getApi().getGpuOverview(contextId, generation, scope);
      if (seq !== seqRef.current || res.contextId !== contextId) return;
      setState(res.state);
      setError(res.error);
      setOverview(res.data);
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

  const shown = allowsNumericCount(state) ? overview : null;
  const totals = shown?.totals ?? null;
  const podsKnown = totals !== null && totals.requested !== null;
  const nodes = shown?.nodes ?? [];
  const waiting = shown?.waiting ?? [];
  const workloads = shown?.workloads ?? [];
  const unread = shown?.unread ?? [];
  const idleHolders = nodes.flatMap((n) => n.pods).filter((p) => !p.ready);
  const idleGpus = sum(idleHolders.map((p) => p.gpus));
  const sharedNodes = nodes.some((n) => slotNoun(n.sharing) !== 'GPU');
  const services = workloads.filter((w) => w.target.kind !== 'Pod');
  const servicesReady = services.filter((w) => w.health === 'healthy').length;
  const nothingFound =
    totals !== null && nodes.length === 0 && waiting.length === 0 && workloads.length === 0 && unread.length === 0;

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
        <button type="button" className="btn" onClick={() => void load()} disabled={!context}>
          <RefreshCw size={14} aria-hidden="true" />
          Refresh
        </button>
      </div>

      <RequestStateBanner
        state={state}
        resourceLabel="GPUs and AI workloads"
        scopeText={scopeLabel(scope)}
        error={error}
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
          <h2>No GPUs in this cluster</h2>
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
                  <span>{sharedNodes ? 'GPUs and shares in use' : 'GPUs in use'}</span>
                  <Cpu size={15} aria-hidden="true" />
                </div>
                <div className="kpi-value">{totals ? `${totals.requested ?? '--'} / ${totals.allocatable}` : '--'}</div>
                <div className="kpi-sub">
                  {totals === null
                    ? 'Not available'
                    : totals.largestFree === null
                      ? 'Use by other namespaces is unknown'
                      : totals.allocatable === 0
                        ? 'No node offers a GPU'
                        : totals.largestFree === 0
                          ? 'None free for a new Pod'
                          : `A new Pod can get up to ${totals.largestFree}`}
                </div>
              </div>
              <div className="card">
                <div className="kpi-label">
                  <span>Held but not ready</span>
                  <CircleDashed size={15} aria-hidden="true" />
                </div>
                <div className={`kpi-value${idleGpus > 0 ? ' warning' : ''}`}>{podsKnown ? idleGpus : '--'}</div>
                <div className="kpi-sub">
                  {!podsKnown
                    ? 'Not available'
                    : idleGpus > 0
                      ? `${plural(idleHolders.length, 'Pod')} starting or failing`
                      : 'Every held GPU has a ready Pod'}
                </div>
              </div>
              <div className="card">
                <div className="kpi-label">
                  <span>Waiting for a GPU</span>
                  <Hourglass size={15} aria-hidden="true" />
                </div>
                <div className={`kpi-value${waiting.length > 0 ? ' warning' : ''}`}>
                  {podsKnown ? waiting.length : '--'}
                </div>
                <div className="kpi-sub">
                  {!podsKnown
                    ? 'Not available'
                    : waiting.length > 0
                      ? `${plural(waiting.length, 'Pod')} without a node, asking for ${sum(waiting.map((p) => p.gpus))}`
                      : 'Every Pod has a node'}
                </div>
              </div>
              <div className="card">
                <div className="kpi-label">
                  <span>AI services ready</span>
                  <Rocket size={15} aria-hidden="true" />
                </div>
                <div className="kpi-value">{shown ? `${servicesReady} / ${services.length}` : '--'}</div>
                <div className="kpi-sub">
                  {shown && services.length === 0 ? 'No KServe, NIM or Ray services found' : 'KServe, NIM and Ray'}
                </div>
              </div>
            </div>
          </div>

          {nodes.length > 0 && (
            <>
              <div className="gpu-section-head">
                <h2>
                  <MemoryStick size={15} aria-hidden="true" />
                  GPU nodes
                </h2>
                <p>Kubernetes knows which Pod holds a GPU, but not its load, memory in use or temperature.</p>
              </div>
              <div className="gpu-nodes">
                {nodes.map((node) => (
                  <NodeCard key={node.target.uid} node={node} onSelect={onSelectResource} />
                ))}
              </div>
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
              <ul className="gpu-waiting">
                {waiting.map((pod) => (
                  <li key={pod.target.uid} className="card">
                    <button
                      type="button"
                      className="card-link-btn mono"
                      onClick={() => onSelectResource(pod.target)}
                    >
                      {pod.target.namespace}/{pod.target.name}
                    </button>
                    <span className="tabular">needs {plural(pod.gpus, 'GPU')}</span>
                    <p>{pod.unscheduledReason ?? 'The scheduler has not given a reason yet.'}</p>
                  </li>
                ))}
              </ul>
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
                    ? { height: Math.min(workloads.length, MAX_VISIBLE_ROWS) * ROW_HEIGHT + 36 }
                    : undefined
                }
              >
                <DataTable
                  caption="AI services and GPU Pods"
                  rows={workloads}
                  columns={WORKLOAD_COLUMNS}
                  getRowId={(w) => w.target.uid}
                  selectedRowId={selectedUid}
                  onSelectRow={(w) => onSelectResource(w.target)}
                  rowHeight={ROW_HEIGHT}
                  emptyContent={
                    <div className="empty-state">
                      <h3>No AI services or GPU Pods in {scopeLabel(scope)}</h3>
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
