import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { GpuSummaryStrip } from '@/components/GpuSummaryStrip';
import type { GpuSummary, NamespaceScope } from '@/types/ipc';

const all: NamespaceScope = { kind: 'allNamespaces' };
const payments: NamespaceScope = { kind: 'single', namespace: 'payments' };

function textOf(change: Partial<GpuSummary>, scope = all): string {
  const summary: GpuSummary = {
    totals: { allocatable: 4, requested: 3, largestFree: 1, freeShares: 0 },
    gpuNodes: 1,
    units: ['gpu'],
    waiting: { pods: 0, gpus: 0 },
    services: { total: 2, ready: 2 },
    ...change,
  };
  const { unmount } = render(<GpuSummaryStrip summary={summary} scope={scope} onOpen={() => {}} />);
  const text = screen.getByRole('button').textContent ?? '';
  unmount();
  return text;
}

describe('GPU summary on Home', () => {
  it('shows use, waiting Pods and services', () => {
    expect(textOf({})).toBe(
      'GPU & AIGPUs in use 3 / 4 Up to 1 free on one nodeWaiting for a GPU 0 No GPU Pod is waitingAI services ready 2 / 2 All of them',
    );
    const busy = textOf({ waiting: { pods: 1, gpus: 4 }, services: { total: 3, ready: 1 } });
    expect(busy).toContain('Waiting for a GPU 1 1 Pod without a node, asking for 4');
    expect(busy).toContain('AI services ready 1 / 3 2 not ready or stopped');
    expect(textOf({ units: ['gpu', 'partition'] })).toContain('GPUs and partitions in use');
  });

  it('says why a number is missing', () => {
    const unknown = { allocatable: 4, requested: null, largestFree: null, freeShares: null };
    const scoped = textOf({ totals: unknown }, payments);
    expect(scoped).toContain('GPUs in use -- / 4 Only Pods in payments were read');
    expect(scoped).toContain('Waiting for a GPU 0 No GPU Pod in payments is waiting');

    const waiting = textOf({ totals: unknown, waiting: { pods: 1, gpus: 2 } }, payments);
    expect(waiting).toContain('Waiting for a GPU 1 In payments: 1 Pod without a node, asking for 2');

    const noPods = textOf({ totals: unknown, waiting: null }, payments);
    expect(noPods).toContain('GPUs in use -- / 4 Not all Pods or ResourceClaims could be read');
    expect(noPods).toContain('Waiting for a GPU -- Pods or ResourceClaims could not be read');

    const nothing = textOf({ totals: null, gpuNodes: 0, units: [], services: null });
    expect(nothing).toContain('GPUs in use -- Nodes or DRA drivers could not be read');
    expect(nothing).toContain('AI services ready -- Not all kinds could be read');
  });

  it('leaves out what the cluster does not have', () => {
    expect(textOf({ services: { total: 0, ready: 0 } })).not.toContain('AI services');
    const noGpus = { allocatable: 0, requested: 0, largestFree: 0, freeShares: 0 };
    expect(textOf({ totals: noGpus, gpuNodes: 0, units: [] })).toBe('GPU & AIAI services ready 2 / 2 All of them');
  });
});
