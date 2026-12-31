import { useEffect, useState } from 'react';
import { Archive, CheckCircle2, RefreshCw } from 'lucide-react';
import { getApi } from '@/api/client';
import type { DiagnosticsReport } from '@/types/ipc';

export function DiagnosticsView() {
  const [report, setReport] = useState<DiagnosticsReport | null>(null);
  const [exportPath, setExportPath] = useState<string | null>(null);
  const [exporting, setExporting] = useState(false);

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
          <button type="button" className="btn btn-primary" disabled={exporting} onClick={() => void handleExport()}>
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
            <div className="kv-grid">
              <span className="kv-key">Product</span>
              <span className="kv-val">{report.appName}</span>
              <span className="kv-key">Version</span>
              <span className="kv-val mono">{report.appVersion} (unsigned preview)</span>
              <span className="kv-key">Signing</span>
              <span className="kv-val">Unsigned local preview (no Authenticode certificate configured)</span>
              <span className="kv-key">Platform</span>
              <span className="kv-val mono">{report.osInfo}</span>
              <span className="kv-key">External CLI</span>
              <span className="kv-val" style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <CheckCircle2 size={14} aria-hidden="true" style={{ color: 'var(--isakoso-healthy-icon)' }} />
                Native Rust Kubernetes API client (kubectl required: {String(report.kubectlDependencyRequired)})
              </span>
              <span className="kv-key">Kubeconfigs</span>
              <span className="kv-val mono">{report.kubeconfigSources.join('; ') || 'None loaded'}</span>
              <span className="kv-key">Data Dir</span>
              <span className="kv-val mono">{report.dataDir}</span>
              <span className="kv-key">Log Dir</span>
              <span className="kv-val mono">{report.logDir}</span>
            </div>
          </section>

          <section className="card">
            <h2 style={{ margin: '0 0 8px', fontSize: '0.94rem' }}>Recent Redacted Operational Logs</h2>
            <pre className="code-box wrap" style={{ maxHeight: 340, margin: 0 }}>
              {report.recentLogs.length > 0 ? report.recentLogs.join('\n') : 'No log entries yet.'}
            </pre>
          </section>
        </>
      )}
    </div>
  );
}
