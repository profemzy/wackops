import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { resetApiClient, setApiClientForTesting, type WackOpsApi } from '@/api/client';
import { describeStart, GpuAiView } from '@/views/GpuAiView';
import type {
  ContextInfo,
  GpuNode,
  GpuOverview,
  GpuPod,
  GpuWorkload,
  NamespaceScope,
  RequestState,
  ResourceRef,
  StartStep,
} from '@/types/ipc';

const context = { id: 'ctx', name: 'Cluster' } as ContextInfo;
const allNamespaces: NamespaceScope = { kind: 'allNamespaces' };

function ref(kind: string, name: string): ResourceRef {
  return {
    contextId: 'ctx',
    apiVersion: 'v1',
    kind,
    plural: `${kind.toLowerCase()}s`,
    namespace: kind === 'Node' ? null : 'ai',
    name,
    uid: `uid-${name}`,
    resourceVersion: '1',
  };
}

function gpuPod(name: string, changes: Partial<GpuPod> = {}): GpuPod {
  return {
    target: ref('Pod', name),
    service: null,
    gpus: 1,
    requests: { 'nvidia.com/gpu': 1 },
    ready: true,
    health: 'healthy',
    statusLabel: 'Running',
    unscheduledReason: null,
    ...changes,
  };
}

function gpuNode(changes: Partial<GpuNode> = {}): GpuNode {
  return {
    target: ref('Node', 'gpu-1'),
    health: 'healthy',
    statusLabel: 'Ready',
    acceptsPods: true,
    model: 'NVIDIA A100',
    family: 'ampere',
    memoryMib: 24564,
    driverVersion: null,
    cudaVersion: null,
    gpuCount: 4,
    sharing: 'exclusive',
    slots: [{ resource: 'nvidia.com/gpu', unit: 'gpu', capacity: 4, allocatable: 4, requested: 2 }],
    pods: [],
    platform: [],
    ...changes,
  };
}

const empty: GpuOverview = {
  totals: { allocatable: 0, requested: 0, largestFree: 0, freeShares: 0 },
  nodes: [],
  waiting: [],
  workloads: [],
  podsComplete: true,
  servicesComplete: true,
  unread: [],
};

const forbidden = {
  code: 'FORBIDDEN',
  message: 'access is forbidden',
  httpStatus: 403,
  retryable: false,
  nextStep: null,
  correlationId: 'c',
};

function workload(name: string, changes: Partial<GpuWorkload> = {}): GpuWorkload {
  return {
    target: ref('InferenceService', name),
    health: 'healthy',
    statusLabel: 'Ready',
    server: 'vLLM',
    loadFailure: null,
    pods: { total: 1, ready: 1, gpus: 1, nodes: ['gpu-1'], runtimeClass: null, start: [] },
    ...changes,
  };
}

function show(data: GpuOverview | null, state: RequestState = 'live') {
  setApiClientForTesting({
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
        gpuNode({ slots: [{ resource: 'nvidia.com/gpu', unit: 'gpu', capacity: 4, allocatable: 4, requested: null }] }),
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
          slots: [{ resource: 'nvidia.com/gpu', unit: 'share', capacity: 4, allocatable: 4, requested: 0 }],
        }),
        gpuNode({
          target: ref('Node', 'mig'),
          sharing: 'mig',
          slots: [{ resource: 'nvidia.com/mig-1g.10gb', unit: 'partition', capacity: 7, allocatable: 5, requested: 2 }],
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
          slots: [{ resource: 'nvidia.com/gpu', unit: 'gpu', capacity: 0, allocatable: 0, requested: 1 }],
          pods: [gpuPod('trainer')],
        }),
      ],
    });
    expect(await card('GPUs in use')).toHaveTextContent('1 / 0Held, but no longer offered to new Pods');
    const node = within(screen.getByRole('region', { name: 'GPU node gpu-1' }));
    expect(node.getByText('trainer')).toBeInTheDocument();
    expect(node.getByText(/Check the device plugin/)).toBeInTheDocument();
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
