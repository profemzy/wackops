import { useEffect, useState, type ReactNode } from 'react';
import { Archive, Check, CheckCircle2, Copy, RefreshCw } from 'lucide-react';
import { getApi } from '@/api/client';
import type { DiagnosticsReport } from '@/types/ipc';

function renderDiagnosticLogLine(line: string, index: number): ReactNode {
  // Match standard format: 2026-12-31T08:00:00.123Z [INFO] [safety] message
  const match = /^(\S+)\s+(\[[A-Z]+\])\s+(\[[^\]]+\])\s*(.*)$/.exec(line);
  if (!match) {
    return (
      <div key={index} className="log-line">
        <span className="log-text">{line}</span>
      </div>
    );
  }
  const [, rawTs, levelTag, targetTag, body] = match;
  const ts = rawTs?.replace(/(\.\d{3})\d+Z$/, '$1Z') ?? rawTs;
  const levelClass =
    levelTag === '[ERROR]'
      ? 'diag-log-tag-err'
      : levelTag === '[WARN]'
        ? 'diag-log-tag-warn'
        : 'diag-log-tag-info';
  const targetClass = targetTag === '[safety]' ? 'diag-log-tag-safety' : 'cell-secondary';

  return (
    <div key={index} className="log-line">
      <span className="log-ts">{ts}</span>
      <span className={levelClass}>{levelTag}</span>
      <span className={targetClass}>{targetTag}</span>
      <span className="log-text">{body}</span>
    </div>
  );
}

export function DiagnosticsView() {
  const [report, setReport] = useState<DiagnosticsReport | null>(null);
  const [exportPath, setExportPath] = useState<string | null>(null);
  const [exporting, setExporting] = useState(false);
  const [copiedField, setCopiedField] = useState<string | null>(null);

  const load = async () => {
    const r = await getApi().getDiagnosticsReport();
    setReport(r);
  };

  useEffect(() => {
    void load();
  }, []);

  const handleExport = async () => {
    setExporting(true);
    try {
      const path = await getApi().exportDiagnosticsBundle();
      setExportPath(path);
    } finally {
      setExporting(false);
    }
  };

  const copyValue = (key: string, value: string) => {
    void navigator.clipboard?.writeText(value);
    setCopiedField(key);
    window.setTimeout(() => setCopiedField((prev) => (prev === key ? null : prev)), 1600);
  };

  return (
    <div className="main-scroll">
      <div className="view-header">
        <div>
          <h1 className="view-title">Diagnostics &amp; About</h1>
          <p className="view-scope-subtitle">
            Client runtime health, storage locations, and redacted support bundle export.
          </p>
        </div>
        <div className="toolbar-row">
          <button type="button" className="btn btn-action" disabled={exporting} onClick={() => void handleExport()}>
            <Archive size={14} aria-hidden="true" />
            {exporting ? 'Exporting...' : 'Export Diagnostics (.zip)'}
          </button>
          <button type="button" className="btn" onClick={() => void load()}>
            <RefreshCw size={14} aria-hidden="true" />
            Refresh
          </button>
        </div>
      </div>

      {exportPath && (
        <div className="state-banner info" role="status">
          <span>
            Exported redacted diagnostics archive to <code className="mono">{exportPath}</code> (zero kubeconfig
            credentials or Secret values included).
          </span>
        </div>
      )}

      {report && (
        <>
          <section className="card">
            <div className="kv-grid-2col">
              <div className="kv-pair">
                <span className="kv-key">Product</span>
                <span className="kv-val">{report.appName}</span>
              </div>
              <div className="kv-pair">
                <span className="kv-key">Version</span>
                <span className="kv-val mono">{report.appVersion} (unsigned preview)</span>
              </div>
              <div className="kv-pair">
                <span className="kv-key">Platform</span>
                <span className="kv-val mono">{report.osInfo}</span>
              </div>
              <div className="kv-pair">
                <span className="kv-key">Signing</span>
                <span className="kv-val">Unsigned local preview (no Authenticode certificate)</span>
              </div>
              <div className="kv-pair kv-pair-full">
                <span className="kv-key">External CLI</span>
                <span className="kv-val" style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                  <CheckCircle2 size={14} aria-hidden="true" style={{ color: 'var(--isakoso-healthy-icon)', flexShrink: 0 }} />
                  Native Rust Kubernetes API client (kubectl required: {String(report.kubectlDependencyRequired)})
                </span>
              </div>
              <div className="kv-pair kv-pair-full">
                <span className="kv-key">Kubeconfigs</span>
                <span className="kv-val mono" style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                  <span style={{ flex: 1, minWidth: 0, wordBreak: 'break-all' }}>
                    {report.kubeconfigSources.join('; ') || 'None loaded'}
                  </span>
                  {report.kubeconfigSources.length > 0 && (
                    <button
                      type="button"
                      className="btn btn-quiet"
                      style={{ padding: '2px 7px', fontSize: '0.73rem', flexShrink: 0 }}
                      aria-label="Copy kubeconfig paths"
                      onClick={() => copyValue('kubeconfigs', report.kubeconfigSources.join('; '))}
                    >
                      {copiedField === 'kubeconfigs' ? <Check size={12} aria-hidden="true" /> : <Copy size={12} aria-hidden="true" />}
                      {copiedField === 'kubeconfigs' ? 'Copied' : 'Copy'}
                    </button>
                  )}
                </span>
              </div>
              <div className="kv-pair">
                <span className="kv-key">Data Dir</span>
                <span className="kv-val mono" style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                  <span style={{ flex: 1, minWidth: 0, wordBreak: 'break-all' }}>{report.dataDir}</span>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    style={{ padding: '2px 6px', flexShrink: 0 }}
                    aria-label="Copy Data Dir path"
                    title="Copy Data Dir path"
                    onClick={() => copyValue('dataDir', report.dataDir)}
                  >
                    {copiedField === 'dataDir' ? <Check size={12} aria-hidden="true" /> : <Copy size={12} aria-hidden="true" />}
                  </button>
                </span>
              </div>
              <div className="kv-pair">
                <span className="kv-key">Log Dir</span>
                <span className="kv-val mono" style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                  <span style={{ flex: 1, minWidth: 0, wordBreak: 'break-all' }}>{report.logDir}</span>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    style={{ padding: '2px 6px', flexShrink: 0 }}
                    aria-label="Copy Log Dir path"
                    title="Copy Log Dir path"
                    onClick={() => copyValue('logDir', report.logDir)}
                  >
                    {copiedField === 'logDir' ? <Check size={12} aria-hidden="true" /> : <Copy size={12} aria-hidden="true" />}
                  </button>
                </span>
              </div>
            </div>
          </section>

          <section className="card">
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 8 }}>
              <h2 style={{ margin: 0, fontSize: '0.94rem' }}>Recent Redacted Operational Logs</h2>
              {report.recentLogs.length > 0 && (
                <button
                  type="button"
                  className="btn btn-quiet"
                  style={{ padding: '3px 8px', fontSize: '0.76rem' }}
                  aria-label="Copy recent operational logs"
                  onClick={() => copyValue('logs', report.recentLogs.join('\n'))}
                >
                  {copiedField === 'logs' ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
                  {copiedField === 'logs' ? 'Copied' : 'Copy logs'}
                </button>
              )}
            </div>
            <div className="code-box wrap" style={{ maxHeight: 340, margin: 0 }}>
              {report.recentLogs.length > 0
                ? report.recentLogs.map((line, i) => renderDiagnosticLogLine(line, i))
                : 'No log entries yet.'}
            </div>
          </section>
        </>
      )}
    </div>
  );
}
