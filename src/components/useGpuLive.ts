import { useCallback, useEffect, useRef, useState } from 'react';
import { getApi } from '@/api/client';
import type { ErrorDetail, Generation, GpuNodeReadings } from '@/types/ipc';

const REFRESH_MS = 15_000;

export type GpuLiveState =
  | { status: 'loading' | 'off' }
  | { status: 'on'; nodes: GpuNodeReadings[] }
  | { status: 'failed'; error: string };

function reason(error: ErrorDetail | null): string {
  return error?.message ?? 'The live data could not be read.';
}

/** Live GPU data of a cluster. Reads again while the user can see it, and only if it is turned on. */
export function useGpuLive(contextId: string | null, generation: Generation) {
  const [live, setLive] = useState<GpuLiveState>({ status: 'loading' });
  const seqRef = useRef(0);

  const refresh = useCallback(async () => {
    const seq = ++seqRef.current;
    if (!contextId) return;
    try {
      const res = await getApi().getGpuLive(contextId, generation);
      if (seq !== seqRef.current) return;
      if (res.data && !res.data.enabled) setLive({ status: 'off' });
      else if (res.data && res.state === 'live') setLive({ status: 'on', nodes: res.data.nodes });
      else setLive({ status: 'failed', error: reason(res.error) });
    } catch (err) {
      if (seq === seqRef.current) setLive({ status: 'failed', error: String(err) });
    }
  }, [contextId, generation]);

  useEffect(() => {
    setLive({ status: 'loading' });
    void refresh();
    return () => {
      seqRef.current += 1;
    };
  }, [refresh]);

  useEffect(() => {
    if (live.status !== 'on' && live.status !== 'failed') return;
    const readIfVisible = () => {
      if (!document.hidden) void refresh();
    };
    const timer = window.setInterval(readIfVisible, REFRESH_MS);
    document.addEventListener('visibilitychange', readIfVisible);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', readIfVisible);
    };
  }, [live.status, refresh]);

  const turn = async (on: boolean) => {
    if (!contextId) return;
    setLive({ status: 'loading' });
    try {
      await getApi().setGpuLive(contextId, on);
    } catch (err) {
      setLive({ status: 'failed', error: String(err) });
      return;
    }
    await refresh();
  };

  return { live, refresh, turn };
}
