import { useCallback, useEffect, useRef, useState } from 'react';
import { AlertTriangle, ArrowRight } from 'lucide-react';
import { getApi } from '@/api/client';
import type { AffectedObject, BlastRadius, ResourceRef } from '@/types/ipc';

const SHOWN = 6;

export type RadiusState =
  | { question: string; status: 'ready'; radius: BlastRadius | null }
  | { question: string; status: 'failed'; error: string };

function errorText(err: unknown): string {
  return typeof err === 'object' && err && 'message' in err
    ? String((err as { message: unknown }).message)
    : String(err);
}

/** `null` while the answer to this question is not there yet. */
export function useBlastRadius(
  question: string | null,
  load: () => Promise<BlastRadius | null>,
): RadiusState | null {
  const [state, setState] = useState<RadiusState | null>(null);

  useEffect(() => {
    if (question === null) return undefined;
    let current = true;
    load().then(
      (radius) => current && setState({ question, status: 'ready', radius }),
      (err) => current && setState({ question, status: 'failed', error: errorText(err) }),
    );
    return () => {
      current = false;
      setState(null);
    };
  }, [question, load]);

  return state?.question === question ? state : null;
}

/** What else a previewed change affects. It only informs, and never holds up the change. */
export function BlastRadiusSection({ previewId }: { previewId: string }) {
  const load = useCallback(() => getApi().getBlastRadius(previewId), [previewId]);
  const state = useBlastRadius(previewId, load);
  if (state?.status === 'ready' && !state.radius) return null;

  return (
    <section className="blast-radius" aria-labelledby="blast-radius-title">
      <h2 id="blast-radius-title">What else it affects</h2>
      <BlastRadiusReport state={state} />
    </section>
  );
}

export function BlastRadiusReport({
  state,
  onSelect,
}: {
  state: RadiusState | null;
  onSelect?: (ref: ResourceRef) => void;
}) {
  return (
    <>
      <div role="status">
        <p className="blast-radius-note">
          {!state && 'Checking...'}
          {state?.status === 'failed' && `Could not be checked: ${state.error}`}
          {state?.status === 'ready' &&
            (state.radius ? summaryOf(state.radius) : 'The object is already like this, so nothing changes.')}
        </p>
        {state?.status === 'ready' && state.radius && <Warnings of={state.radius} />}
      </div>
      {state?.status === 'ready' && state.radius && (
        <Result radius={state.radius} onSelect={onSelect} />
      )}
    </>
  );
}

function Warnings({ of: { warnings } }: { of: BlastRadius }) {
  if (warnings.length === 0) return null;
  return (
    <ul className="blast-radius-list" aria-label="Warnings">
      {warnings.map((warning) => (
        <li key={warning} className="loss">
          <AlertTriangle size={14} role="img" aria-label="Warning" />
          <span>{warning}</span>
        </li>
      ))}
    </ul>
  );
}

function summaryOf({ facts, warnings, affected, unread, namespace }: BlastRadius): string {
  const where = namespace === null ? 'all namespaces' : `namespace ${namespace}`;
  const checked = `workloads, Services, routes and autoscalers in ${where}`;
  const nothing = facts.length === 0 && warnings.length === 0 && affected.length === 0;
  if (unread.length > 0) {
    const result = nothing ? 'Found nothing in what' : 'Checked only what';
    return `${result} WackOps could read in ${where}. Could not read ${unread.join(', ')}, so more objects may be affected.`;
  }
  return nothing ? `Found nothing among the ${checked}.` : `Checked the ${checked}.`;
}

/** Losses first. Pods come after the objects that depend on them. */
function rank({ isLoss, resource }: AffectedObject): number {
  return (isLoss ? 0 : 2) + (resource.kind === 'Pod' ? 1 : 0);
}

function Result({ radius, onSelect }: { radius: BlastRadius; onSelect?: (ref: ResourceRef) => void }) {
  const [expanded, setExpanded] = useState(false);
  const listRef = useRef<HTMLUListElement>(null);
  const sorted = [...radius.affected].sort((a, b) => rank(a) - rank(b));
  const visible = expanded ? sorted : sorted.slice(0, SHOWN);

  // The button that had the focus is gone
  useEffect(() => {
    if (expanded) listRef.current?.focus({ preventScroll: true });
  }, [expanded]);

  return (
    <>
      {radius.facts.length > 0 && (
        <ul className="blast-radius-facts">
          {radius.facts.map((fact) => (
            <li key={fact}>{fact}</li>
          ))}
        </ul>
      )}
      {visible.length > 0 && (
        <ul ref={listRef} className="blast-radius-list" tabIndex={-1} aria-label="Affected objects">
          {visible.map(({ resource, effect, isLoss }) => (
            <li key={resource.uid} className={isLoss ? 'loss' : undefined}>
              {isLoss ? (
                <AlertTriangle size={14} role="img" aria-label="Loss" />
              ) : (
                <ArrowRight size={14} aria-hidden="true" />
              )}
              <span>
                {onSelect ? (
                  <button type="button" className="card-link-btn mono" onClick={() => onSelect(resource)}>
                    {resource.kind}/{resource.name}
                  </button>
                ) : (
                  <span className="mono">
                    {resource.kind}/{resource.name}
                  </span>
                )}
                {radius.namespace === null && resource.namespace && ` in ${resource.namespace}`}: {effect}
              </span>
            </li>
          ))}
        </ul>
      )}
      {sorted.length > visible.length && (
        <button type="button" className="btn" onClick={() => setExpanded(true)}>
          Show all {sorted.length}
        </button>
      )}
    </>
  );
}
