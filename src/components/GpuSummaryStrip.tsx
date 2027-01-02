import { ArrowRight, Cpu } from 'lucide-react';
import { describeFree, describeWaiting, partNoun } from '@/components/gpuText';
import type { GpuSummary, NamespaceScope } from '@/types/ipc';

interface Fact {
  label: string;
  value: string;
  detail: string;
  warning?: boolean;
}

function gpuFacts({ totals, units, waiting }: GpuSummary, scope: NamespaceScope): Fact[] {
  const part = partNoun(units);
  const inUse = (): string => {
    if (totals === null) return 'Nodes or DRA drivers could not be read';
    if (totals.requested === null && waiting && scope.kind === 'single') return `Only Pods in ${scope.namespace} were read`;
    return describeFree(totals, part ?? 'share');
  };
  const waitingFor = (): string => {
    if (waiting === null) return 'Pods or ResourceClaims could not be read';
    if (waiting.pods > 0) {
      const text = describeWaiting(waiting.pods, waiting.gpus);
      return scope.kind === 'single' ? `In ${scope.namespace}: ${text}` : text;
    }
    return scope.kind === 'single' ? `No GPU Pod in ${scope.namespace} is waiting` : 'No GPU Pod is waiting';
  };
  return [
    {
      label: part ? `GPUs and ${part}s in use` : 'GPUs in use',
      value: totals ? `${totals.requested ?? '--'} / ${totals.allocatable}` : '--',
      detail: inUse(),
    },
    {
      label: 'Waiting for a GPU',
      value: waiting ? String(waiting.pods) : '--',
      detail: waitingFor(),
      warning: waiting !== null && waiting.pods > 0,
    },
  ];
}

function serviceFact(services: GpuSummary['services']): Fact {
  const label = 'AI services ready';
  if (services === null) return { label, value: '--', detail: 'Not all kinds could be read' };
  const { total, ready } = services;
  const detail = total === ready ? 'All of them' : `${total - ready} not ready or stopped`;
  return { label, value: `${ready} / ${total}`, detail };
}

/** The GPU view in one line. Home shows it only for clusters with GPUs or AI services. */
export function GpuSummaryStrip({
  summary,
  scope,
  onOpen,
}: {
  summary: GpuSummary;
  scope: NamespaceScope;
  onOpen: () => void;
}) {
  const { totals, gpuNodes, waiting, services } = summary;
  const hasGpus = totals === null || gpuNodes > 0 || (waiting?.pods ?? 0) > 0;
  const facts = [
    ...(hasGpus ? gpuFacts(summary, scope) : []),
    ...(services === null || services.total > 0 ? [serviceFact(services)] : []),
  ];
  return (
    <button type="button" className="card kpi-card-btn gpu-strip" onClick={onOpen}>
      <span className="gpu-strip-title">
        <Cpu size={15} aria-hidden="true" />
        GPU &amp; AI
        <ArrowRight size={13} aria-hidden="true" />
      </span>
      <span className="gpu-strip-facts">
        {facts.map((fact) => (
          <span key={fact.label} className="gpu-strip-fact">
            <span className="gpu-strip-label">{fact.label}</span>{' '}
            <span className={`gpu-strip-value${fact.warning ? ' warning' : ''}`}>{fact.value}</span>{' '}
            <span className="gpu-strip-detail">{fact.detail}</span>
          </span>
        ))}
      </span>
    </button>
  );
}
