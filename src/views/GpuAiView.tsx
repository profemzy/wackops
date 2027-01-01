import { useEffect, useRef, useState } from 'react';
import { Boxes, CircleDashed, Cpu, Hourglass, MemoryStick, RefreshCw, Rocket, TriangleAlert } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import { HealthBadge } from '@/components/StatusBadge';
import { useGpuLive, type GpuLiveState } from '@/components/useGpuLive';
import type {
  AppRoute,
  ContextInfo,
  ErrorDetail,
  Generation,
  GpuNode,
  GpuOverview,
  GpuPartition,
  GpuPod,
  GpuReading,
  GpuSharing,
  GpuSlots,
  GpuTotals,
  GpuUnit,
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

const ROW_HEIGHT = 58;
const MAX_VISIBLE_ROWS = 10;
/** Table header and borders. */
const TABLE_FRAME_HEIGHT = 37;
const NODES_SHOWN_FIRST = 12;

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

const UNIT_NOUN: Record<GpuUnit, string> = { gpu: 'GPU', share: 'share', partition: 'partition' };

/** What a Pod holds on this node, such as "2 GPUs". */
function describeHeld(pod: GpuPod, node: GpuNode): string {
  return Object.entries(pod.requests)
    .map(([resource, count]) => {
      const unit = node.slots.find((s) => s.resource === resource)?.unit ?? 'gpu';
      return plural(count, UNIT_NOUN[unit]);
    })
    .join(' + ');
}

/** What to call the parts of split GPUs in this cluster. */
function partNoun(nodes: GpuNode[]): string | null {
  const units = new Set(nodes.flatMap((n) => n.slots.map((s) => s.unit)).filter((unit) => unit !== 'gpu'));
  if (units.size === 0) return null;
  return units.size === 1 ? UNIT_NOUN[[...units][0]!] : 'part';
}

function describeFree(totals: GpuTotals, part: string): string {
  const { allocatable, requested, largestFree, freeShares } = totals;
  if (largestFree === null || freeShares === null) return 'Not all Pods could be read';
  if (allocatable === 0) return requested ? 'Held, but no longer offered to new Pods' : 'No node offers a GPU';
  const parts = [
    largestFree > 0 ? `Up to ${largestFree} free on one node` : null,
    freeShares > 0 ? `${plural(freeShares, part)} free` : null,
  ].filter((part) => part !== null);
  return parts.join(', ') || 'None free for a new Pod';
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

/** `nvidia.com/mig-1g.10gb` is a 1g.10gb partition. Other names say nothing about the size. */
function slotUnit(slot: GpuSlots): string {
  const name = slot.resource.split('/')[1] ?? '';
  return slot.unit === 'partition' && name !== 'gpu' ? ` × ${name.replace(/^mig-/, '')}` : '';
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
  const lost = start.find((s) => s.state === 'lostReady');
  if (lost) return `Stopped being ready${lost.seconds === null ? '' : ` ${formatDuration(lost.seconds)} ago`}`;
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
  if (!text) return <span className="cell-secondary">Not known</span>;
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
      <div className="gpu-cell-sub wrap" title={stepList(start)}>
        {text}
      </div>
    </>
  );
}

function stepList(start: StartStep[]): string {
  return start
    .map((s) => `${s.container}: ${s.state === 'lostReady' ? 'not ready any more' : s.state}${s.seconds === null ? '' : `, ${formatDuration(s.seconds)}`}`)
    .join('\n');
}

function HolderTile({
  pod,
  held,
  onSelect,
}: {
  pod: GpuPod;
  held: string;
  onSelect: (ref: ResourceRef) => void;
}) {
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

/** Memory in use needs no second unit, such as "23.2 of 24 GiB". */
function describeMemory(gpu: GpuReading | GpuPartition): string {
  if (gpu.memoryUsedMib === null) return '--';
  const used = formatMemory(gpu.memoryUsedMib);
  return gpu.memoryTotalMib === null ? used : `${used.replace(' GiB', '')} of ${formatMemory(gpu.memoryTotalMib)}`;
}

function describePods(pods: string[]): string | null {
  if (pods.length === 0) return null;
  return pods.length <= 3 ? pods.join(', ') : `${pods.slice(0, 3).join(', ')} and ${pods.length - 3} more`;
}

/** The numbers of a GPU, or the ones that a partition of it has for itself. */
function LiveNumbers({ of }: { of: GpuReading | GpuPartition }) {
  const value = (number: number | null, unit: string) => (number === null ? '--' : `${number}${unit}`);
  const used = of.memoryUsedMib;
  const share = used !== null && of.memoryTotalMib ? Math.min(100, (used / of.memoryTotalMib) * 100) : null;
  const numbers: [string, string][] = [];
  // A GPU in partitions often reports memory and load only for them
  const isSplit = 'partitions' in of && of.partitions.length > 0;
  if (!isSplit || used !== null) numbers.push(['Memory', describeMemory(of)]);
  if (!isSplit || of.loadPercent !== null) numbers.push(['Load', value(of.loadPercent, '%')]);
  if ('partitions' in of) {
    numbers.push(['Temperature', value(of.temperatureCelsius, ' °C')], ['Power', value(of.powerWatts, ' W')]);
  }
  const pods = describePods(of.pods);
  return (
    <>
      <p className="gpu-live-name">
        <strong>{of.name}</strong> {pods}
      </p>
      <dl>
        {numbers.map(([label, text]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd className="tabular">{text}</dd>
            {label === 'Memory' && share !== null && (
              <dd className="gpu-live-bar" aria-hidden="true">
                <span style={{ width: `${share}%` }} />
              </dd>
            )}
          </div>
        ))}
      </dl>
    </>
  );
}

function LiveGpu({ gpu }: { gpu: GpuReading }) {
  return (
    <li className="gpu-live">
      <LiveNumbers of={gpu} />
      {gpu.partitions.length > 0 && (
        <ul className="gpu-live-list gpu-live-partitions" aria-label={`Partitions of ${gpu.name}`}>
          {gpu.partitions.map((partition) => (
            <li key={partition.id} className="gpu-live">
              <LiveNumbers of={partition} />
            </li>
          ))}
        </ul>
      )}
      {gpu.repairFailed && (
        <p className="gpu-node-note danger">
          <TriangleAlert size={13} aria-hidden="true" />
          This GPU could not repair its memory. Move the work to another GPU and run NVIDIA&apos;s field diagnostic.
        </p>
      )}
      {gpu.lastErrorCode !== null && (
        <p className="gpu-node-note">
          Last driver error: XID {gpu.lastErrorCode}. It may be old, and a program can cause it too.
        </p>
      )}
    </li>
  );
}

function LiveGpus({ node, live }: { node: string; live: GpuLiveState }) {
  if (live.status !== 'on') return null;
  const readings = live.nodes.find((n) => n.node === node);
  if (!readings || readings.error) {
    return (
      <p className="gpu-node-note">
        No live data. {readings?.error?.message ?? 'WackOps found no NVIDIA DCGM exporter on this node.'}
      </p>
    );
  }
  return (
    <>
      <ul className="gpu-live-list" aria-label={`Live GPU data of ${node}`}>
        {readings.gpus.map((gpu) => (
          <LiveGpu key={gpu.id} gpu={gpu} />
        ))}
      </ul>
      <p className="gpu-node-note">Live data from the Pod {readings.exporter}.</p>
    </>
  );
}

function describeLive(live: GpuLiveState): string {
  switch (live.status) {
    case 'loading':
      return 'Reading live GPU data...';
    case 'off':
      return 'Kubernetes knows which Pod holds a GPU, but not its load, memory in use or temperature. The NVIDIA DCGM exporter does, if the cluster runs it.';
    case 'on':
      return 'Memory, load, temperature and power come from the NVIDIA DCGM exporter on each node, every 15 seconds.';
    case 'failed':
      return `No live data. ${live.error}`;
  }
}

function LiveSwitch({ live, onTurn }: { live: GpuLiveState; onTurn: (on: boolean) => void }) {
  const { enabled } = live;
  return (
    <>
      <p role="status">{describeLive(live)}</p>
      {enabled !== null && (
        <button type="button" className="btn" onClick={() => onTurn(!enabled)}>
          {enabled ? 'Turn off live data' : 'Show live GPU data'}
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
  const sharing = node.sharing ? SHARING[node.sharing] : null;
  const allocatable = sum(node.slots.map((s) => s.allocatable));
  const offered = node.slots.some((s) => s.capacity > 0);
  const onlyPartitions = offered && node.slots.every((s) => s.unit === 'partition');
  const facts = [
    node.gpuCount !== null
      ? plural(node.gpuCount, 'GPU')
      : onlyPartitions
        ? plural(sum(node.slots.map((s) => s.capacity)), 'partition')
        : null,
    node.memoryMib !== null ? `${formatMemory(node.memoryMib)} memory each` : null,
    node.driverVersion ? `Driver ${node.driverVersion}` : null,
    node.cudaVersion ? `CUDA ${node.cudaVersion}` : null,
  ].filter((fact) => fact !== null);

  return (
    <section className="card gpu-node" aria-label={`GPU node ${node.target.name}`}>
      <div className="gpu-node-head">
        <div className="gpu-node-title">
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

      {!offered && (
        <p className="gpu-node-note warning">
          <TriangleAlert size={13} aria-hidden="true" />
          This node has a GPU, but Kubernetes does not offer it to new Pods. Check the device plugin, unless this
          cluster assigns GPUs in another way, such as DRA or passthrough to virtual machines.
        </p>
      )}
      {(offered || node.pods.length > 0) && (
        <div className="gpu-tiles">
          {node.pods.map((pod) => (
            <HolderTile key={pod.target.uid} pod={pod} held={describeHeld(pod, node)} onSelect={onSelect} />
          ))}
          {node.slots.map((slot) => {
            const unit = slotUnit(slot);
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
                    {node.acceptsPods
                      ? 'Available to Pods'
                      : node.statusLabel.includes('SchedulingDisabled')
                        ? 'Node is cordoned'
                        : 'Node is not ready'}
                  </span>
                </div>
              ) : null,
              lost > 0 ? (
                <div key={`${slot.resource}-lost`} className="gpu-tile lost" style={{ gridColumn: 'span 2' }}>
                  <span className="gpu-tile-name">{`${lost}${unit} not offered to new Pods`}</span>
                  <span className="gpu-tile-sub">
                    <TriangleAlert size={12} aria-hidden="true" />
                    {slot.requested !== null && slot.requested > slot.allocatable
                      ? 'Running Pods may still hold some'
                      : 'Check the device plugin'}
                  </span>
                </div>
              ) : null,
            ];
          })}
        </div>
      )}

      <LiveGpus node={node.target.name} live={live} />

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
                label={pod.health === 'healthy' ? pod.role : `${pod.role}: ${pod.statusLabel === 'Running' ? 'Not ready' : pod.statusLabel}`}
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
    width: '30%',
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
    width: '14%',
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
    render: (w) => (w.pods ? <StartTimeline start={w.pods.start} /> : '--'),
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
  const workloads = shown?.workloads ?? [];
  const unread = shown?.unread ?? [];
  const idleHolders = nodes.flatMap((n) => n.pods).filter((p) => !p.ready);
  const idleGpus = sum(idleHolders.map((p) => p.gpus));
  const part = partNoun(nodes);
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
                    ? `${plural(waiting.length, 'Pod')} without a node, asking for ${sum(waiting.map((p) => p.gpus))}`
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
                    <span className="tabular">
                      asks for{' '}
                      {Object.entries(pod.requests)
                        .map(([resource, count]) => `${count} × ${resource}`)
                        .join(', ')}
                    </span>
                    <p>{pod.unscheduledReason ?? 'The scheduler has not given a reason yet.'}</p>
                  </li>
                ))}
              </ul>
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
                  columns={WORKLOAD_COLUMNS}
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
