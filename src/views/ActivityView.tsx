import { useEffect, useState } from 'react';
import { Download, RefreshCw } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
import { HealthBadge } from '@/components/StatusBadge';
import type { ActivityEntry, ContextInfo } from '@/types/ipc';

interface ActivityViewProps {
  activeContext: ContextInfo | null;
}

export function ActivityView({ activeContext }: ActivityViewProps) {
  const [entries, setEntries] = useState<ActivityEntry[]>([]);
  const [onlyCurrent, setOnlyCurrent] = useState(false);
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
      header: 'Timestamp',
      sortable: true,
      sortValue: (e) => e.timestamp,
      render: (e) => <span className="tabular">{new Date(e.timestamp).toLocaleString()}</span>,
    },
    {
      id: 'context',
      header: 'Context',
      sortable: true,
      sortValue: (e) => e.contextId,
      render: (e) => <span className="mono">{e.contextId}</span>,
    },
    {
      id: 'target',
      header: 'Resource',
      sortable: true,
      sortValue: (e) => `${e.kind}/${e.name}`,
      render: (e) => (
        <span className="mono">
          {e.kind}/{e.name} {e.namespace ? `(${e.namespace})` : ''}
        </span>
      ),
    },
    {
      id: 'action',
      header: 'Action',
      sortable: true,
      sortValue: (e) => e.action,
      render: (e) => <strong>{e.action}</strong>,
    },
    {
      id: 'outcome',
      header: 'Outcome',
      sortable: true,
      sortValue: (e) => e.outcome,
      render: (e) => (
        <HealthBadge
          health={e.outcome === 'succeeded' ? 'healthy' : e.outcome === 'blocked' ? 'warning' : 'danger'}
          label={e.outcome}
        />
      ),
    },
    {
      id: 'summary',
      header: 'Summary (Redacted)',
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
      render: (e) => (
        <span className="mono" style={{ fontSize: '0.74rem', color: 'var(--isakoso-ink-muted)' }} title={e.correlationId}>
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
        emptyContent={
          <div className="empty-state">
            <h2>No recorded activity yet</h2>
            <p>Every attempted mutation (blocked, denied, failed, or succeeded) is logged here with secrets redacted.</p>
          </div>
        }
      />
    </>
  );
}
