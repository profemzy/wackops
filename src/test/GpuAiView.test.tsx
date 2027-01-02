import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, act, fireEvent, render, screen, within } from '@testing-library/react';
import { resetApiClient, setApiClientForTesting, type WackOpsApi } from '@/api/client';
import { describeStart } from '@/components/GpuStartTimeline';
import { GpuAiView } from '@/views/GpuAiView';
import { answer, forbidden, gpuNode, gpuPod, reading, ref } from './gpuFixtures';
import type {
  ContextInfo,
  GpuOverview,
  GpuWorkload,
  NamespaceScope,
  RequestState,
  StartStep,
} from '@/types/ipc';

const context = { id: 'ctx', name: 'Cluster' } as ContextInfo;
const allNamespaces: NamespaceScope = { kind: 'allNamespaces' };

const empty: GpuOverview = {
  totals: { allocatable: 0, requested: 0, largestFree: 0, freeShares: 0 },
  nodes: [],
  waiting: [],
  workloads: [],
  queues: [],
  queued: [],
  podsComplete: true,
  servicesComplete: true,
  unread: [],
};

function workload(name: string, changes: Partial<GpuWorkload> = {}): GpuWorkload {
  return {
    target: ref('InferenceService', name),
    health: 'healthy',
    statusLabel: 'Ready',
    server: 'vLLM',
    loadFailure: null,
    gitopsOwner: null,
    scaler: null,
    pods: { total: 1, ready: 1, gpus: 1, nodes: ['gpu-1'], runtimeClass: null, start: [] },
    ...changes,
  };
}

const noLive = { enabled: false, nodes: [] };

function show(data: GpuOverview | null, state: RequestState = 'live', api: Partial<WackOpsApi> = {}) {
  setApiClientForTesting({
    getGpuLive: async (contextId, generation) => answer(contextId, generation, noLive),
    ...api,
    getGpuOverview: async (contextId, generation, scope) => ({
      contextId,
      generation,
      scope,
      state,
      data,
      lastSuccessAt: null,
      error: null,
      durationMs: 1,
    }),
  } as Partial<WackOpsApi> as WackOpsApi);
  const onSelectResource = vi.fn();
  const onNavigate = vi.fn();
  render(
    <GpuAiView
      context={context}
      generation={1}
      scope={allNamespaces}
      onSelectResource={onSelectResource}
      onNavigate={onNavigate}
    />,
  );
  return { onSelectResource, onNavigate };
}

/** The card of one number at the top of the view. */
async function card(label: string): Promise<HTMLElement> {
  return (await screen.findByText(label, { selector: '.kpi-label span' })).closest<HTMLElement>('.card')!;
}

afterEach(resetApiClient);

describe('GPU & AI view', () => {
  it('shows who holds each GPU, what is free and which Pods waste or wait for one', async () => {
    const { onSelectResource } = show({
      ...empty,
      totals: { allocatable: 4, requested: 2, largestFree: 2, freeShares: 0 },
      nodes: [
        gpuNode({
          pods: [
            gpuPod('chat-predictor-0', { service: 'chat' }),
            gpuPod('trainer', { ready: false, health: 'danger', statusLabel: 'CrashLoopBackOff' }),
          ],
        }),
      ],
      waiting: [gpuPod('big-job', { gpus: 4, requests: { 'nvidia.com/gpu': 4 }, ready: false, unscheduledReason: '0/2 nodes are available' })],
    });

    const inUse = await card('GPUs in use');
    expect(inUse).toHaveTextContent('2 / 4');
    expect(inUse).toHaveTextContent('Up to 2 free on one node');
    expect(await card('Held but not ready')).toHaveTextContent('By 1 Pod that does not serve');
    const node = screen.getByRole('region', { name: 'GPU node gpu-1' });
    expect(within(node).getByText('2 free')).toBeInTheDocument();
    expect(within(node).getByText('CrashLoopBackOff · 1 GPU')).toBeInTheDocument();
    expect(within(node).getByText('24 GiB memory each')).toBeInTheDocument();
    expect(screen.getByText('0/2 nodes are available')).toBeInTheDocument();
    expect(screen.getByText('asks for 4 × nvidia.com/gpu')).toBeInTheDocument();

    fireEvent.click(within(node).getByText('chat'));
    expect(onSelectResource).toHaveBeenCalledWith(expect.objectContaining({ name: 'chat-predictor-0' }));
  });

  it('never shows a number for what it could not read', async () => {
    show({
      ...empty,
      totals: { allocatable: 4, requested: null, largestFree: null, freeShares: null },
      nodes: [
        gpuNode({ slots: [{ resource: 'nvidia.com/gpu', unit: 'gpu', capacity: 4, allocatable: 4, requested: null, isDevice: false }] }),
      ],
      waiting: [gpuPod('mine', { ready: false })],
      podsComplete: false,
      servicesComplete: false,
      unread: [{ resource: 'Pods in other namespaces', error: forbidden }],
    });
    expect(await card('GPUs in use')).toHaveTextContent('-- / 4');
    expect(await card('Held but not ready')).toHaveTextContent('--');
    expect(within(await card('Waiting for a GPU')).getByText('1+')).toBeInTheDocument();
    expect(await card('AI services ready')).toHaveTextContent('--Could not be read');
    expect(screen.getByText('No AI services or GPU Pods in what could be read')).toBeInTheDocument();
    expect(screen.getByText('Use by other Pods is unknown')).toBeInTheDocument();
    expect(screen.getByText(/access is forbidden/)).toBeInTheDocument();
  });

  it('explains a cluster without GPUs instead of showing empty numbers', async () => {
    const { onNavigate } = show(empty);
    expect(await screen.findByText('Kubernetes reports no GPUs')).toBeInTheDocument();
    expect(screen.queryByText('GPUs in use')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Open Nodes' }));
    expect(onNavigate).toHaveBeenCalledWith('nodes');
  });

  it('does not claim that there are no GPUs while the cluster is unreachable', async () => {
    show(null, 'offline');
    expect(await screen.findByText(/Cluster unreachable/)).toBeInTheDocument();
    expect(screen.queryByText('Kubernetes reports no GPUs')).not.toBeInTheDocument();
    expect(await card('GPUs in use')).toHaveTextContent('--');
  });

  it('counts ready AI services and opens the one that is selected', async () => {
    const { onSelectResource } = show({
      ...empty,
      workloads: [workload('chat'), workload('embeddings', { health: 'danger', statusLabel: 'Not Ready' })],
    });
    expect(await card('AI services ready')).toHaveTextContent('1 / 2');
    fireEvent.click(screen.getByText('embeddings'));
    expect(onSelectResource).toHaveBeenCalledWith(expect.objectContaining({ name: 'embeddings' }));
  });

  it('names the tool that can undo a live change of a workload', async () => {
    const owner = { tool: 'Argo CD', app: 'models', appNamespace: null, createdFrom: null, usesHelm: false };
    show({ ...empty, workloads: [workload('chat', { gitopsOwner: owner }), workload('embeddings')] });
    const owned = (await screen.findByText('chat')).closest('tr')!;
    expect(owned).toHaveTextContent('Managed by Argo CD: models');
    expect(within(owned).getByTitle(/^Managed by Argo CD: models\. Argo CD can undo a live change/)).toBeInTheDocument();
    expect(screen.getByText('embeddings').closest('tr')).not.toHaveTextContent('Managed by');
  });

  it('shows the queues of Kueue and what waits in them', async () => {
    const queue = {
      target: ref('ClusterQueue', 'research'),
      health: 'healthy' as const,
      statusLabel: 'Active',
      quotas: [{ resource: 'nvidia.com/gpu', quota: 8, used: 9, borrowed: 1 }],
      cohort: 'lab',
      waiting: 2,
      admitted: 3,
      problem: null,
    };
    const held = {
      ...queue,
      target: ref('ClusterQueue', 'held'),
      health: 'info' as const,
      statusLabel: 'Stopped',
      quotas: [
        { resource: 'nvidia.com/gpu', quota: 4, used: null, borrowed: null },
        { resource: 'amd.com/gpu', quota: null, used: 2, borrowed: 0 },
      ],
      cohort: null,
      waiting: null,
      admitted: null,
      problem: 'It is stopped.',
    };
    const train = { target: ref('Workload', 'job-train'), owner: 'Job train', requests: { 'nvidia.com/gpu': 4 }, queue: 'team-a', clusterQueue: 'research', reason: 'not enough quota' };
    const other = { ...train, target: ref('Workload', 'other'), clusterQueue: null };
    const bare = { target: ref('Workload', 'bare'), owner: null, requests: { 'nvidia.com/gpu': 1 }, queue: null, clusterQueue: null, reason: null };
    const { onSelectResource } = show({ ...empty, queues: [queue, held], queued: [train, bare, other] });
    const queues = within(await screen.findByRole('list', { name: 'GPU queues' })).getAllByRole('listitem');
    expect(queues[0]).toHaveTextContent('researchActive9 of 8 × nvidia.com/gpu in use, 1 borrowed2 waiting, 3 admitted. Shares quota in cohort lab.');
    expect(queues[1]).toHaveTextContent('heldStoppedunknown of 4 × nvidia.com/gpu in use2 of unknown × amd.com/gpu in useIt is stopped. Unknown waiting, unknown admitted.');
    const waiting = within(screen.getByRole('list', { name: 'Waiting in a queue' })).getAllByRole('listitem');
    expect(waiting[0]).toHaveTextContent('ai/job-trainJob train waits in queue research (through the local queue team-a) for 4 × nvidia.com/gpunot enough quota');
    expect(waiting[2]).toHaveTextContent('waits in the local queue team-a for 4');
    expect(screen.queryByRole('button', { name: /^Show all/ })).not.toBeInTheDocument();
    expect(within(queues[0]!).getByText('Active').closest('.status-pill')).toHaveClass('healthy');
    expect(within(queues[1]!).getByText('Stopped').closest('.status-pill')).not.toHaveClass('healthy');
    expect(waiting[1]).toHaveTextContent('ai/barewaits for 1 × nvidia.com/gpuKueue has not given a reason yet.');
    fireEvent.click(screen.getByRole('button', { name: 'research' }));
    fireEvent.click(screen.getByRole('button', { name: 'ai/job-train' }));
    expect(onSelectResource.mock.calls.map(([target]) => target.name)).toEqual(['research', 'job-train']);
  });

  it('shows queues without waiting workloads, and waiting workloads without queues', async () => {
    const target = ref('ClusterQueue', 'research');
    const queue = { target, health: 'healthy' as const, statusLabel: 'Active', quotas: [], cohort: null, waiting: 0, admitted: 0, problem: null };
    show({ ...empty, queues: [queue] });
    expect(await screen.findByRole('list', { name: 'GPU queues' })).toBeInTheDocument();
    expect(screen.queryByRole('list', { name: 'Waiting in a queue' })).not.toBeInTheDocument();
    cleanup();

    const queued = Array.from({ length: 30 }, (_, i) => ({
      target: ref('Workload', `job-${i}`), owner: null, requests: { 'nvidia.com/gpu': 1 }, queue: 'team-a', clusterQueue: null, reason: null,
    }));
    show({ ...empty, queued });
    const list = await screen.findByRole('list', { name: 'Waiting in a queue' });
    expect(within(list).getAllByRole('listitem')).toHaveLength(5);
    fireEvent.click(screen.getByRole('button', { name: 'Show all 30 waiting workloads' }));
    expect(within(list).getAllByRole('listitem')).toHaveLength(30);
    fireEvent.click(screen.getByRole('button', { name: 'Show fewer waiting workloads' }));
    expect(within(list).getAllByRole('listitem')).toHaveLength(5);
  });

  it('shows what KEDA does with a workload', async () => {
    const scaler = {
      target: ref('ScaledObject', 'chat-scaler'),
      min: 0,
      idle: null,
      max: 4,
      pausedAt: null,
      pausedDirection: null,
      problem: null,
      triggers: ['prometheus', 'cron'],
    };
    const none = { total: 0, ready: 0, gpus: 0, nodes: [], runtimeClass: null, start: [] };
    const { onSelectResource } = show({
      ...empty,
      workloads: [
        workload('chat', { scaler: { ...scaler, state: 'idle' }, pods: none }),
        workload('asleep', {
          target: ref('Deployment', 'asleep'),
          health: 'info',
          scaler: { ...scaler, state: 'idle', pausedDirection: 'out' },
          pods: none,
        }),
        workload('busy', { scaler: { ...scaler, state: 'active', pausedDirection: 'in', problem: 'one trigger fails' } }),
        workload('still', { scaler: { ...scaler, state: 'paused', min: 2, idle: 1, pausedDirection: 'both' } }),
        workload('working', { scaler: { ...scaler, state: 'active' } }),
        workload('no-metric', {
          scaler: { ...scaler, state: 'notReady', min: 2, idle: 0, pausedDirection: 'out', problem: 'no such metric' },
        }),
        workload('stuck', { scaler: { ...scaler, state: 'notReady', pausedDirection: 'both' } }),
        workload('guess', { scaler: { ...scaler, state: 'fallback', pausedDirection: 'in' } }),
        workload('spare', { scaler: { ...scaler, state: 'fallback' } }),
        workload('new', { scaler: { ...scaler, state: 'unknown' } }),
        workload('held', { scaler: { ...scaler, state: 'paused', pausedAt: 1 } }),
        workload('broken', { scaler: { ...scaler, state: 'notReady', problem: 'no such target' }, pods: null }),
        workload('by-hand'),
      ],
    });
    const row = async (name: string) => (await screen.findByText(name)).closest('tr')!;
    expect(await row('chat')).toHaveTextContent('0 / 0Idle, 0-4 (KEDA)No Pods');
    const detail = 'ScaledObject chat-scaler can set 0 to 4 Pods, with prometheus, cron. No trigger asks for Pods now.';
    expect(screen.getByTitle(detail)).toBeInTheDocument();
    expect(await row('held')).toHaveTextContent('Paused, 0-4 (KEDA)');
    expect(screen.getByTitle(/It is paused and keeps 1 Pod\.$/)).toBeInTheDocument();
    expect(await row('broken')).toHaveTextContent('Not ready, 0-4 (KEDA)');
    expect(screen.getByTitle(/It is not ready, so it may not scale\. no such target$/)).toBeInTheDocument();
    expect(await row('by-hand')).not.toHaveTextContent('KEDA');
    const described = async (name: string) => within(await row(name)).getByRole('button', { name: /KEDA/ });
    for (const [name, text, title] of [
      ['asleep', 'No scale-out, 0-4 (KEDA)', /asks for Pods now\. Scaling out is paused, so it adds no Pods\.$/],
      ['busy', 'No scale-in, 0-4 (KEDA)', /as active\. Scaling in is paused, so it removes no Pods, except above 4\. one trigger fails$/],
      ['still', 'Paused, 1-4 (KEDA)', /cron\. Scaling in and out is paused, except to stay within 2 to 4 Pods\.$/],
      ['guess', 'Fallback, 0-4 (KEDA)', /removes no Pods, except above 4\.$/],
      ['working', 'Active, 0-4 (KEDA)', /as active\.$/],
      ['spare', 'Fallback, 0-4 (KEDA)', /KEDA uses its fallback\.$/],
      ['new', 'Unknown, 0-4 (KEDA)', /does not report yet/],
    ] as const) {
      expect(await described(name)).toHaveTextContent(text);
      expect(await described(name)).toHaveAttribute('title', expect.stringMatching(title));
      expect(await described(name)).not.toHaveClass('danger');
    }
    expect(await described('broken')).toHaveClass('danger');
    expect(await described('stuck')).toHaveAttribute(
      'title',
      expect.stringMatching(/It is not ready, so it may not scale\. Scaling in and out is paused/),
    );
    // A failure shows also if somebody paused a direction
    const failing = await described('no-metric');
    expect(failing).toHaveClass('danger');
    expect(failing).toHaveTextContent('Not ready, 0-4 (KEDA)');
    expect(failing).toHaveAttribute('title', expect.stringMatching(/adds no Pods, except below 2\. no such metric$/));

    // A Deployment at 0 is no AI service that is not ready
    expect(await card('AI services ready')).toHaveTextContent('12 / 12');

    fireEvent.keyDown(await described('chat'), { key: 'Enter' });
    expect(onSelectResource).not.toHaveBeenCalled();
    fireEvent.click(await described('chat'));
    expect(onSelectResource).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ name: 'chat-scaler' }));
  });

  it('does not offer free GPUs of a node that takes no new Pods', async () => {
    show({
      ...empty,
      nodes: [
        gpuNode({ target: ref('Node', 'down'), statusLabel: 'NotReady', acceptsPods: false }),
        gpuNode({ target: ref('Node', 'drained'), statusLabel: 'Ready,SchedulingDisabled', acceptsPods: false }),
      ],
    });
    expect(await screen.findByText('Node is not ready')).toBeInTheDocument();
    expect(screen.getByText('Node is cordoned')).toBeInTheDocument();
    expect(screen.queryByText('Available to Pods')).not.toBeInTheDocument();
  });

  it('reads live data only after the user turns it on', async () => {
    let enabled = false;
    const getGpuLive = vi.fn(async (contextId: string, generation: number) =>
      answer(contextId, generation, {
        enabled,
        nodes: enabled ? [{ node: 'gpu-1', exporter: 'gpu-operator/dcgm', gpus: [reading()], error: null }] : [],
      }),
    );
    const setGpuLive = vi.fn(async (_: string, on: boolean) => {
      enabled = on;
    });
    show({ ...empty, nodes: [gpuNode()] }, 'live', { getGpuLive, setGpuLive });

    fireEvent.click(await screen.findByRole('button', { name: 'Show live GPU data' }));
    const gpus = await screen.findByRole('list', { name: 'Live GPU data of gpu-1' });
    expect(setGpuLive).toHaveBeenCalledWith(context.id, true);
    expect(gpus).toHaveTextContent('GPU 0 ai/chat-0Memory23.2 of 24 GiBLoad97%Temperature61 °CPower319 W');

    fireEvent.click(screen.getByRole('button', { name: 'Turn off live data' }));
    expect(await screen.findByRole('button', { name: 'Show live GPU data' })).toBeInTheDocument();
    expect(screen.queryByRole('list', { name: 'Live GPU data of gpu-1' })).not.toBeInTheDocument();
  });

  it('says for each node why live data is missing, and names broken memory', async () => {
    const nodes = ['gpu-1', 'gpu-2', 'gpu-3'].map((name) => gpuNode({ target: ref('Node', name) }));
    const nothing = {
      memoryUsedMib: null,
      memoryTotalMib: null,
      loadPercent: null,
      temperatureCelsius: null,
      powerWatts: null,
    };
    show({ ...empty, nodes }, 'live', {
      getGpuLive: async (contextId, generation) =>
        answer(contextId, generation, {
          enabled: true,
          nodes: [
            { node: 'gpu-1', exporter: 'gpu-operator/dcgm', gpus: [reading({ ...nothing, repairFailed: true, lastErrorCode: 31 })], error: null },
            { node: 'gpu-2', exporter: 'gpu-operator/dcgm', gpus: [], error: forbidden },
          ],
        }),
    });
    const gpus = await screen.findByRole('list', { name: 'Live GPU data of gpu-1' });
    expect(gpus).toHaveTextContent('Memory--Load--Temperature--Power--');
    expect(gpus).toHaveTextContent('This GPU could not repair its memory.');
    expect(gpus).toHaveTextContent('Last driver error: XID 31.');
    expect(screen.getByText('No live data. access is forbidden')).toBeInTheDocument();
    expect(screen.getByText('No live data. WackOps found no NVIDIA DCGM exporter on this node.')).toBeInTheDocument();
  });

  it('shows temperature and power once for a GPU in partitions', async () => {
    const partition = (id: string) => ({
      id,
      name: `1g.10gb, ID ${id}`,
      memoryUsedMib: 1024,
      memoryTotalMib: 9728,
      loadPercent: 50,
      pods: [`ai/p${id}`],
    });
    const split = reading({ memoryUsedMib: null, loadPercent: null, pods: [], partitions: ['7', '8'].map(partition) });
    show({ ...empty, nodes: [gpuNode()] }, 'live', {
      getGpuLive: async (contextId, generation) =>
        answer(contextId, generation, {
          enabled: true,
          nodes: [{ node: 'gpu-1', exporter: 'gpu-operator/dcgm', gpus: [split], error: null }],
        }),
    });
    const gpus = await screen.findByRole('list', { name: 'Live GPU data of gpu-1' });
    expect(gpus).toHaveTextContent(
      'GPU 0 Temperature61 °CPower319 W1g.10gb, ID 7 ai/p7Memory1 of 9.5 GiBLoad50%1g.10gb, ID 8 ai/p8Memory1 of 9.5 GiBLoad50%',
    );
  });

  it('keeps live data off the screen when it can no longer be read', async () => {
    let state: RequestState = 'live';
    show({ ...empty, nodes: [gpuNode()] }, 'live', {
      getGpuLive: async (contextId, generation) =>
        answer(contextId, generation, {
          enabled: true,
          nodes: state === 'live' ? [{ node: 'gpu-1', exporter: 'gpu-operator/dcgm', gpus: [reading()], error: null }] : [],
        }, state),
    });
    await screen.findByRole('list', { name: 'Live GPU data of gpu-1' });
    state = 'offline';
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(await screen.findByText('No live data. access is forbidden')).toBeInTheDocument();
    expect(screen.queryByText('61 °C')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Turn off live data' })).toBeInTheDocument();
  });

  it('shows nodes with a problem first and the rest on request', async () => {
    const healthy = Array.from({ length: 14 }, (_, i) => gpuNode({ target: ref('Node', `gpu-${i}`) }));
    show({ ...empty, nodes: [...healthy, gpuNode({ target: ref('Node', 'broken'), slots: [] })] });
    const names = () =>
      screen.getAllByRole('region', { name: /^GPU node/ }).map((n) => n.getAttribute('aria-label'));
    await screen.findByRole('region', { name: 'GPU node broken' });
    expect(names()).toHaveLength(12);
    expect(names()[0]).toBe('GPU node broken');
    fireEvent.click(screen.getByRole('button', { name: 'Show all 15 GPU nodes' }));
    expect(names()).toHaveLength(15);
  });

  it('keeps the data during a refresh and drops the late answer of another cluster', async () => {
    const answers: Array<() => void> = [];
    setApiClientForTesting({
      getGpuLive: async (contextId, generation) => answer(contextId, generation, noLive),
      getGpuOverview: (contextId, generation, scope) =>
        new Promise((resolve) => {
          const data = { ...empty, workloads: [workload(`model-${contextId}-${generation}`)] };
          answers.push(() =>
            resolve({ contextId, generation, scope, state: 'live', data, lastSuccessAt: null, error: null, durationMs: 1 }),
          );
        }),
    } as Partial<WackOpsApi> as WackOpsApi);
    const view = (id: string, generation: number) => (
      <GpuAiView
        context={{ ...context, id }}
        generation={generation}
        scope={allNamespaces}
        onSelectResource={vi.fn()}
        onNavigate={vi.fn()}
      />
    );
    const { rerender } = render(view('a', 1));
    await act(async () => answers[0]!());
    expect(screen.getByText('model-a-1')).toBeInTheDocument();

    rerender(view('a', 2));
    expect(screen.getByText('model-a-1')).toBeInTheDocument();
    rerender(view('b', 3));
    expect(screen.queryByText('model-a-1')).not.toBeInTheDocument();
    await act(async () => answers[2]!());
    await act(async () => answers[1]!());
    expect(screen.getByText('model-b-3')).toBeInTheDocument();
    expect(screen.queryByText('model-a-2')).not.toBeInTheDocument();
  });

  it('names shares, partitions and GPUs that Kubernetes cannot use', async () => {
    show({
      ...empty,
      totals: { allocatable: 9, requested: 2, largestFree: 0, freeShares: 7 },
      nodes: [
        gpuNode({
          target: ref('Node', 'shared'),
          gpuCount: 1,
          sharing: 'timeSlicing',
          slots: [{ resource: 'nvidia.com/gpu', unit: 'share', capacity: 4, allocatable: 4, requested: 0, isDevice: false }],
        }),
        gpuNode({
          target: ref('Node', 'mig'),
          sharing: 'mig',
          slots: [{ resource: 'nvidia.com/mig-1g.10gb', unit: 'partition', capacity: 7, allocatable: 5, requested: 2, isDevice: false }],
        }),
        gpuNode({ target: ref('Node', 'unplugged'), sharing: null, slots: [] }),
      ],
    });
    expect(await card('GPUs and parts in use')).toHaveTextContent('7 parts free');
    const node = async (name: string) => within(await screen.findByRole('region', { name: `GPU node ${name}` }));
    expect((await node('shared')).getByText('Time-slicing, 4 shares of 1 GPU.')).toBeInTheDocument();
    expect((await node('mig')).getByText('3 × 1g.10gb free')).toBeInTheDocument();
    expect((await node('mig')).getByText('2 × 1g.10gb not offered to new Pods')).toBeInTheDocument();
    expect((await node('unplugged')).getByText(/Kubernetes does not offer it to new Pods/)).toBeInTheDocument();
  });

  it('still shows who holds the GPUs when the device plugin is down', async () => {
    show({
      ...empty,
      totals: { allocatable: 0, requested: 1, largestFree: 0, freeShares: 0 },
      nodes: [
        gpuNode({
          slots: [{ resource: 'nvidia.com/gpu', unit: 'gpu', capacity: 0, allocatable: 0, requested: 1, isDevice: false }],
          pods: [gpuPod('trainer')],
        }),
      ],
    });
    expect(await card('GPUs in use')).toHaveTextContent('1 / 0Held, but no longer offered to new Pods');
    const node = within(screen.getByRole('region', { name: 'GPU node gpu-1' }));
    expect(node.getByText('trainer')).toBeInTheDocument();
    expect(node.getByText(/Check its device plugin or DRA driver/)).toBeInTheDocument();
  });

  it('says what is free on a node with whole and split GPUs', async () => {
    show({
      ...empty,
      nodes: [
        gpuNode({
          slots: [
            { resource: 'gpu.example.com/partition', unit: 'partition', capacity: 8, allocatable: 8, requested: 2, isDevice: true },
            { resource: 'nvidia.com/gpu', unit: 'gpu', capacity: 2, allocatable: 2, requested: 1, isDevice: false },
          ],
        }),
      ],
    });
    const node = within(await screen.findByRole('region', { name: 'GPU node gpu-1' }));
    expect(node.getByText('6 partitions free')).toBeInTheDocument();
    expect(node.getByText('1 GPU free')).toBeInTheDocument();
  });

  it('shows a GPU that two Pods share through DRA once, and names it', async () => {
    const shared = { claims: { both: 1 }, devices: [{ name: 'gpu-0', resource: 'nvidia.com/gpu', claim: 'both', otherPods: 1, isTainted: true }] };
    show({
      ...empty,
      totals: { allocatable: 3, requested: 1, largestFree: 2, freeShares: 0 },
      nodes: [
        gpuNode({
          sharing: null,
          slots: [{ resource: 'nvidia.com/gpu', unit: 'gpu', capacity: 4, allocatable: 3, requested: 1, isDevice: true }],
          pods: [gpuPod('chat-a', { ...shared, ready: false }), gpuPod('chat-b', { ...shared, ready: false }), gpuPod('healthy', { ...shared, claims: { own: 1 } })],
        }),
      ],
    });
    expect(await card('GPUs in use')).toHaveTextContent('1 / 3Up to 2 free on one node');
    expect(await card('Held but not ready')).toHaveTextContent('1By 2 Pods');
    const node = within(screen.getByRole('region', { name: 'GPU node gpu-1' }));
    const tile = node.getByRole('button', { name: /chat-a/ });
    expect(tile).toHaveTextContent('1 GPU, shared');
    expect(tile.title).toContain('gpu-0 (tainted), shared with 1 other Pod');
    expect(node.getByRole('button', { name: /healthy/ })).toHaveTextContent('Tainted GPU · 1 GPU');
    expect(node.getByText('2 free')).toBeInTheDocument();
    expect(node.getByText('A taint keeps new Pods away')).toBeInTheDocument();
  });

  it('does not say that a node offers nothing if it could not read that', async () => {
    show({
      ...empty,
      totals: null,
      nodes: [gpuNode({ devicesUnknown: true, slots: [{ resource: 'nvidia.com/gpu', unit: 'gpu', capacity: 0, allocatable: 0, requested: null, isDevice: false }], pods: [gpuPod('chat')] })],
    });
    const node = within(await screen.findByRole('region', { name: 'GPU node gpu-1' }));
    expect(node.getByText(/Its ResourceSlices could not be read/)).toBeInTheDocument();
    expect(node.queryByText(/does not offer it to new Pods/)).not.toBeInTheDocument();
    expect(await card('GPUs in use')).toHaveTextContent('--Not known what every node offers');
  });
});

describe('describeStart', () => {
  const step = (changes: Partial<StartStep>): StartStep => ({
    kind: 'modelFiles',
    container: 'copy',
    state: 'done',
    seconds: 67,
    exitCode: null,
    ...changes,
  });
  const load = (changes: Partial<StartStep>) => step({ kind: 'load', container: 'server', ...changes });

  it.each<[string | null, StartStep[]]>([
    ['1m 10s model files + 20s until ready', [step({}), step({ seconds: 3 }), load({ seconds: 20 })]],
    ['copy failed (exit code 22)', [step({ state: 'failed', exitCode: 22 }), load({ state: 'waiting' })]],
    ['copy runs for 45s', [step({ state: 'running', seconds: 45 }), load({ state: 'waiting' })]],
    ['Not ready yet for 1h 2m', [step({}), load({ state: 'running', seconds: 3725 })]],
    ['Not ready yet for 5s, last exit code 137', [load({ state: 'running', seconds: 5, exitCode: 137 })]],
    ['Stopped being ready 1m 0s ago', [step({}), load({ state: 'lostReady', seconds: 60 })]],
    ['Waiting to start', [load({ state: 'waiting', seconds: null })]],
    [null, [load({ seconds: null })]],
    [null, []],
  ])('says %s', (text, start) => {
    expect(describeStart(start)).toBe(text);
  });
});
