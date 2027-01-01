import { formatDuration, sum } from '@/components/gpuText';
import type { StartStep } from '@/types/ipc';

/** What happened in a start, in words. */
export function describeStart(start: StartStep[]): string | null {
  if (start.length === 0) return null;
  const after = (step: StartStep) => (step.seconds === null ? '' : ` for ${formatDuration(step.seconds)}`);
  const failed = start.find((s) => s.state === 'failed');
  if (failed) {
    const code = failed.exitCode === null ? '' : ` (exit code ${failed.exitCode})`;
    return `${failed.container} failed${code}`;
  }
  const lost = start.find((s) => s.state === 'lostReady');
  if (lost) return `Stopped being ready${lost.seconds === null ? '' : ` ${formatDuration(lost.seconds)} ago`}`;
  const running = start.find((s) => s.state === 'running');
  if (running) {
    const before = running.exitCode === null ? '' : `, last exit code ${running.exitCode}`;
    const what = running.kind === 'load' ? 'Not ready yet' : `${running.container} runs`;
    return `${what}${after(running)}${before}`;
  }
  if (start.some((s) => s.state === 'waiting')) return 'Waiting to start';
  const files = start.filter((s) => s.kind === 'modelFiles');
  const load = start.find((s) => s.kind === 'load');
  const parts = [
    files.length > 0 && files.every((s) => s.seconds !== null)
      ? `${formatDuration(sum(files.map((s) => s.seconds ?? 0)))} model files`
      : null,
    load && load.seconds !== null ? `${formatDuration(load.seconds)} until ready` : null,
  ].filter((part) => part !== null);
  return parts.length > 0 ? parts.join(' + ') : null;
}

export function StartTimeline({ start }: { start: StartStep[] }) {
  const text = describeStart(start);
  if (!text) return <span className="cell-secondary">Not known</span>;
  return (
    <>
      <div className="gpu-start-bar" aria-hidden="true">
        {start.map((step) => (
          <span
            key={`${step.kind}-${step.container}`}
            className={`gpu-start-step ${step.kind} ${step.state}`}
            style={{ flexGrow: Math.max(1, step.seconds ?? 1) }}
          />
        ))}
      </div>
      <div className="gpu-cell-sub wrap" title={stepList(start)}>
        {text}
      </div>
    </>
  );
}

function stepList(start: StartStep[]): string {
  return start
    .map((s) => `${s.container}: ${s.state === 'lostReady' ? 'not ready any more' : s.state}${s.seconds === null ? '' : `, ${formatDuration(s.seconds)}`}`)
    .join('\n');
}
