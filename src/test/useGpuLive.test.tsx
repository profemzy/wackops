import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetApiClient, setApiClientForTesting, type WackOpsApi } from '@/api/client';
import { useGpuLive } from '@/components/useGpuLive';
import type { GpuLive, RequestState, ScopedResponse } from '@/types/ipc';

function answer(contextId: string, state: RequestState = 'live', enabled = true): ScopedResponse<GpuLive> {
  return {
    contextId,
    generation: 1,
    scope: { kind: 'allNamespaces' },
    state,
    data: { enabled, nodes: enabled ? [{ node: `node-of-${contextId}`, exporter: 'n/p', gpus: [], error: null }] : [] },
    lastSuccessAt: null,
    error: null,
    durationMs: 1,
  };
}

const after = <T,>(ms: number, value: T) => new Promise<T>((resolve) => setTimeout(() => resolve(value), ms));
const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

function renderLive(api: Partial<WackOpsApi>) {
  setApiClientForTesting(api as WackOpsApi);
  return renderHook(({ id }) => useGpuLive(id, 1), { initialProps: { id: 'a' } });
}

let hidden = false;

beforeEach(() => {
  hidden = false;
  vi.useFakeTimers();
  vi.spyOn(document, 'hidden', 'get').mockImplementation(() => hidden);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  resetApiClient();
});

describe('useGpuLive', () => {
  it('shows the answer of reads that take longer than the time between two reads', async () => {
    let running = 0;
    let most = 0;
    let reads = 0;
    const { result } = renderLive({
      getGpuLive: async (id) => {
        reads += 1;
        most = Math.max(most, ++running);
        const response = await after(reads === 1 ? 10 : 20_000, answer(id, reads === 1 ? 'live' : 'offline'));
        running -= 1;
        return response;
      },
    });
    await pass(100);
    expect(result.current.live.status).toBe('on');
    await pass(60_000);
    expect(result.current.live.status).toBe('failed');
    expect(most).toBe(1);
  });

  it('reads only while the window is visible, and not after it is gone', async () => {
    const getGpuLive = vi.fn(async (id: string) => answer(id));
    const { unmount } = renderLive({ getGpuLive });
    await pass(0);
    await pass(31_000);
    expect(getGpuLive).toHaveBeenCalledTimes(3);
    hidden = true;
    await pass(60_000);
    expect(getGpuLive).toHaveBeenCalledTimes(3);
    hidden = false;
    act(() => void document.dispatchEvent(new Event('visibilitychange')));
    await pass(0);
    expect(getGpuLive).toHaveBeenCalledTimes(4);
    unmount();
    await pass(60_000);
    expect(getGpuLive).toHaveBeenCalledTimes(4);
  });

  it.each(['saves', 'fails to save'])('keeps the data of the new cluster when the old one %s late', async (how) => {
    const { result, rerender } = renderLive({
      getGpuLive: async (id) => answer(id),
      setGpuLive: async () => {
        await after(1_000, null);
        if (how !== 'saves') throw new Error('disk full');
      },
    });
    await pass(0);
    act(() => void result.current.turn(true));
    rerender({ id: 'b' });
    await pass(2_000);
    expect(result.current.live).toMatchObject({ status: 'on', nodes: [{ node: 'node-of-b' }] });
  });

  it('stays off when turning it on could not be saved', async () => {
    const getGpuLive = vi.fn(async (id: string) => answer(id, 'live', false));
    const { result } = renderLive({
      getGpuLive,
      setGpuLive: async () => {
        throw new Error('disk full');
      },
    });
    await pass(0);
    await act(() => result.current.turn(true));
    expect(result.current.live).toEqual({ status: 'failed', enabled: false, error: 'Error: disk full' });
    await pass(60_000);
    expect(getGpuLive).toHaveBeenCalledTimes(1);
  });

  it('follows a switch that the user turns somewhere else', async () => {
    let enabled = false;
    const api = {
      getGpuLive: vi.fn(async (id: string) => answer(id, 'live', enabled)),
      setGpuLive: async (_: string, on: boolean) => {
        enabled = on;
      },
    };
    const first = renderLive(api);
    const second = renderHook(() => useGpuLive('a', 1, 'gpu-1'));
    await pass(0);
    expect([first.result.current.live.status, second.result.current.live.status]).toEqual(['off', 'off']);

    await act(() => second.result.current.turn(true));
    await pass(0);
    expect([first.result.current.live.status, second.result.current.live.status]).toEqual(['on', 'on']);
    expect(api.getGpuLive).toHaveBeenCalledTimes(4);
  });
});
