import type {
  GpuNode,
  GpuPod,
  GpuQueue,
  GpuSharing,
  GpuSlots,
  GpuTotals,
  GpuUnit,
  QueuedWorkload,
  QueueQuota,
  WorkloadScaler,
} from '@/types/ipc';

export const UNIT_NOUN: Record<GpuUnit, string> = { gpu: 'GPU', share: 'share', partition: 'partition' };

export const SHARING: Record<GpuSharing, { label: string; detail: string }> = {
  exclusive: { label: 'Not shared', detail: 'Each GPU belongs to one Pod at a time.' },
  timeSlicing: {
    label: 'Time-slicing',
    detail: 'Pods take turns on the same GPU. Its memory is not divided, so one Pod can use it all.',
  },
  mps: { label: 'MPS', detail: 'Pods run on the same GPU at the same time, each with a share of its memory.' },
  mig: { label: 'MIG', detail: 'Each GPU is split into partitions with their own memory.' },
};

export function plural(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? '' : 's'}`;
}

export function describeQuota({ resource, quota, used, borrowed }: QueueQuota): string {
  const extra = borrowed ? `, ${borrowed} borrowed` : '';
  return `${used ?? 'unknown'} of ${quota ?? 'unknown'} × ${resource} in use${extra}`;
}

export function describePlace({ queue, clusterQueue }: QueuedWorkload): string {
  if (!queue) return '';
  return clusterQueue ? ` in queue ${clusterQueue} (through the local queue ${queue})` : ` in the local queue ${queue}`;
}

/** The workloads of a queue, which need not all ask for GPUs. */
export function describeQueue({ waiting, admitted, cohort }: GpuQueue): string {
  const counts = `${waiting ?? 'Unknown'} waiting, ${admitted ?? 'unknown'} admitted.`;
  return cohort ? `${counts} Shares quota in cohort ${cohort}.` : counts;
}

const SCALER_STATE: Record<WorkloadScaler['state'], { label: string; detail: string }> = {
  active: { label: 'Active', detail: 'KEDA reports it as active.' },
  idle: { label: 'Idle', detail: 'No trigger asks for Pods now.' },
  paused: { label: 'Paused', detail: 'It is paused, so it does not change the number of Pods.' },
  fallback: { label: 'Fallback', detail: 'At least one trigger cannot be read, so KEDA uses its fallback.' },
  notReady: { label: 'Not ready', detail: 'It is not ready, so it may not scale.' },
  unknown: { label: 'Unknown', detail: 'KEDA does not report yet what it does.' },
};

/** A pause of a direction. KEDA still corrects a number of Pods outside of its limits. */
function describePause(direction: 'in' | 'out' | 'both', min: number, max: number) {
  switch (direction) {
    case 'in':
      return { label: 'No scale-in', detail: `Scaling in is paused, so it removes no Pods, except above ${max}.` };
    case 'out':
      return {
        label: 'No scale-out',
        detail: `Scaling out is paused, so it adds no Pods${min > 0 ? `, except below ${min}` : ''}.`,
      };
    case 'both':
      return { label: 'Paused', detail: `Scaling in and out is paused, except to stay within ${min} to ${max} Pods.` };
  }
}

/** What KEDA does with a workload, short and in full. */
export function describeScaler(scaler: WorkloadScaler): { text: string; detail: string } {
  const { target, idle, max, state, pausedAt, pausedDirection, problem, triggers } = scaler;
  const min = idle ?? scaler.min;
  const pause = pausedDirection && describePause(pausedDirection, scaler.min, max);
  // A failure counts more than a pause that somebody set
  const fails = state === 'notReady' || state === 'fallback';
  const held = state === 'paused' && pausedAt !== null;
  const now = pause && state === 'paused' ? null : held ? `It is paused and keeps ${plural(pausedAt, 'Pod')}.` : SCALER_STATE[state].detail;
  const by = triggers.length > 0 ? `, with ${triggers.join(', ')}` : '';
  return {
    text: `${(pause && !fails ? pause : SCALER_STATE[state]).label}, ${min}-${max} (KEDA)`,
    detail: [
      `ScaledObject ${target.name} can set ${min} to ${max} Pods${by}.`,
      now,
      pause?.detail,
      problem,
    ]
      .filter(Boolean)
      .join(' '),
  };
}

/** What to call the parts of split GPUs in this cluster. */
export function partNoun(all: GpuUnit[]): string | null {
  const units = new Set(all.filter((unit) => unit !== 'gpu'));
  if (units.size === 0) return null;
  return units.size === 1 ? UNIT_NOUN[[...units][0]!] : 'part';
}

/** Instead of the free GPUs, if the nodes or a DRA driver do not tell all of them. */
export const TOTALS_UNKNOWN = 'Not known what every node offers';

export function describeFree(totals: GpuTotals, part: string): string {
  const { allocatable, requested, largestFree, freeShares } = totals;
  if (largestFree === null || freeShares === null) return 'Not all Pods or ResourceClaims could be read';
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

export function sum(values: number[]): number {
  return values.reduce((total, value) => total + value, 0);
}

export function formatDuration(seconds: number): string {
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ${seconds % 60}s`;
  return `${Math.floor(seconds / 3600)}h ${Math.floor((seconds % 3600) / 60)}m`;
}

export function formatMemory(mib: number): string {
  return `${Math.round((mib / 1024) * 10) / 10} GiB`;
}

/** What a Pod asks for by its Kubernetes names, which is all that is known without a node. */
export function listRequests(requests: Record<string, number>): string {
  return Object.entries(requests)
    .map(([resource, count]) => `${count} × ${resource}`)
    .join(', ');
}

/** What a Pod holds on this node, such as "2 GPUs". */
function describeRequests(requests: Record<string, number>, node: GpuNode): string {
  return Object.entries(requests)
    .map(([resource, count]) => {
      const unit = node.slots.find((s) => s.resource === resource)?.unit ?? 'gpu';
      return plural(count, UNIT_NOUN[unit]);
    })
    .join(' + ');
}

/** Two Pods with the same claim hold the same GPU, and the node counts it once. */
export function sharesDevice(pod: GpuPod): boolean {
  return pod.devices.some((device) => device.otherPods > 0);
}

/** What a Pod holds, short enough for its tile. */
export function describeTile(pod: GpuPod, node: GpuNode): string {
  return `${describeRequests(pod.requests, node)}${sharesDevice(pod) ? ', shared' : ''}`;
}

const DEVICES_SHOWN = 8;

/** The devices that DRA gave to a Pod, and who else has them. One text for each claim. */
export function describeDevices(pod: GpuPod): string[] {
  const claims = [...new Set(pod.devices.map((d) => d.claim))];
  return claims.map((claim) => {
    const devices = pod.devices.filter((d) => d.claim === claim);
    const names = devices.slice(0, DEVICES_SHOWN).map((d) => (d.isTainted ? `${d.name} (tainted)` : d.name));
    const more = devices.length - names.length;
    const others = devices[0]!.otherPods;
    return [
      names.join(', '),
      more > 0 ? ` and ${more} more` : '',
      others > 0 ? `, shared with ${plural(others, 'other Pod')}` : '',
    ].join('');
  });
}

/** GPUs that these Pods have or want. Pods that use the same claim share its GPUs. */
export function countGpus(pods: GpuPod[]): number {
  const claims = new Map(
    pods.flatMap((p) => Object.entries(p.claims).map(([name, gpus]) => [`${p.target.namespace}/${name}`, gpus])),
  );
  return sum(pods.map((p) => p.gpus - sum(Object.values(p.claims)))) + sum([...claims.values()]);
}

/** `nvidia.com/mig-1g.10gb` is a 1g.10gb partition. Other names say nothing about the size. */
export function partitionName(slot: GpuSlots): string | null {
  const name = slot.resource.split('/')[1] ?? '';
  const saysNothing = name === 'gpu' || name === 'partition';
  return slot.unit === 'partition' && !saysNothing ? name.replace(/^mig-/, '') : null;
}

/** The NVIDIA device plugin can rename what several Pods share, also partitions. */
export function isSharedSlot(slot: GpuSlots): boolean {
  return slot.unit === 'share' || slot.resource.endsWith('.shared');
}

/** What a Pod holds on this node, such as "1 partition (1g.10gb)". */
export function describeHeld(requests: Record<string, number>, node: GpuNode): string {
  return Object.entries(requests)
    .map(([resource, count]) => {
      const slot = node.slots.find((s) => s.resource === resource);
      const name = slot ? partitionName(slot) : null;
      return `${plural(count, UNIT_NOUN[slot?.unit ?? 'gpu'])}${name ? ` (${name})` : ''}`;
    })
    .join(' + ');
}

/** The node reports the memory of a whole GPU, unless it offers every partition as if it were a GPU. */
export function describeHeldHardware(requests: Record<string, number>, node: GpuNode): string[] {
  const held = node.slots.filter((s) => s.resource in requests);
  const isPart = held.some((s) => s.unit === 'share' || (s.unit === 'partition' && !s.resource.endsWith('/gpu')));
  // What AMD reports for its partitions is not known
  const memory = held.some((s) => s.resource.startsWith('amd.com/') && partitionName(s) !== null)
    ? null
    : describeMemory(node, isPart ? 'per whole GPU' : 'each');
  return [memory, ...describeSoftware(node)].filter((fact) => fact !== null);
}

function describeMemory(node: GpuNode, scope: string): string | null {
  return node.memoryMib !== null ? `${formatMemory(node.memoryMib)} memory ${scope}` : null;
}

function describeSoftware(node: GpuNode): string[] {
  return [
    node.driverVersion ? `Driver ${node.driverVersion}` : null,
    node.cudaVersion ? `CUDA ${node.cudaVersion}` : null,
  ].filter((fact) => fact !== null);
}

/** The GPUs of a node and their software, as far as the node reports them. */
export function describeNode(node: GpuNode): string[] {
  const onlyPartitions = node.slots.some((s) => s.capacity > 0) && node.slots.every((s) => s.unit === 'partition');
  const count =
    node.gpuCount !== null
      ? plural(node.gpuCount, 'GPU')
      : onlyPartitions
        ? plural(sum(node.slots.map((s) => s.capacity)), 'partition')
        : null;
  return [count, describeMemory(node, 'each'), ...describeSoftware(node)].filter((fact) => fact !== null);
}
