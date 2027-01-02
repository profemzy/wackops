interface EmptyListProps {
  /** What the list shows, such as `Pods`. */
  items: string;
  scope: string;
  /** How many there are without the filter. */
  total: number;
  onClearFilters: () => void;
  /** Why there are none at all. */
  children?: string;
}

/** Tells an empty list from one whose entries are all hidden by the filter. */
export function EmptyList({ items, scope, total, onClearFilters, children }: EmptyListProps) {
  if (total === 0) {
    return (
      <div className="empty-state">
        <h2>
          No {items} in {scope}
        </h2>
        {children && <p>{children}</p>}
      </div>
    );
  }
  return (
    <div className="empty-state">
      <h2>No {items} match the filter</h2>
      <p>
        The filter hides all {items} in {scope} ({total}).
      </p>
      <button type="button" className="btn" onClick={onClearFilters}>
        Clear filters
      </button>
    </div>
  );
}
