import { useEffect, useState } from 'react';
import { AlertTriangle, ArrowRight } from 'lucide-react';
import { getApi } from '@/api/client';
import type { AffectedObject, BlastRadius } from '@/types/ipc';

const SHOWN = 6;

type State =
  | { previewId: string; status: 'ready'; radius: BlastRadius | null }
  | { previewId: string; status: 'failed'; error: string };

function errorText(err: unknown): string {
  return typeof err === 'object' && err && 'message' in err
    ? String((err as { message: unknown }).message)
    : String(err);
}

/** What else a previewed change affects. It only informs, and never holds up the change. */
export function BlastRadiusSection({ previewId }: { previewId: string }) {
  const [state, setState] = useState<State | null>(null);
  const [expandedFor, setExpandedFor] = useState<string | null>(null);

  useEffect(() => {
    let current = true;
    getApi()
      .getBlastRadius(previewId)
      .then(
        (radius) => current && setState({ previewId, status: 'ready', radius }),
        (err) => current && setState({ previewId, status: 'failed', error: errorText(err) }),
      );
    return () => {
      current = false;
    };
  }, [previewId]);

  const shown = state?.previewId === previewId ? state : null;
  if (shown?.status === 'ready' && !shown.radius) return null;

  return (
    <section className="blast-radius" aria-labelledby="blast-radius-title">
      <h2 id="blast-radius-title">What else it affects</h2>
      <div role="status">
        {!shown && <p className="blast-radius-note">Checking...</p>}
        {shown?.status === 'failed' && (
          <p className="blast-radius-note">Could not be checked: {shown.error}</p>
        )}
        {shown?.status === 'ready' && shown.radius && (
          <Result
            radius={shown.radius}
            expanded={expandedFor === previewId}
            onExpand={() => setExpandedFor(previewId)}
          />
        )}
      </div>
    </section>
  );
}

/** Losses first. Pods come after the objects that depend on them. */
function rank({ isLoss, resource }: AffectedObject): number {
  return (isLoss ? 0 : 2) + (resource.kind === 'Pod' ? 1 : 0);
}

function Result({
  radius,
  expanded,
  onExpand,
}: {
  radius: BlastRadius;
  expanded: boolean;
  onExpand: () => void;
}) {
  const sorted = [...radius.affected].sort((a, b) => rank(a) - rank(b));
  const visible = expanded ? sorted : sorted.slice(0, SHOWN);
  const nothing = radius.facts.length === 0 && sorted.length === 0;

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
        <ul className="blast-radius-list">
          {visible.map(({ resource, effect, isLoss }) => (
            <li key={resource.uid} className={isLoss ? 'loss' : undefined}>
              {isLoss ? (
                <AlertTriangle size={14} role="img" aria-label="Loss" />
              ) : (
                <ArrowRight size={14} aria-hidden="true" />
              )}
              <span>
                <span className="mono">
                  {resource.kind}/{resource.name}
                </span>
                : {effect}
              </span>
            </li>
          ))}
        </ul>
      )}
      {sorted.length > visible.length && (
        <button type="button" className="btn" onClick={onExpand}>
          Show all {sorted.length}
        </button>
      )}
      {nothing && radius.unread.length === 0 && <p className="blast-radius-note">Nothing else found.</p>}
      {radius.unread.length > 0 && (
        <p className="blast-radius-note">
          Could not read {radius.unread.join(', ')}, so {nothing ? 'it may affect other objects' : 'more objects may be affected'}.
        </p>
      )}
    </>
  );
}
