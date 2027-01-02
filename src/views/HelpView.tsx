import { BrandMark } from '@/components/BrandMark';
import { APP_SHORTCUTS } from '@/components/ShortcutsDialog';

export function HelpView() {
  return (
    <div className="main-scroll">
      <div className="view-header">
        <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
          <BrandMark size={38} variant="tile" />
          <div>
            <h1 className="view-title">Getting Started with WackOps</h1>
            <p className="view-scope-subtitle">
              Truthful, read&#8209;only&#8209;by&#8209;default Kubernetes operations without external CLI dependencies.
            </p>
            <p className="view-scope-subtitle">
              A product of InfoTitans. <span className="mono">wackops.com</span> |{' '}
              <span className="mono">infotitans.com</span>
            </p>
          </div>
        </div>
      </div>

      <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        <h2 style={{ margin: 0, fontSize: '0.96rem' }}>Core Safety Rules</h2>
        <ul style={{ margin: 0, paddingLeft: 18, fontSize: '0.84rem', lineHeight: 1.65 }}>
          <li>
            <strong>Read&#8209;Only by default:</strong> Every cluster context opens in Read&#8209;Only mode, blocking
            mutations and interactive Pod Exec. Switching contexts immediately resets Write Mode back to
            Read&#8209;Only.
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
            Write&#8209;Mode&#8209;gated pod exec, loopback port-forward, RBAC{' '}
            <code className="mono">Can I?</code> checks, and view-only Helm v3 Secret decoding execute directly
            against the Kubernetes API server.
          </li>
          <li>
            <strong>Local Session Activity:</strong> Records redacted actions initiated from WackOps on this machine
            (not a cluster-wide API audit log).
          </li>
        </ul>
      </section>

      <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        <h2 style={{ margin: 0, fontSize: '0.96rem' }}>Good to Know</h2>
        <ul style={{ margin: 0, paddingLeft: 18, fontSize: '0.84rem', lineHeight: 1.65 }}>
          <li>
            <strong>GPU &amp; AI:</strong> Shows who holds the GPUs, what waits for them and why, and how model servers
            start. Live GPU data is off until you turn it on there.
          </li>
          <li>
            <strong>What a change affects:</strong> The preview of a change lists the Pods, Services, routes and GPUs that
            it affects. The Dependency Map can simulate a change without making it.
          </li>
          <li>
            <strong>GitOps:</strong> The preview names the tool that can undo a live change, and turns an edit into a patch
            for Git. This also works in Read&#8209;Only mode.
          </li>
          <li>
            <strong>AI is optional:</strong> It is off until you connect a model and turn it on in Settings. It gets only redacted data
            and cannot change the cluster.
          </li>
        </ul>
      </section>

      <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
        <h2 style={{ margin: 0, fontSize: '0.96rem' }}>Keyboard Shortcuts</h2>
        <div className="shortcuts-table" role="table" aria-label="Keyboard shortcuts reference">
          <div className="shortcuts-row shortcuts-head" role="row">
            <span role="columnheader">Shortcut</span>
            <span role="columnheader">Action</span>
          </div>
          {APP_SHORTCUTS.map(([keys, desc]) => (
            <div key={keys} className="shortcuts-row" role="row">
              <span role="cell">
                <span className="kbd">{keys}</span>
              </span>
              <span role="cell">{desc}</span>
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}
