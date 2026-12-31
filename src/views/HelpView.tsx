import { BrandMark } from '@/components/BrandMark';

export function HelpView() {
  return (
    <div className="main-scroll">
      <div className="view-header">
        <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
          <BrandMark size={38} variant="tile" />
          <div>
            <h1 className="view-title">Getting Started with Ìṣàkóso</h1>
            <p className="view-scope-subtitle">
              Truthful, read-only-by-default Kubernetes operations on Windows without external CLI dependencies.
            </p>
          </div>
        </div>
      </div>

      <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        <h2 style={{ margin: 0, fontSize: '0.96rem' }}>Core Safety Rules</h2>
        <ul style={{ margin: 0, paddingLeft: 18, fontSize: '0.84rem', lineHeight: 1.6 }}>
          <li>
            <strong>Read-Only by default:</strong> Every cluster context opens in Read-Only mode, blocking mutations
            and interactive Pod Exec. Switching contexts immediately resets Write Mode back to Read-Only.
          </li>
          <li>
            <strong>Preview before every change:</strong> Scaling, restarting, YAML apply, ConfigMap edits, and deletes
            show a semantic diff, server-side RBAC verdict, and dry-run result before execution.
          </li>
          <li>
            <strong>Truthful states:</strong> Offline, forbidden (401/403), and error states display{' '}
            <code className="mono">--</code> instead of a misleading <code className="mono">0</code>.
          </li>
          <li>
            <strong>Native Rust Kubernetes client (zero kubectl/helm CLI):</strong> Resource browsing, YAML, pod logs,
            Write-Mode-gated pod exec, loopback port-forward, RBAC <code className="mono">Can I?</code> checks, and
            view-only Helm v3 Secret decoding execute directly against the Kubernetes API server.
          </li>
          <li>
            <strong>Local Session Activity:</strong> Records redacted actions initiated from Ìṣàkóso on this machine
            (not a cluster-wide API audit log).
          </li>
        </ul>
      </section>

      <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
        <h2 style={{ margin: 0, fontSize: '0.96rem' }}>Keyboard Shortcuts</h2>
        <div className="kv-grid">
          <span className="kv-key"><span className="kbd">Ctrl+K</span></span>
          <span className="kv-val">Open global command palette across views, contexts, namespaces, and resources</span>
          <span className="kv-key"><span className="kbd">Ctrl+B</span></span>
          <span className="kv-val">Fold or expand the left navigation sidebar for extra workspace width</span>
          <span className="kv-key"><span className="kbd">Ctrl+J</span></span>
          <span className="kv-val">Toggle the resource inspector between Right Split and full-width Bottom Drawer (ideal for logs)</span>
          <span className="kv-key"><span className="kbd">Ctrl+Shift+M</span></span>
          <span className="kv-val">Expand or restore the active resource inspector to Full Focus mode</span>
          <span className="kv-key"><span className="kbd">Ctrl+F</span></span>
          <span className="kv-val">Focus the active resource filter or search box</span>
          <span className="kv-key"><span className="kbd">Ctrl++ / - / 0</span></span>
          <span className="kv-val">Zoom in (+10%), zoom out (-10%), or reset to 100% (also works with Ctrl+Wheel)</span>
          <span className="kv-key"><span className="kbd">?</span></span>
          <span className="kv-val">Show keyboard shortcuts dialog</span>
          <span className="kv-key"><span className="kbd">Esc</span></span>
          <span className="kv-val">Dismiss topmost dialog, popover, or resource inspector</span>
          <span className="kv-key"><span className="kbd">ArrowUp / Down</span></span>
          <span className="kv-val">Move through rows in virtualized resource tables and press Enter to inspect</span>
        </div>
      </section>
    </div>
  );
}
