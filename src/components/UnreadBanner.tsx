import type { UnreadSource } from '@/types/ipc';

const SHOWN_AT_ONCE = 3;

interface UnreadBannerProps {
  unread: UnreadSource[];
  /** What the gap means for this view. */
  children: string;
}

/** Names the kinds that could not be read, with the reasons. Many reasons stay folded. */
export function UnreadBanner({ unread, children }: UnreadBannerProps) {
  if (unread.length === 0) return null;
  const reasons = unread.map((u) => (
    <div key={u.resource} style={{ marginTop: 4, fontSize: '0.76rem' }}>
      {u.resource}: {u.error.message}
    </div>
  ));
  return (
    <div className="state-banner warning" role="status">
      <div style={{ minWidth: 0, overflowWrap: 'anywhere' }}>
        <div>
          {children} Could not read: {unread.map((u) => u.resource).join(', ')}.
        </div>
        {unread.length <= SHOWN_AT_ONCE ? (
          reasons
        ) : (
          <details style={{ marginTop: 4, fontSize: '0.76rem' }}>
            <summary>Show the reasons</summary>
            {reasons}
          </details>
        )}
      </div>
    </div>
  );
}
