import { AlertTriangle, CheckCircle2, Info, X } from 'lucide-react';

export interface ToastItem {
  id: string;
  tone: 'healthy' | 'danger' | 'warning' | 'info';
  title: string;
  detail?: string;
}

interface ToastRegionProps {
  toasts: ToastItem[];
  onDismiss: (id: string) => void;
}

export function ToastRegion({ toasts, onDismiss }: ToastRegionProps) {
  return (
    <div className="toast-region" role="region" aria-label="Notifications">
      {toasts.map((t) => {
        const Icon =
          t.tone === 'healthy'
            ? CheckCircle2
            : t.tone === 'danger' || t.tone === 'warning'
              ? AlertTriangle
              : Info;
        return (
          <div
            key={t.id}
            className={`toast-card ${t.tone}`}
            role={t.tone === 'danger' ? 'alert' : 'status'}
            aria-live={t.tone === 'danger' ? 'assertive' : 'polite'}
          >
            <div style={{ display: 'flex', gap: 8, alignItems: 'flex-start' }}>
              <Icon size={16} aria-hidden="true" style={{ marginTop: 2, flexShrink: 0 }} />
              <div>
                <div style={{ fontWeight: 600 }}>{t.title}</div>
                {t.detail && (
                  <div style={{ fontSize: '0.78rem', color: 'var(--wackops-ink-muted)', marginTop: 2 }}>
                    {t.detail}
                  </div>
                )}
              </div>
            </div>
            <button
              type="button"
              className="btn btn-quiet"
              style={{ minHeight: 28, minWidth: 28, padding: 4 }}
              aria-label={`Dismiss notification: ${t.title}`}
              onClick={() => onDismiss(t.id)}
            >
              <X size={14} aria-hidden="true" />
            </button>
          </div>
        );
      })}
    </div>
  );
}
