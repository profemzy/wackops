import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { resetApiClient, setApiClientForTesting, type WackOpsApi } from '@/api/client';
import { DependencyMapView } from '@/views/DependencyMapView';
import type { BlastRadius, ContextInfo, DependencyGraph, GraphNode, SimulatedChange } from '@/types/ipc';
import { answer } from './gpuFixtures';

function mapped(kind: string, name: string): GraphNode {
  const status = { health: 'healthy' as const, statusLabel: 'Ready', x: 0, y: 0 };
  return { uid: `${kind}-${name}`, kind, name, namespace: 'shop', ...status } as GraphNode;
}

const edge = (source: GraphNode, target: GraphNode) => ({
  id: `${source.uid}-${target.uid}`,
  sourceUid: source.uid,
  targetUid: target.uid,
  sourceLabel: `${source.kind}/${source.name}`,
  targetLabel: `${target.kind}/${target.name}`,
  sourceKind: source.kind,
  targetKind: target.kind,
  edgeKind: 'ownerRef' as const,
  provenanceField: 'field',
  provenanceDetail: 'detail',
});

const [api, pod, service, other] = [
  mapped('Deployment', 'api'),
  mapped('Pod', 'api-1'),
  mapped('Service', 'web'),
  mapped('Service', 'other'),
];
const graph = {
  contextId: 'ctx',
  scope: { kind: 'allNamespaces' },
  nodes: [api, pod, service, other],
  edges: [edge(api, pod), edge(service, pod), edge(other, pod)],
  unread: [],
  layoutMs: 1,
} as unknown as DependencyGraph;

function affects(node: GraphNode, effect: string, isLoss: boolean) {
  const { uid, kind, name, namespace } = node;
  const rest = { contextId: 'ctx', apiVersion: 'v1', plural: '', resourceVersion: null };
  return { resource: { ...rest, uid, kind, name, namespace }, effect, isLoss };
}

const stopped: BlastRadius = {
  facts: ['Stops 1 running Pod.'],
  warnings: [],
  affected: [
    affects(service, 'Has no ready Pods left.', true),
    affects(pod, 'Stops.', true),
    affects(mapped('HorizontalPodAutoscaler', 'api'), 'Stops scaling.', false),
  ],
  unread: [],
  namespace: 'shop',
};

async function show(simulateChange: WackOpsApi['simulateChange']) {
  const onSelectResource = vi.fn();
  const getDependencyGraph = async () => answer('ctx', 1, graph);
  setApiClientForTesting({ getDependencyGraph, simulateChange } as unknown as WackOpsApi);
  const context = { id: 'ctx' } as ContextInfo;
  render(
    <DependencyMapView
      context={context}
      generation={1}
      scope={{ kind: 'allNamespaces' }}
      onSelectResource={onSelectResource}
    />,
  );
  fireEvent.click(await screen.findByRole('button', { name: /^Deployment api in shop/ }));
  return onSelectResource;
}

const button = (name: RegExp | string) => screen.getByRole('button', { name });

describe('simulating a change in the Dependency Map', () => {
  afterEach(() => resetApiClient());

  it('marks what the change affects, and lists what the map does not show', async () => {
    const simulateChange = vi.fn(async () => stopped);
    const onSelectResource = await show(simulateChange);
    expect(simulateChange).not.toHaveBeenCalled();
    expect(screen.getByText(/Nothing changes in the cluster/)).toBeInTheDocument();

    fireEvent.click(button('Scale to 0'));
    expect(await screen.findByText('Stops 1 running Pod.')).toBeInTheDocument();
    expect(simulateChange).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ contextId: 'ctx', uid: 'Deployment-api', plural: 'deployments', apiVersion: 'apps/v1' }),
      'scaleToZero',
    );
    expect(button('Scale to 0')).toHaveAttribute('aria-pressed', 'true');
    const marked = button(/^Service web .*In the simulation: Has no ready Pods left\./);
    expect(marked).toHaveAttribute('opacity', '1');
    expect(marked.querySelector('svg')).not.toBeNull();
    expect(button(/^Service other in shop, Ready$/)).toHaveAttribute('opacity', '0.35');
    expect(screen.getByText(/Marked on the map: 2 of 3 affected objects\. A filter hides/)).toBeInTheDocument();
    fireEvent.click(button('HorizontalPodAutoscaler/api'));
    expect(onSelectResource).toHaveBeenCalledWith(expect.objectContaining({ kind: 'HorizontalPodAutoscaler' }));

    const lines = [...document.querySelectorAll('path[stroke-opacity]')];
    const strong = lines.filter((line) => line.getAttribute('stroke-opacity') === '0.96');
    expect([lines.length, strong.length]).toEqual([3, 2]);

    fireEvent.click(button('Node List'));
    const row = screen.getByText('web').closest('button')!;
    expect(within(row).getByRole('img', { name: 'Loss' })).toBeInTheDocument();
    expect(row).toHaveTextContent('In the simulation: Has no ready Pods left.');
  });

  it('offers only what the object can do, and ends with the selection', async () => {
    await show(async () => stopped);
    fireEvent.click(button('Delete'));
    await screen.findByRole('button', { name: /In the simulation: Stops/ });
    fireEvent.click(button('Delete'));
    expect(screen.queryByRole('button', { name: /In the simulation/ })).not.toBeInTheDocument();

    fireEvent.click(button('Delete'));
    fireEvent.click(await screen.findByRole('button', { name: /^Service web .*In the simulation/ }));
    expect(screen.queryByRole('button', { name: /In the simulation/ })).not.toBeInTheDocument();
    expect(button('Delete')).toHaveAttribute('aria-pressed', 'false');
    expect(screen.queryByRole('button', { name: 'Restart' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Scale to 0' })).not.toBeInTheDocument();
  });

  it('shows only the answer for the chosen change, and why there is none', async () => {
    const answers: Partial<Record<SimulatedChange, (radius: BlastRadius) => void>> = {};
    await show((_, change) =>
      change === 'restart'
        ? Promise.reject({ message: 'no connection' })
        : new Promise((resolve) => {
            answers[change] = resolve;
          }),
    );
    fireEvent.click(button('Delete'));
    expect(await screen.findByText('Checking...')).toBeInTheDocument();
    fireEvent.click(button('Restart'));
    expect(await screen.findByText('Could not be checked: no connection')).toBeInTheDocument();
    answers.delete!(stopped);
    await waitFor(() => expect(screen.queryByText('Stops 1 running Pod.')).not.toBeInTheDocument());
    expect(button(/^Service web in shop, Ready$/)).toBeInTheDocument();
    // The reason for the last change does not stay for the next one
    fireEvent.click(button('Scale to 0'));
    expect(screen.getByText('Checking...')).toBeInTheDocument();
    expect(screen.queryByText(/Could not be checked/)).not.toBeInTheDocument();
  });
});
