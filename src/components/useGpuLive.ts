import { useCallback, useEffect, useRef, useState } from 'react';
import { getApi } from '@/api/client';
import type { ErrorDetail, Generation, GpuNodeReadings } from '@/types/ipc';

const REFRESH_MS = 15_000;

/** `enabled` is null until it is known whether the user turned this on for the cluster. */
export type GpuLiveState =
  | { status: 'loading'; enabled: boolean | null }
  | { status: 'off'; enabled: false }
  | { status: 'on'; enabled: true; nodes: GpuNodeReadings[] }
  | { status: 'failed'; enabled: boolean; error: string };

function reason(error: ErrorDetail | null): string {
  return error?.message ?? 'The live data could not be read.';
}

/** Tells every place that shows live data when the user turns it on or off in one of them. */
const turned = new EventTarget();

/**
 * Live GPU data of a cluster, or of one node. Reads again while the user can see it, and only if it
 * is turned on.
 */
export function useGpuLive(contextId: string | null, generation: Generation, node: string | null = null) {
  const [live, setLive] = useState<GpuLiveState>({ status: 'loading', enabled: null });
  const seqRef = useRef(0);
  const busyRef = useRef(false);

  /** Runs one task at a time. The next cluster, or a click on the button, replaces the one before. */
  const run = useCallback(async (task: () => Promise<GpuLiveState>) => {
    const seq = ++seqRef.current;
    busyRef.current = true;
    const next = await task();
    if (seq !== seqRef.current) return;
    busyRef.current = false;
    setLive(next);
  }, []);

  const read = useCallback(async (): Promise<GpuLiveState> => {
    if (!contextId) return { status: 'loading', enabled: null };
    try {
      const res = await getApi().getGpuLive(contextId, generation, node);
      if (res.data && !res.data.enabled) return { status: 'off', enabled: false };
      if (res.data && res.state === 'live') return { status: 'on', enabled: true, nodes: res.data.nodes };
      return { status: 'failed', enabled: true, error: reason(res.error) };
    } catch (err) {
      return { status: 'failed', enabled: true, error: String(err) };
    }
  }, [contextId, generation, node]);

  const refresh = useCallback(async () => {
    if (!busyRef.current) await run(read);
  }, [run, read]);

  useEffect(() => {
    setLive({ status: 'loading', enabled: null });
    void run(read);
    return () => {
      seqRef.current += 1;
    };
  }, [run, read]);

  const turnsRef = useRef(false);
  useEffect(() => {
    const readAgain = () => {
      if (!turnsRef.current) void run(read);
    };
    turned.addEventListener('change', readAgain);
    return () => turned.removeEventListener('change', readAgain);
  }, [run, read]);

  const polls = live.enabled === true && live.status !== 'loading';
  useEffect(() => {
    if (!polls) return;
    const readIfVisible = () => {
      if (!document.hidden) void refresh();
    };
    const timer = window.setInterval(readIfVisible, REFRESH_MS);
    document.addEventListener('visibilitychange', readIfVisible);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', readIfVisible);
    };
  }, [polls, refresh]);

  const turn = async (on: boolean) => {
    if (!contextId) return;
    setLive({ status: 'loading', enabled: on });
    await run(async () => {
      try {
        await getApi().setGpuLive(contextId, on);
      } catch (err) {
        return { status: 'failed', enabled: !on, error: String(err) };
      }
      turnsRef.current = true;
      turned.dispatchEvent(new Event('change'));
      turnsRef.current = false;
      return read();
    });
  };

  return { live, refresh, turn };
}
