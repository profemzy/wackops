import { useEffect, useRef } from 'react';
import { ShieldAlert, X } from 'lucide-react';

interface WriteModeDialogProps {
  open: boolean;
  contextName: string;
  timeoutMinutes: number;
  onCancel: () => void;
  onConfirm: () => void;
}

export function WriteModeDialog({
  open,
  contextName,
  timeoutMinutes,
  onCancel,
  onConfirm,
}: WriteModeDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const el = dialogRef.current;
    if (!el) return;
    if (open && !el.open) {
      el.showModal();
    } else if (!open && el.open) {
      el.close();
    }
  }, [open]);

  return (
    <dialog
      ref={dialogRef}
      aria-labelledby="write-mode-dialog-title"
      onCancel={(e) => {
        e.preventDefault();
        onCancel();
      }}
    >
      <div className="dialog-inner">
        <div className="dialog-header">
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <ShieldAlert size={18} aria-hidden="true" style={{ color: 'var(--isakoso-brand-text)' }} />
            <h1 id="write-mode-dialog-title">Enable Write Mode for this context</h1>
          </div>
          <button type="button" className="btn btn-quiet" aria-label="Close" onClick={onCancel}>
            <X size={16} aria-hidden="true" />
          </button>
        </div>
        <div className="dialog-content">
          <p style={{ margin: 0 }}>
            You are about to enable <strong>Write Mode</strong> for context{' '}
            <strong className="mono">{contextName}</strong>.
          </p>
          <ul style={{ margin: 0, paddingLeft: 18, fontSize: '0.84rem', color: 'var(--isakoso-ink-muted)' }}>
            <li>Every write still requires a structured diff preview, RBAC check, and explicit confirmation.</li>
            <li>Write Mode automatically locks back to Read-Only after {timeoutMinutes} minutes or immediately if you switch contexts.</li>
            <li>Every attempted mutation is recorded in local Session Activity with secrets redacted.</li>
          </ul>
        </div>
        <div className="dialog-footer">
          <button type="button" className="btn" autoFocus onClick={onCancel}>
            Stay Read-Only
          </button>
          <button type="button" className="btn btn-primary" onClick={onConfirm}>
            Enable Write Mode
          </button>
        </div>
      </div>
    </dialog>
  );
}
