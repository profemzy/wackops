import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { resetApiClient, setApiClientForTesting, type WackOpsApi } from '@/api/client';
import { GpuDetailsCard } from '@/components/inspector/GpuDetailsCard';
import type { GpuDetails, GpuPodDetails, GpuReading, ResourceDetail, ResourceRef } from '@/types/ipc';
import { answer, forbidden, gpuNode, gpuPod, reading, ref } from './gpuFixtures';

const nothing: GpuDetails = { node: null, pod: null, unread: [] };

function podDetails(changes: Partial<GpuPodDetails> = {}): GpuPodDetails {
  return { pod: gpuPod('chat-0'), server: 'vLLM', runtimeClass: 'nvidia', start: [], ...changes };
}

function detailOf(target: ResourceRef): ResourceDetail {
  return { summary: { resourceRef: target }, usesGpu: true } as ResourceDetail;
}

function show(target: ResourceRef, details: GpuDetails | null, gpus?: GpuReading[]) {
  const getGpuLive = vi.fn(async (contextId: string, generation: number, node: string | null) =>
    answer(contextId, generation, {
      enabled: gpus !== undefined,
      nodes: gpus ? [{ node: node!, exporter: 'gpu-operator/dcgm', gpus, error: null }] : [],
    }),
  );
  const getGpuDetails = vi.fn(async (_: ResourceRef, generation: number) =>
    answer('ctx', generation, details, details ? 'live' : 'unauthorized'),
  );
  setApiClientForTesting({ getGpuLive, getGpuDetails } as Partial<WackOpsApi> as WackOpsApi);
  const onSelect = vi.fn();
  const card = (detail: ResourceDetail) => <GpuDetailsCard detail={detail} generation={1} onSelect={onSelect} />;
  const { rerender } = render(card(detailOf(target)));
  return { onSelect, getGpuLive, getGpuDetails, readAgain: () => rerender(card(detailOf(target))) };
}

async function loadedCard() {
  await waitFor(() => expect(screen.queryByText('Reading GPU details...')).not.toBeInTheDocument());
  return screen.getByRole('region', { name: 'GPU' });
}

afterEach(resetApiClient);

describe('GPU card in the details', () => {
  it('shows the hardware of a node, who holds it and only its own live data', async () => {
    const holder = gpuPod('chat-0');
    const node = gpuNode({ pods: [holder], driverVersion: '580.95.05' });
    const { onSelect, getGpuLive } = show(node.target, { ...nothing, node }, [reading()]);

    const card = await loadedCard();
    expect(card).toHaveTextContent('NVIDIA A1004 GPUs24 GiB memory eachDriver 580.95.05');
    expect(card).toHaveTextContent('2 freeAvailable to Pods');
    expect(await screen.findByRole('list', { name: 'Live GPU data of gpu-1' })).toHaveTextContent('Load97%');
    expect(getGpuLive).toHaveBeenCalledWith('ctx', 1, 'gpu-1');
    fireEvent.click(screen.getByRole('button', { name: /chat-0/ }));
    expect(onSelect).toHaveBeenCalledWith(holder.target);
  });

  it('shows what a Pod holds, where, and only the live data of its own GPU', async () => {
    const pod = podDetails({
      pod: gpuPod('chat-0', { service: 'chat' }),
      start: [{ kind: 'load', container: 'main', state: 'done', seconds: 95, exitCode: null }],
    });
    const gpus = [reading(), reading({ id: 'GPU-b', name: 'GPU 1', pods: ['ai/other'] })];
    const { onSelect } = show(ref('Pod', 'chat-0'), { ...nothing, node: gpuNode(), pod }, gpus);

    const card = await loadedCard();
    expect(card).toHaveTextContent('1 GPU · NVIDIA A10024 GiB memory each');
    expect(card).not.toHaveTextContent('4 GPUs');
    expect(card).toHaveTextContent('AI servervLLMAI servicechatRuntime classnvidia');
    expect(card).toHaveTextContent('Last start1m 35s until ready');
    const live = await screen.findByRole('list', { name: 'Live GPU data of ai/chat-0' });
    expect(live).toHaveTextContent('GPU 0');
    expect(live).not.toHaveTextContent('GPU 1');
    fireEvent.click(screen.getByRole('button', { name: 'gpu-1' }));
    expect(onSelect).toHaveBeenCalledWith(gpuNode().target);
  });

  it('does not show the GPUs of others when the exporter names no Pod', async () => {
    show(ref('Pod', 'chat-0'), { ...nothing, node: gpuNode(), pod: podDetails() }, [reading({ pods: [] })]);
    expect(await screen.findByText(/does not say which GPU this Pod uses/)).toBeInTheDocument();
    expect(screen.queryByText('97%')).not.toBeInTheDocument();
  });

  it('does not give a Pod the memory and the load of the whole GPU that it shares', async () => {
    const slot = { resource: 'nvidia.com/gpu', unit: 'share' as const, capacity: 4, allocatable: 4, requested: null, isDevice: false };
    const node = gpuNode({ sharing: 'mps', slots: [slot] });
    show(ref('Pod', 'chat-0'), { ...nothing, node, pod: podDetails() }, [reading()]);
    const card = await loadedCard();
    expect(card).toHaveTextContent('1 share · NVIDIA A10024 GiB memory per whole GPU');
    expect(await screen.findByText(/Other Pods can use this too/)).toBeInTheDocument();
  });

  it('says that a partition is shared if its name says so', async () => {
    const resource = 'nvidia.com/mig-1g.10gb.shared';
    const slot = { resource, unit: 'partition' as const, capacity: 4, allocatable: 4, requested: null, isDevice: false };
    const pod = podDetails({ pod: gpuPod('chat-0', { requests: { [resource]: 1 } }) });
    show(ref('Pod', 'chat-0'), { ...nothing, node: gpuNode({ sharing: 'mig', slots: [slot] }), pod }, [reading()]);
    expect(await screen.findByText(/Other Pods can use this too/)).toBeInTheDocument();
  });

  it('names the claims and the GPUs that DRA gave to a Pod', async () => {
    const device = (name: string, claim: string, otherPods: number, isTainted = false) => ({ name, resource: 'nvidia.com/gpu', claim, otherPods, isTainted });
    const devices = [device('gpu-0', 'chat-gpus', 2), device('gpu-3', 'chat-gpus', 2), device('gpu-5', 'own', 0, true)];
    const pod = podDetails({
      pod: gpuPod('chat-0', { gpus: 3, requests: { 'nvidia.com/gpu': 3 }, claims: { 'chat-gpus': 2, own: 1 }, devices }),
    });
    show(ref('Pod', 'chat-0'), { ...nothing, node: gpuNode({ sharing: null }), pod }, [reading()]);
    const card = await loadedCard();
    expect(card).toHaveTextContent('3 GPUs · NVIDIA A100');
    expect(card).toHaveTextContent('Claim 1chat-gpusGPU names 1gpu-0, gpu-3, shared with 2 other Pods');
    expect(card).toHaveTextContent('Claim 2ownGPU names 2gpu-5 (tainted)');
    expect(card).toHaveTextContent('A taint keeps new Pods away from a GPU of this Pod');
    expect(card).not.toHaveTextContent('Not reported');
    expect(await screen.findByText(/Other Pods can use this too/)).toBeInTheDocument();
  });

  it('points to the DRA driver if that no longer offers the GPU of a Pod', async () => {
    const resource = 'nvidia.com/gpu';
    const devices = [{ name: 'gpu-0', resource, claim: 'own', otherPods: 0, isTainted: false }];
    const slot = { resource, unit: 'gpu' as const, capacity: 1, allocatable: 0, requested: 1, isDevice: true };
    const pod = podDetails({ pod: gpuPod('chat-0', { claims: { own: 1 }, devices }) });
    show(ref('Pod', 'chat-0'), { ...nothing, node: gpuNode({ sharing: null, slots: [slot] }), pod });
    expect(await loadedCard()).toHaveTextContent('Check the DRA driver.');
  });

  it('says what it could not read instead of hiding that a Pod may have a GPU', async () => {
    show(ref('Pod', 'chat-0'), { ...nothing, unread: [{ resource: 'ResourceClaims', error: forbidden }] });
    expect(await screen.findByText('ResourceClaims could not be read. access is forbidden')).toBeInTheDocument();
  });

  it('gives the memory of the whole GPU for a DRA partition of an unknown size', async () => {
    const resource = 'gpu.example.com/partition';
    const slot = { resource, unit: 'partition' as const, capacity: 8, allocatable: 8, requested: null, isDevice: false };
    const pod = podDetails({ pod: gpuPod('chat-0', { requests: { [resource]: 1 } }) });
    show(ref('Pod', 'chat-0'), { ...nothing, node: gpuNode({ sharing: null, slots: [slot] }), pod });
    expect(await loadedCard()).toHaveTextContent('1 partition · NVIDIA A10024 GiB memory per whole GPU');
  });

  it('names the partition of a Pod, and warns if its node no longer offers it', async () => {
    const requests = { 'nvidia.com/mig-1g.10gb': 1 };
    const slot = { resource: 'nvidia.com/mig-1g.10gb', unit: 'partition' as const, capacity: 7, allocatable: 0, requested: null, isDevice: false };
    const pod = podDetails({ pod: gpuPod('chat-0', { requests }) });
    show(ref('Pod', 'chat-0'), { ...nothing, node: gpuNode({ sharing: 'mig', slots: [slot] }), pod });
    const card = await loadedCard();
    expect(card).toHaveTextContent('1 partition (1g.10gb) · NVIDIA A10024 GiB memory per whole GPU');
    expect(card).toHaveTextContent('does not offer this to new Pods any more');
  });

  it('keeps the live data switch in place, so that it can be turned back', async () => {
    let enabled = false;
    setApiClientForTesting({
      getGpuDetails: async (_, generation) => answer('ctx', generation, { ...nothing, node: gpuNode() }),
      getGpuLive: async (contextId, generation) =>
        answer(contextId, generation, {
          enabled,
          nodes: enabled ? [{ node: 'gpu-1', exporter: 'gpu-operator/dcgm', gpus: [reading()], error: null }] : [],
        }),
      setGpuLive: async (_, on) => {
        enabled = on;
      },
    } as Partial<WackOpsApi> as WackOpsApi);
    render(<GpuDetailsCard detail={detailOf(ref('Node', 'gpu-1'))} generation={1} onSelect={() => {}} />);
    const button = await screen.findByRole('button', { name: 'Show live GPU data' });
    button.focus();
    fireEvent.click(button);
    expect(await screen.findByRole('list', { name: 'Live GPU data of gpu-1' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Turn off live data' })).toHaveFocus();
  });

  it('ignores a late answer, and reads once for a new generation', async () => {
    const answers: ((model: string) => void)[] = [];
    const getGpuDetails = vi.fn(
      (_: ResourceRef, generation: number) =>
        new Promise<ReturnType<typeof answer<GpuDetails>>>((resolve) => {
          answers.push((model) => resolve(answer('ctx', generation, { ...nothing, node: gpuNode({ model }) })));
        }),
    );
    const getGpuLive = async (contextId: string, generation: number) =>
      answer(contextId, generation, { enabled: false, nodes: [] });
    setApiClientForTesting({ getGpuDetails, getGpuLive } as Partial<WackOpsApi> as WackOpsApi);
    const before = detailOf(ref('Node', 'gpu-1'));
    const { rerender } = render(<GpuDetailsCard detail={before} generation={1} onSelect={() => {}} />);
    rerender(<GpuDetailsCard detail={before} generation={2} onSelect={() => {}} />);
    expect(getGpuDetails).toHaveBeenCalledTimes(1);
    rerender(<GpuDetailsCard detail={detailOf(ref('Node', 'gpu-1'))} generation={2} onSelect={() => {}} />);
    await act(async () => answers[1]!('New model'));
    await act(async () => answers[0]!('Old model'));
    expect(screen.getByText('New model')).toBeInTheDocument();
  });

  it('explains a Pod that waits, by the names that Kubernetes uses', async () => {
    const waiting = gpuPod('train-0', {
      gpus: 2,
      requests: { 'nvidia.com/mig-1g.10gb': 2 },
      ready: false,
      unscheduledReason: '0/4 nodes are available',
    });
    const { getGpuLive } = show(waiting.target, { ...nothing, pod: podDetails({ pod: waiting, server: null }) });
    const card = await loadedCard();
    expect(card).toHaveTextContent('2 × nvidia.com/mig-1g.10gb');
    expect(card).toHaveTextContent('Waiting for a node. 0/4 nodes are available');
    expect(getGpuLive).not.toHaveBeenCalled();
  });

  it('calls an AI server without a GPU request what it is', async () => {
    const pod = gpuPod('cpu-0', { gpus: 0, requests: {} });
    show(pod.target, { ...nothing, pod: podDetails({ pod, server: 'Ollama', runtimeClass: null }) });
    expect(await screen.findByRole('region', { name: 'AI server' })).toHaveTextContent('Ollama');
    expect(screen.queryByRole('region', { name: 'GPU' })).not.toBeInTheDocument();
  });

  it('says what could not be read, and reads again together with the details', async () => {
    const unread = [{ resource: 'Node gpu-1', error: forbidden }];
    const { getGpuDetails, readAgain } = show(ref('Pod', 'chat-0'), { ...nothing, pod: podDetails(), unread });
    expect(await screen.findByText('Node gpu-1 could not be read. access is forbidden')).toBeInTheDocument();
    await act(async () => readAgain());
    expect(getGpuDetails).toHaveBeenCalledTimes(2);

    show(ref('Node', 'gpu-1'), null);
    expect(await screen.findByText('GPU details could not be read. access is forbidden')).toBeInTheDocument();
  });
});
