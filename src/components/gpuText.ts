import type { GpuTotals, GpuUnit } from '@/types/ipc';

export const UNIT_NOUN: Record<GpuUnit, string> = { gpu: 'GPU', share: 'share', partition: 'partition' };

export function plural(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? '' : 's'}`;
}

/** What to call the parts of split GPUs in this cluster. */
export function partNoun(all: GpuUnit[]): string | null {
  const units = new Set(all.filter((unit) => unit !== 'gpu'));
  if (units.size === 0) return null;
  return units.size === 1 ? UNIT_NOUN[[...units][0]!] : 'part';
}

export function describeFree(totals: GpuTotals, part: string): string {
  const { allocatable, requested, largestFree, freeShares } = totals;
  if (largestFree === null || freeShares === null) return 'Not all Pods could be read';
  if (allocatable === 0) return requested ? 'Held, but no longer offered to new Pods' : 'No node offers a GPU';
  const parts = [
    largestFree > 0 ? `Up to ${largestFree} free on one node` : null,
    freeShares > 0 ? `${plural(freeShares, part)} free` : null,
  ].filter((part) => part !== null);
  return parts.join(', ') || 'None free for a new Pod';
}

export function describeWaiting(pods: number, gpus: number): string {
  return `${plural(pods, 'Pod')} without a node, asking for ${gpus}`;
}
