import type { ReactNode } from 'react';
import { TriangleAlert } from 'lucide-react';
import { HealthBadge } from '@/components/StatusBadge';
import { SHARING, describeRequests, plural, sum } from '@/components/gpuText';
import type { GpuNode, GpuPod, GpuSlots, ResourceRef } from '@/types/ipc';

/** `nvidia.com/mig-1g.10gb` is a 1g.10gb partition. Other names say nothing about the size. */
function slotUnit(slot: GpuSlots): string {
  const name = slot.resource.split('/')[1] ?? '';
  return slot.unit === 'partition' && name !== 'gpu' ? ` × ${name.replace(/^mig-/, '')}` : '';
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
  return (
    <button
      type="button"
      className={`gpu-tile held span-${Math.min(pod.gpus, 4)}${pod.ready ? '' : ' not-ready'}`}
      title={`${pod.target.namespace}/${pod.target.name}: ${pod.statusLabel}`}
      onClick={() => onSelect(pod.target)}
    >
      <span className="gpu-tile-name mono">{pod.service ?? pod.target.name}</span>
      <span className="gpu-tile-sub">
        {pod.ready ? (
          `${held} · ${pod.target.namespace}`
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
      {!offered && (
        <p className="gpu-node-note warning">
          <TriangleAlert size={13} aria-hidden="true" />
          This node has a GPU, but Kubernetes does not offer it to new Pods. Check the device plugin, unless this
          cluster assigns GPUs in another way, such as DRA or passthrough to virtual machines.
        </p>
      )}
      {(offered || node.pods.length > 0) && (
        <div className="gpu-tiles">
          {node.pods.map((pod) => (
            <HolderTile key={pod.target.uid} pod={pod} held={describeRequests(pod.requests, node)} onSelect={onSelect} />
          ))}
          {node.slots.map((slot) => {
            const unit = slotUnit(slot);
            const free = slot.requested === null ? null : slot.allocatable - slot.requested;
            const lost = slot.capacity - slot.allocatable;
            return [
              free === null ? (
                <div key={`${slot.resource}-unknown`} className="gpu-tile free span-2">
                  <span className="gpu-tile-name">{`${slot.allocatable}${unit} in total`}</span>
                  <span className="gpu-tile-sub">Use by other Pods is unknown</span>
                </div>
              ) : free > 0 ? (
                <div
                  key={`${slot.resource}-free`}
                  className={`gpu-tile free span-${Math.min(free, 4)}`}
                >
                  <span className="gpu-tile-name">{`${free}${unit} free`}</span>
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
                  <span className="gpu-tile-name">{`${lost}${unit} not offered to new Pods`}</span>
                  <span className="gpu-tile-sub">
                    <TriangleAlert size={12} aria-hidden="true" />
                    {slot.requested !== null && slot.requested > slot.allocatable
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
