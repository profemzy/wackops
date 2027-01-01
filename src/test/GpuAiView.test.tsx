import { afterEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, within } from '@testing-library/react';
import { resetApiClient, setApiClientForTesting, type WackOpsApi } from '@/api/client';
import { describeStart, GpuAiView } from '@/views/GpuAiView';
import type {
  ContextInfo,
  GpuNode,
  GpuOverview,
  GpuPod,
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
    model: 'NVIDIA A100',
    family: 'ampere',
    memoryMib: 24564,
    driverVersion: null,
    cudaVersion: null,
    gpuCount: 4,
    sharing: 'exclusive',
    slots: [{ resource: 'nvidia.com/gpu', capacity: 4, allocatable: 4, requested: 2 }],
    pods: [],
    platform: [],
    ...changes,
  };
}

const empty: GpuOverview = {
  totals: { allocatable: 0, requested: 0, largestFree: 0 },
  nodes: [],
  waiting: [],
  workloads: [],
  unread: [],
};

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
  return (await screen.findByText(label)).closest<HTMLElement>('.card')!;
}

afterEach(resetApiClient);

describe('GPU & AI view', () => {
  it('shows who holds each GPU, what is free and which Pods waste or wait for one', async () => {
    const { onSelectResource } = show({
      ...empty,
      totals: { allocatable: 4, requested: 2, largestFree: 2 },
      nodes: [
        gpuNode({
          pods: [
            gpuPod('chat-predictor-0', { service: 'chat' }),
            gpuPod('trainer', { ready: false, health: 'danger', statusLabel: 'CrashLoopBackOff' }),
          ],
        }),
      ],
      waiting: [gpuPod('big-job', { gpus: 4, ready: false, unscheduledReason: '0/2 nodes are available' })],
    });

    const inUse = await card('GPUs in use');
    expect(inUse).toHaveTextContent('2 / 4');
    expect(inUse).toHaveTextContent('A new Pod can get up to 2');
    expect(await card('Held but not ready')).toHaveTextContent('1 Pod starting or failing');
    const node = screen.getByRole('region', { name: 'GPU node gpu-1' });
    expect(within(node).getByText('2 free')).toBeInTheDocument();
    expect(within(node).getByText('CrashLoopBackOff · 1 GPU')).toBeInTheDocument();
    expect(within(node).getByText('24 GiB memory each')).toBeInTheDocument();
    expect(screen.getByText('0/2 nodes are available')).toBeInTheDocument();

    fireEvent.click(within(node).getByText('chat'));
    expect(onSelectResource).toHaveBeenCalledWith(expect.objectContaining({ name: 'chat-predictor-0' }));
  });

  it('never shows a number for what it could not read', async () => {
    const error = {
      code: 'FORBIDDEN',
      message: 'pods is forbidden',
      httpStatus: 403,
      retryable: false,
      nextStep: null,
      correlationId: 'c',
    };
    show({
      ...empty,
      totals: { allocatable: 4, requested: null, largestFree: null },
      nodes: [
        gpuNode({ slots: [{ resource: 'nvidia.com/gpu', capacity: 4, allocatable: 4, requested: null }] }),
      ],
      unread: [{ resource: 'Pods in other namespaces', error }],
    });
    expect(await card('GPUs in use')).toHaveTextContent('-- / 4');
    expect(await card('Held but not ready')).toHaveTextContent('--');
    expect(await card('Waiting for a GPU')).toHaveTextContent('--');
    expect(screen.getByText('Use by other Pods is unknown')).toBeInTheDocument();
    expect(screen.getByText(/pods is forbidden/)).toBeInTheDocument();
  });

  it('explains a cluster without GPUs instead of showing empty numbers', async () => {
    const { onNavigate } = show(empty);
    expect(await screen.findByText('No GPUs in this cluster')).toBeInTheDocument();
    expect(screen.queryByText('GPUs in use')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Open Nodes' }));
    expect(onNavigate).toHaveBeenCalledWith('nodes');
  });

  it('does not claim that there are no GPUs while the cluster is unreachable', async () => {
    show(null, 'offline');
    expect(await screen.findByText(/Cluster unreachable/)).toBeInTheDocument();
    expect(screen.queryByText('No GPUs in this cluster')).not.toBeInTheDocument();
    expect(await card('GPUs in use')).toHaveTextContent('--');
  });

  it('names shares, partitions and GPUs that Kubernetes cannot use', async () => {
    show({
      ...empty,
      totals: { allocatable: 9, requested: 0, largestFree: 4 },
      nodes: [
        gpuNode({
          target: ref('Node', 'shared'),
          gpuCount: 1,
          sharing: 'timeSlicing',
          slots: [{ resource: 'nvidia.com/gpu', capacity: 4, allocatable: 4, requested: 0 }],
        }),
        gpuNode({
          target: ref('Node', 'mig'),
          sharing: 'mig',
          slots: [{ resource: 'nvidia.com/mig-1g.10gb', capacity: 7, allocatable: 5, requested: 2 }],
        }),
        gpuNode({ target: ref('Node', 'unplugged'), sharing: null, slots: [] }),
      ],
    });
    const node = async (name: string) => within(await screen.findByRole('region', { name: `GPU node ${name}` }));
    expect((await node('shared')).getByText('Time-slicing, 4 shares of 1 GPU.')).toBeInTheDocument();
    expect((await node('mig')).getByText('3 × 1g.10gb free')).toBeInTheDocument();
    expect((await node('mig')).getByText('2 × 1g.10gb not usable')).toBeInTheDocument();
    expect((await node('unplugged')).getByText(/Kubernetes does not offer it to Pods/)).toBeInTheDocument();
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
    ['Waiting to start', [load({ state: 'waiting', seconds: null })]],
    [null, [load({ seconds: null })]],
    [null, []],
  ])('says %s', (text, start) => {
    expect(describeStart(start)).toBe(text);
  });
});
