import { useEffect, useState, type ReactNode } from 'react';
import { TriangleAlert } from 'lucide-react';
import { getApi } from '@/api/client';
import { LiveGpus, LiveSwitch } from '@/components/GpuLiveData';
import { GpuNodeBody } from '@/components/GpuNodeBody';
import { StartTimeline } from '@/components/GpuStartTimeline';
import {
  SHARING,
  describeDevices,
  describeHeld,
  describeHeldHardware,
  describeNode,
  isSharedSlot,
  listRequests,
  sharesDevice,
} from '@/components/gpuText';
import { useGpuLive } from '@/components/useGpuLive';
import type { Generation, GpuDetails, GpuNode, GpuPod, GpuPodDetails, ResourceDetail, ResourceRef } from '@/types/ipc';

interface GpuDetailsCardProps {
  /** Every new read of the details also reads the GPUs again. */
  detail: ResourceDetail;
  generation: Generation;
  onSelect: (ref: ResourceRef) => void;
}

export function GpuDetailsCard({ detail, generation, onSelect }: GpuDetailsCardProps) {
  const [gpu, setGpu] = useState<GpuDetails | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let isCurrent = true;
    const show = (data: GpuDetails | null, message: string | null) => {
      if (!isCurrent) return;
      setGpu(data);
      setError(message);
    };
    getApi()
      .getGpuDetails(detail.summary.resourceRef, generation)
      .then(
        (res) => show(res.data, res.data ? null : (res.error?.message ?? 'The cluster gave no reason.')),
        (err: unknown) => show(null, String(err)),
      );
    return () => {
      isCurrent = false;
    };
    // A new generation brings a new detail, which must not be read twice
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [detail]);

  if (gpu && !gpu.node && !gpu.pod && gpu.unread.length === 0) return null;
  const isAiOnly = gpu?.pod?.pod.gpus === 0;
  return (
    <section className="card gpu-node" style={{ padding: 12 }} aria-label={isAiOnly ? 'AI server' : 'GPU'}>
      <h3 className="gpu-details-head">{isAiOnly ? 'AI server' : 'GPU'}</h3>
      {!gpu && (
        <p className="gpu-node-note" role="status">
          {error ? `GPU details could not be read. ${error}` : 'Reading GPU details...'}
        </p>
      )}
      {gpu?.pod ? (
        <PodGpus details={gpu.pod} node={gpu.node} generation={generation} onSelect={onSelect} />
      ) : (
        gpu?.node && <NodeGpus node={gpu.node} generation={generation} onSelect={onSelect} />
      )}
      {gpu?.unread.map(({ resource, error: reason }) => (
        <p key={resource} className="gpu-node-note" style={{ overflowWrap: 'anywhere' }}>
          {resource} could not be read. {reason.message}
        </p>
      ))}
    </section>
  );
}

function Title({ children, facts }: { children: ReactNode; facts: string[] }) {
  return (
    <div>
      <p className="gpu-node-model">
        <strong>{children}</strong>
      </p>
      <div className="gpu-node-facts">
        {facts.map((fact) => (
          <span key={fact}>{fact}</span>
        ))}
      </div>
    </div>
  );
}

function Live({ node, pod, generation }: { node: GpuNode; pod?: GpuPod; generation: Generation }) {
  const { live, turn } = useGpuLive(node.target.contextId, generation, node.target.name);
  return (
    <>
      <LiveGpus
        node={node.target.name}
        live={live}
        pod={pod && `${pod.target.namespace}/${pod.target.name}`}
        isShared={pod && (sharesDevice(pod) || node.slots.some((s) => isSharedSlot(s) && s.resource in pod.requests))}
      />
      <div className="gpu-details-live">
        <LiveSwitch live={live} onTurn={(on) => void turn(on)} />
        {live.enabled !== null && <span>For the whole cluster</span>}
      </div>
    </>
  );
}

function NodeGpus({
  node,
  generation,
  onSelect,
}: {
  node: GpuNode;
  generation: Generation;
  onSelect: (ref: ResourceRef) => void;
}) {
  return (
    <>
      <Title facts={describeNode(node)}>{node.model ?? 'GPU model not reported'}</Title>
      <GpuNodeBody node={node} onSelect={onSelect}>
        <Live node={node} generation={generation} />
      </GpuNodeBody>
    </>
  );
}

function PodGpus({
  details: { pod, server, runtimeClass, start },
  node,
  generation,
  onSelect,
}: {
  details: GpuPodDetails;
  node: GpuNode | null;
  generation: Generation;
  onSelect: (ref: ResourceRef) => void;
}) {
  const facts: [string, ReactNode][] = [];
  if (node) {
    facts.push([
      'GPU node',
      <button key="node" type="button" className="card-link-btn mono" onClick={() => onSelect(node.target)}>
        {node.target.name}
      </button>,
    ]);
    if (node.sharing || pod.devices.length === 0) {
      facts.push(['Sharing', node.sharing ? SHARING[node.sharing].label : 'Not reported']);
    }
  }
  const claims = [...new Set(pod.devices.map((d) => d.claim))];
  describeDevices(pod).forEach((devices, index) => {
    const suffix = claims.length > 1 ? ` ${index + 1}` : '';
    facts.push([`Claim${suffix}`, <span key="claim" className="mono">{claims[index]}</span>]);
    facts.push([`GPU names${suffix}`, <span key="gpus" className="mono">{devices}</span>]);
  });
  if (server) facts.push(['AI server', server]);
  if (pod.service) facts.push(['AI service', <span key="service" className="mono">{pod.service}</span>]);
  if (runtimeClass) facts.push(['Runtime class', <span key="class" className="mono">{runtimeClass}</span>]);

  return (
    <>
      {pod.gpus > 0 && (
        <Title facts={node ? describeHeldHardware(pod.requests, node) : []}>
          {node
            ? `${describeHeld(pod.requests, node)} · ${node.model ?? 'model not reported'}`
            : listRequests(pod.requests)}
        </Title>
      )}
      {node && !node.devicesUnknown && node.slots.some((s) => s.resource in pod.requests && s.allocatable === 0) && (
        <p className="gpu-node-note warning">
          <TriangleAlert size={13} aria-hidden="true" />
          Its node does not offer this to new Pods any more. The Pod keeps it, but may not get it back after a restart.
          {pod.devices.length > 0 ? 'Check the DRA driver.' : 'Check the device plugin.'}
        </p>
      )}
      {node?.devicesUnknown && (
        <p className="gpu-node-note">WackOps does not know now what the GPU driver offers on this node.</p>
      )}
      {pod.devices.some((d) => d.isTainted) && (
        <p className="gpu-node-note warning">
          <TriangleAlert size={13} aria-hidden="true" />
          A taint keeps new Pods away from a GPU of this Pod, for example because it is unhealthy. The Pod may not get it
          back after a restart.
        </p>
      )}
      {pod.unscheduledReason && (
        <p className="gpu-node-note warning">
          <TriangleAlert size={13} aria-hidden="true" />
          <span>Waiting for a node. {pod.unscheduledReason}</span>
        </p>
      )}
      {facts.length > 0 && (
        <div className="kv-grid-2col">
          {facts.map(([name, value]) => (
            <div key={name} className="kv-pair">
              <span className="kv-key">{name}</span>
              <span className="kv-val">{value}</span>
            </div>
          ))}
        </div>
      )}
      {start.length > 0 && (
        <div className="kv-pair gpu-details-start">
          <span className="kv-key">Last start</span>
          <StartTimeline start={start} />
        </div>
      )}
      {node && <Live node={node} pod={pod} generation={generation} />}
    </>
  );
}
