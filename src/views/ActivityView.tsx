import { useEffect, useState } from 'react';
import { Download, RefreshCw } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
import { HealthBadge } from '@/components/StatusBadge';
import type { ActivityEntry, ContextInfo } from '@/types/ipc';
import { formatOutcomeLabel, formatUtcTimestamp } from '@/types/ipc';

interface ActivityViewProps {
  activeContext: ContextInfo | null;
  density?: 'comfortable' | 'compact';
}

export function ActivityView({ activeContext, density = 'comfortable' }: ActivityViewProps) {
  const [entries, setEntries] = useState<ActivityEntry[]>([]);
  const [onlyCurrent, setOnlyCurrent] = useState(true);
  const [selectedId, setSelectedId] = useState<string | null>(null);

  const load = async () => {
    const list = await getApi().listActivity(onlyCurrent && activeContext ? activeContext.id : null, 200);
    setEntries(list);
  };

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [onlyCurrent, activeContext?.id]);

  const exportJson = () => {
    const blob = new Blob([JSON.stringify(entries, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `isakoso-session-activity-${Date.now()}.json`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const columns: ColumnDef<ActivityEntry>[] = [
    {
      id: 'timestamp',
      header: 'Timestamp (UTC)',
      sortable: true,
      width: '16%',
      sortValue: (e) => Date.parse(e.timestamp) || 0,
      render: (e) => (
        <span className="tabular cell-secondary" title={e.timestamp}>
          {formatUtcTimestamp(e.timestamp)}
        </span>
      ),
    },
    {
      id: 'context',
      header: 'Context',
      sortable: true,
      width: '18%',
      sortValue: (e) => e.contextId,
      render: (e) => {
        const isDemo = e.contextId.toLowerCase().startsWith('demo');
        return (
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, maxWidth: '100%' }}>
            <span className="mono" style={{ overflow: 'hidden', textOverflow: 'ellipsis' }} title={e.contextId}>
              {e.contextId}
            </span>
            {isDemo && (
              <span className="status-pill warning" style={{ fontSize: '0.66rem', padding: '0 5px', flexShrink: 0 }}>
                DEMO
              </span>
            )}
          </span>
        );
      },
    },
    {
      id: 'target',
      header: 'Resource',
      sortable: true,
      width: '20%',
      sortValue: (e) => `${e.kind}/${e.name}`,
      render: (e) => (
        <span className="mono" title={`${e.kind}/${e.name}${e.namespace ? ` (${e.namespace})` : ''}`}>
          {e.kind}/{e.name} {e.namespace ? `(${e.namespace})` : ''}
        </span>
      ),
    },
    {
      id: 'action',
      header: 'Action',
      sortable: true,
      width: '9%',
      sortValue: (e) => e.action,
      render: (e) => <strong>{e.action}</strong>,
    },
    {
      id: 'outcome',
      header: 'Outcome',
      sortable: true,
      width: '12%',
      sortValue: (e) => e.outcome,
      render: (e) => (
        <HealthBadge
          health={e.outcome === 'succeeded' ? 'healthy' : ['blocked', 'unknown', 'partial'].includes(e.outcome) ? 'warning' : 'danger'}
          label={formatOutcomeLabel(e.outcome)}
        />
      ),
    },
    {
      id: 'summary',
      header: 'Summary (Redacted)',
      width: '17%',
      render: (e) => (
        <span title={e.errorMessage ? `${e.summary} - ${e.errorMessage}` : e.summary}>
          {e.summary}
          {e.errorMessage ? ` · ${e.errorMessage}` : ''}
        </span>
      ),
    },
    {
      id: 'correlation',
      header: 'Ref',
      width: '8%',
      render: (e) => (
        <span className="mono cell-secondary" style={{ fontSize: '0.74rem' }} title={e.correlationId}>
          {e.correlationId ? e.correlationId.slice(0, 8) : '-'}
        </span>
      ),
    },
  ];

  return (
    <>
      <div className="view-header">
        <div>
          <h1 className="view-title">Session Activity ({entries.length})</h1>
          <p className="view-scope-subtitle">
            Local redacted history of attempted changes made from Ìṣàkóso (not an API-server cluster audit log).
          </p>
        </div>
        <div className="toolbar-row">
          <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: '0.82rem' }}>
            <input type="checkbox" checked={onlyCurrent} onChange={(e) => setOnlyCurrent(e.target.checked)} />
            Current context only
          </label>
          <button type="button" className="btn" onClick={exportJson} disabled={entries.length === 0}>
            <Download size={14} aria-hidden="true" />
            Export JSON
          </button>
          <button type="button" className="btn" onClick={() => void load()}>
            <RefreshCw size={14} aria-hidden="true" />
            Refresh
          </button>
        </div>
      </div>

      <DataTable
        caption="Local Session Activity"
        rows={entries}
        columns={columns}
        getRowId={(e) => e.id}
        selectedRowId={selectedId}
        onSelectRow={(e) => setSelectedId(e.id)}
        defaultSort={{ colId: 'timestamp', dir: 'descending' }}
        rowHeight={density === 'compact' ? 34 : 40}
        tableLayout="fixed"
        emptyContent={
          <div className="empty-state">
            <h2>No recorded activity{onlyCurrent && activeContext ? ` in ${activeContext.name}` : ' yet'}</h2>
            <p>
              Every attempted mutation (blocked, denied, failed, or succeeded) is logged here with secrets redacted.
              {onlyCurrent ? ' Uncheck "Current context only" to inspect activity from other contexts.' : ''}
            </p>
          </div>
        }
      />
    </>
  );
}
