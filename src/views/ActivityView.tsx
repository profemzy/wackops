import { useEffect, useState } from 'react';
import { Download, RefreshCw, X } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
import { HealthBadge } from '@/components/StatusBadge';
import type { ActivityEntry, AiAnswerEnd, AiEndpointClass, AiRequestDetails, ContextInfo } from '@/types/ipc';
import { formatOutcomeLabel, formatUtcTimestamp } from '@/types/ipc';

const SERVER: Record<AiEndpointClass, string> = {
  loopback: 'Local',
  privateNetwork: 'Private',
  publicCloud: 'External Cloud',
};

const ANSWER_END: Record<AiAnswerEnd, string> = {
  finished: 'Finished',
  tokenLimit: 'Stopped at a token limit',
  contentFilter: 'Stopped by the content filter',
  interrupted: 'Server stopped early',
};

const ATTACHMENT: Record<string, string> = {
  summary: 'Summary',
  yaml: 'YAML',
  events: 'Events',
  logs: 'Logs',
  incidents: 'Incidents',
  overview: 'Cluster overview',
  gpu: 'GPU data',
  rbac: 'RBAC denial',
  topology: 'Dependencies',
  helmDiff: 'Helm changes',
  conversation: 'Earlier answers',
};

function aiDetailRows(host: string, ai: AiRequestDetails): [string, string][] {
  const { promptTokens, completionTokens, totalTokens } = ai.usage ?? {};
  const total = totalTokens ? ` (${totalTokens} total)` : '';
  const tokens =
    promptTokens || completionTokens || totalTokens
      ? `${promptTokens ?? '?'} in / ${completionTokens ?? '?'} out${total}`
      : 'Not reported';
  return [
    ...(ai.target ? [['About', ai.target] as [string, string]] : []),
    ['Profile', ai.profileName],
    ['Model', ai.model],
    ['Server', `${SERVER[ai.endpointClass]} · ${host}`],
    ['Attached', ai.attachmentKinds.map((kind) => ATTACHMENT[kind] ?? kind).join(', ') || 'Nothing'],
    ['Context size', `${ai.contextBytes.toLocaleString()} bytes`],
    ['Redactions', String(ai.redactions)],
    ['Pseudonymized', ai.pseudonymized ? 'Yes' : 'No'],
    ['Context policy', formatOutcomeLabel(ai.egressPolicy)],
    ['Answer', ai.end ? ANSWER_END[ai.end] : '-'],
    ['Duration', `${(ai.durationMs / 1000).toFixed(1)}s`],
    ['Tokens', tokens],
    ['Citations', ai.citations === null ? '-' : String(ai.citations)],
  ];
}

interface ActivityViewProps {
  activeContext: ContextInfo | null;
  density?: 'comfortable' | 'compact';
}

function OutcomeBadge({ outcome }: { outcome: string }) {
  return (
    <HealthBadge
      health={outcome === 'succeeded' ? 'healthy' : ['blocked', 'unknown', 'partial'].includes(outcome) ? 'warning' : 'danger'}
      label={formatOutcomeLabel(outcome)}
    />
  );
}

export function ActivityView({ activeContext, density = 'comfortable' }: ActivityViewProps) {
  const [entries, setEntries] = useState<ActivityEntry[]>([]);
  const [onlyCurrent, setOnlyCurrent] = useState(true);
  const [selectedId, setSelectedId] = useState<string | null>(null);

  const selected = entries.find((e) => e.id === selectedId) ?? null;

  const selectedRow = () => document.querySelector<HTMLElement>('tr.data-row[data-selected="true"]');

  // The details take space from the table, which can hide the row they belong to.
  useEffect(() => {
    if (selectedId) selectedRow()?.scrollIntoView?.({ block: 'nearest' });
  }, [selectedId]);

  const closeDetails = () => {
    // The table only renders the rows in view, so the selected one may be gone
    (selectedRow() ?? document.querySelector<HTMLElement>('tr.data-row'))?.focus();
    setSelectedId(null);
  };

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
    a.download = `wackops-session-activity-${Date.now()}.json`;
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
      render: (e) => <OutcomeBadge outcome={e.outcome} />,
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
            Changes attempted and AI requests sent from WackOps, kept on this computer with secrets redacted. This is not the
            cluster&apos;s audit log.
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
              Attempted changes and AI requests are listed here, with secrets redacted.
              {onlyCurrent ? ' Uncheck "Current context only" to inspect activity from other contexts.' : ''}
            </p>
          </div>
        }
      />

      {selected && (
        <section
          className="card"
          aria-label="Selected activity details"
          style={{ display: 'flex', flexDirection: 'column', gap: 10, flexShrink: 0, maxHeight: '50%', overflowY: 'auto' }}
        >
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap', minWidth: 0 }}>
              <OutcomeBadge outcome={selected.outcome} />
              <strong>{selected.action}</strong>
              <span className="mono cell-secondary" style={{ fontSize: '0.8rem' }}>
                {selected.kind}/{selected.name}
                {selected.namespace ? ` (${selected.namespace})` : ''}
              </span>
              <span className="tabular cell-secondary" style={{ fontSize: '0.78rem' }}>
                {formatUtcTimestamp(selected.timestamp)}
              </span>
            </div>
            <button
              type="button"
              className="dialog-close-btn"
              aria-label="Close activity details"
              onClick={closeDetails}
            >
              <X size={15} aria-hidden="true" />
            </button>
          </div>
          {selected.errorMessage && (
            <pre className="code-box wrap" style={{ margin: 0, maxHeight: 140, flexShrink: 0 }}>
              {selected.errorMessage}
            </pre>
          )}
          {selected.ai ? (
            <div
              style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(190px, 1fr))', gap: '10px 16px' }}
            >
              {aiDetailRows(selected.name, selected.ai).map(([label, value]) => (
                <div key={label} className="kv-pair">
                  <span className="kv-key">{label}</span>
                  <span className="kv-val">{value}</span>
                </div>
              ))}
            </div>
          ) : (
            <p style={{ margin: 0, fontSize: '0.82rem', overflowWrap: 'anywhere' }}>{selected.summary}</p>
          )}
          <p className="cell-secondary" style={{ margin: 0, fontSize: '0.76rem', overflowWrap: 'anywhere' }}>
            {selected.kind === 'AiAssistant' && 'The question and the answer are not saved. '}
            Context <span className="mono">{selected.contextId}</span> · Ref{' '}
            <span className="mono">{selected.correlationId || '-'}</span>
          </p>
        </section>
      )}
    </>
  );
}
