import { TriangleAlert } from 'lucide-react';
import { formatMemory } from '@/components/gpuText';
import type { GpuLiveState } from '@/components/useGpuLive';
import type { GpuPartition, GpuReading } from '@/types/ipc';

/** Memory in use needs no second unit, such as "23.2 of 24 GiB". */
function describeMemory(gpu: GpuReading | GpuPartition): string {
  if (gpu.memoryUsedMib === null) return '--';
  const used = formatMemory(gpu.memoryUsedMib);
  return gpu.memoryTotalMib === null ? used : `${used.replace(' GiB', '')} of ${formatMemory(gpu.memoryTotalMib)}`;
}

function describePods(pods: string[]): string | null {
  if (pods.length === 0) return null;
  return pods.length <= 3 ? pods.join(', ') : `${pods.slice(0, 3).join(', ')} and ${pods.length - 3} more`;
}

/** The numbers of a GPU, or the ones that a partition of it has for itself. */
function LiveNumbers({ of }: { of: GpuReading | GpuPartition }) {
  const value = (number: number | null, unit: string) => (number === null ? '--' : `${number}${unit}`);
  const used = of.memoryUsedMib;
  const share = used !== null && of.memoryTotalMib ? Math.min(100, (used / of.memoryTotalMib) * 100) : null;
  const numbers: [string, string][] = [];
  // A GPU in partitions often reports memory and load only for them
  const isSplit = 'partitions' in of && of.partitions.length > 0;
  if (!isSplit || used !== null) numbers.push(['Memory', describeMemory(of)]);
  if (!isSplit || of.loadPercent !== null) numbers.push(['Load', value(of.loadPercent, '%')]);
  if ('partitions' in of) {
    numbers.push(['Temperature', value(of.temperatureCelsius, ' °C')], ['Power', value(of.powerWatts, ' W')]);
  }
  const pods = describePods(of.pods);
  return (
    <>
      <p className="gpu-live-name">
        <strong>{of.name}</strong> {pods}
      </p>
      <dl>
        {numbers.map(([label, text]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd className="tabular">{text}</dd>
            {label === 'Memory' && share !== null && (
              <dd className="gpu-live-bar" aria-hidden="true">
                <span style={{ width: `${share}%` }} />
              </dd>
            )}
          </div>
        ))}
      </dl>
    </>
  );
}

function LiveGpu({ gpu }: { gpu: GpuReading }) {
  return (
    <li className="gpu-live">
      <LiveNumbers of={gpu} />
      {gpu.partitions.length > 0 && (
        <ul className="gpu-live-list gpu-live-partitions" aria-label={`Partitions of ${gpu.name}`}>
          {gpu.partitions.map((partition) => (
            <li key={partition.id} className="gpu-live">
              <LiveNumbers of={partition} />
            </li>
          ))}
        </ul>
      )}
      {gpu.repairFailed && (
        <p className="gpu-node-note danger">
          <TriangleAlert size={13} aria-hidden="true" />
          This GPU could not repair its memory. Move the work to another GPU and run NVIDIA&apos;s field diagnostic.
        </p>
      )}
      {gpu.lastErrorCode !== null && (
        <p className="gpu-node-note">
          Last driver error: XID {gpu.lastErrorCode}. It may be old, and a program can cause it too.
        </p>
      )}
    </li>
  );
}

/** The GPUs, and parts of them, that the exporter assigns to a Pod. */
function gpusOf(pod: string, gpus: GpuReading[]): GpuReading[] {
  return gpus.flatMap((gpu) => {
    const partitions = gpu.partitions.filter((p) => p.pods.includes(pod));
    return partitions.length > 0 || gpu.pods.includes(pod) ? [{ ...gpu, partitions }] : [];
  });
}

/** All GPUs of a node, or only the ones of `pod` (`namespace/name`), which may share them. */
export function LiveGpus({
  node,
  live,
  pod,
  isShared = false,
}: {
  node: string;
  live: GpuLiveState;
  pod?: string;
  isShared?: boolean;
}) {
  if (live.status !== 'on') return null;
  const readings = live.nodes.find((n) => n.node === node);
  if (!readings || readings.error) {
    return (
      <p className="gpu-node-note">
        No live data. {readings?.error?.message ?? 'WackOps found no NVIDIA DCGM exporter on this node.'}
      </p>
    );
  }
  const gpus = pod ? gpusOf(pod, readings.gpus) : readings.gpus;
  if (pod && gpus.length === 0) {
    return <p className="gpu-node-note">No live data. The exporter does not say which GPU this Pod uses.</p>;
  }
  return (
    <>
      <ul className="gpu-live-list" aria-label={`Live GPU data of ${pod ?? node}`}>
        {gpus.map((gpu) => (
          <LiveGpu key={gpu.id} gpu={gpu} />
        ))}
      </ul>
      {isShared && (
        <p className="gpu-node-note">These numbers are for the whole GPU, which other Pods can use too.</p>
      )}
      <p className="gpu-node-note">Live data from the Pod {readings.exporter}.</p>
    </>
  );
}

function describeLive(live: GpuLiveState): string {
  switch (live.status) {
    case 'loading':
      return 'Reading live GPU data...';
    case 'off':
      return 'Kubernetes knows which Pod holds a GPU, but not its load, memory in use or temperature. The NVIDIA DCGM exporter does, if the cluster runs it.';
    case 'on':
      return 'Memory, load, temperature and power come from the NVIDIA DCGM exporter on each node, every 15 seconds.';
    case 'failed':
      return `No live data. ${live.error}`;
  }
}

export function LiveSwitch({ live, onTurn }: { live: GpuLiveState; onTurn: (on: boolean) => void }) {
  const { enabled } = live;
  return (
    <>
      <p role="status">{describeLive(live)}</p>
      {enabled !== null && (
        <button type="button" className="btn" onClick={() => onTurn(!enabled)}>
          {enabled ? 'Turn off live data' : 'Show live GPU data'}
        </button>
      )}
    </>
  );
}
