import type { ReactNode } from 'react';
import { TriangleAlert } from 'lucide-react';
import { HealthBadge } from '@/components/StatusBadge';
import { SHARING, UNIT_NOUN, describeDevices, describeTile, partitionName, plural, sum } from '@/components/gpuText';
import type { GpuNode, GpuPod, GpuSlots, ResourceRef } from '@/types/ipc';

/** A node with one kind of GPU needs only the number. */
function amount(count: number, slot: GpuSlots, node: GpuNode): string {
  const name = partitionName(slot);
  if (name) return `${count} × ${name}`;
  return node.slots.length > 1 ? plural(count, UNIT_NOUN[slot.unit]) : `${count}`;
}

function HolderTile({
  pod,
  held,
  onSelect,
}: {
  pod: GpuPod;
  held: string;
  onSelect: (ref: ResourceRef) => void;
}) {
  const isTainted = pod.devices.some((d) => d.isTainted);
  return (
    <button
      type="button"
      className={`gpu-tile held span-${Math.min(pod.gpus, 4)}${pod.ready && !isTainted ? '' : ' not-ready'}`}
      title={[`${pod.target.namespace}/${pod.target.name}: ${pod.statusLabel}`, ...describeDevices(pod)].join('\n')}
      onClick={() => onSelect(pod.target)}
    >
      <span className="gpu-tile-name mono">{pod.service ?? pod.target.name}</span>
      <span className="gpu-tile-sub">
        {pod.ready && !isTainted ? (
          `${held} · ${pod.target.namespace}`
        ) : pod.ready ? (
          <>
            <TriangleAlert size={12} aria-hidden="true" />
            {`Tainted GPU · ${held}`}
          </>
        ) : (
          <>
            <TriangleAlert size={12} aria-hidden="true" />
            {`${pod.statusLabel === 'Running' ? 'Not ready' : pod.statusLabel} · ${held}`}
          </>
        )}
      </span>
    </button>
  );
}

/** Who holds the GPUs of a node, how Pods share them and the software that makes them usable. */
export function GpuNodeBody({
  node,
  onSelect,
  children,
}: {
  node: GpuNode;
  onSelect: (ref: ResourceRef) => void;
  children?: ReactNode;
}) {
  const sharing = node.sharing ? SHARING[node.sharing] : null;
  const allocatable = sum(node.slots.map((s) => s.allocatable));
  const offered = node.slots.some((s) => s.capacity > 0);

  return (
    <>
      {node.devicesUnknown && (
        <p className="gpu-node-note warning">
          <TriangleAlert size={13} aria-hidden="true" />
          A driver for Dynamic Resource Allocation (DRA) may offer more GPUs here. Its ResourceSlices could not be read,
          or it is just updating them.
        </p>
      )}
      {!offered && !node.devicesUnknown && (
        <p className="gpu-node-note warning">
          <TriangleAlert size={13} aria-hidden="true" />
          This node has a GPU, but Kubernetes does not offer it to new Pods. Check its device plugin or DRA driver,
          unless the GPU goes to virtual machines.
        </p>
      )}
      {(offered || node.pods.length > 0) && (
        <div className="gpu-tiles">
          {node.pods.map((pod) => (
            <HolderTile key={pod.target.uid} pod={pod} held={describeTile(pod, node)} onSelect={onSelect} />
          ))}
          {node.slots.map((slot) => {
            const free = slot.requested === null ? null : slot.allocatable - slot.requested;
            const lost = slot.capacity - slot.allocatable;
            return [
              free === null && slot.allocatable === 0 ? null : free === null ? (
                <div key={`${slot.resource}-unknown`} className="gpu-tile free span-2">
                  <span className="gpu-tile-name">{`${amount(slot.allocatable, slot, node)} in total`}</span>
                  <span className="gpu-tile-sub">Use by other Pods is unknown</span>
                </div>
              ) : free > 0 ? (
                <div
                  key={`${slot.resource}-free`}
                  className={`gpu-tile free span-${Math.min(free, 4)}`}
                >
                  <span className="gpu-tile-name">{`${amount(free, slot, node)} free`}</span>
                  <span className="gpu-tile-sub">
                    {node.acceptsPods
                      ? 'Available to Pods'
                      : node.statusLabel.includes('SchedulingDisabled')
                        ? 'Node is cordoned'
                        : 'Node is not ready'}
                  </span>
                </div>
              ) : null,
              lost > 0 ? (
                <div key={`${slot.resource}-lost`} className="gpu-tile lost span-2">
                  <span className="gpu-tile-name">{`${amount(lost, slot, node)} not offered to new Pods`}</span>
                  <span className="gpu-tile-sub">
                    <TriangleAlert size={12} aria-hidden="true" />
                    {slot.isDevice
                      ? 'A taint keeps new Pods away'
                      : slot.requested !== null && slot.requested > slot.allocatable
                        ? 'Running Pods may still hold some'
                        : 'Check the device plugin'}
                  </span>
                </div>
              ) : null,
            ];
          })}
        </div>
      )}

      {children}

      {sharing && (
        <p className="gpu-node-note">
          <strong>
            {sharing.label}
            {node.sharing !== 'mig' && node.gpuCount !== null && allocatable > node.gpuCount
              ? `, ${allocatable} shares of ${plural(node.gpuCount, 'GPU')}`
              : ''}
            .
          </strong>{' '}
          {sharing.detail}
        </p>
      )}

      {node.platform.length > 0 && (
        <div className="gpu-platform" aria-label="GPU software on this node" role="group">
          {node.platform.map((pod) => (
            <button
              key={pod.target.uid}
              type="button"
              className="gpu-platform-pod"
              title={`${pod.target.name}: ${pod.statusLabel}`}
              onClick={() => onSelect(pod.target)}
            >
              <HealthBadge
                health={pod.health}
                label={pod.health === 'healthy' ? pod.role : `${pod.role}: ${pod.statusLabel === 'Running' ? 'Not ready' : pod.statusLabel}`}
              />
            </button>
          ))}
        </div>
      )}
    </>
  );
}
