import {
  BrainCircuit,
  ClockAlert,
  FileQuestion,
  Loader2,
  OctagonAlert,
  RefreshCw,
  ShieldBan,
  WifiOff,
} from 'lucide-react';
import type { ErrorDetail, RequestState } from '@/types/ipc';

interface RequestStateBannerProps {
  state: RequestState;
  resourceLabel: string;
  scopeText: string;
  error?: ErrorDetail | null;
  lastSuccessAt?: string | null;
  onRetry?: () => void;
  onOpenDiagnostics?: () => void;
  onOpenRbac?: () => void;
  onExplainRbac?: () => void;
}

export function RequestStateBanner({
  state,
  resourceLabel,
  scopeText,
  error,
  lastSuccessAt,
  onRetry,
  onOpenDiagnostics,
  onOpenRbac,
  onExplainRbac,
}: RequestStateBannerProps) {
  if (state === 'live' || state === 'idle') return null;

  if (state === 'loading') {
    return (
      <div className="state-banner info" role="status" aria-live="polite">
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Loader2 size={16} aria-hidden="true" />
          <span>
            Loading {resourceLabel} in {scopeText}...
          </span>
        </div>
      </div>
    );
  }

  if (state === 'refreshing') {
    return (
      <div className="state-banner info" role="status" aria-live="polite">
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <RefreshCw size={15} aria-hidden="true" />
          <span>Refreshing {resourceLabel} in {scopeText}...</span>
        </div>
      </div>
    );
  }

  if (state === 'stale') {
    return (
      <div className="state-banner stale" role="status" aria-live="polite">
        <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8 }}>
          <ClockAlert size={16} aria-hidden="true" style={{ marginTop: 2 }} />
          <div>
            <strong>Showing read-only cached data</strong>
            {lastSuccessAt ? ` from ${new Date(lastSuccessAt).toLocaleTimeString()}` : ''}.{' '}
            {error?.message ?? 'Live updates are paused while the cluster is unreachable.'}
          </div>
        </div>
        {onRetry && (
          <button type="button" className="btn" style={{ flexShrink: 0 }} onClick={onRetry}>
            Retry now
          </button>
        )}
      </div>
    );
  }

  if (state === 'offline') {
    return (
      <div className="state-banner danger" role="alert">
        <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8 }}>
          <WifiOff size={16} aria-hidden="true" style={{ marginTop: 2 }} />
          <div>
            <strong>Cluster unreachable (Offline).</strong>{' '}
            {error?.message ?? `Cannot reach API server for ${resourceLabel}.`}{' '}
            {lastSuccessAt ? `Last verified contact: ${new Date(lastSuccessAt).toLocaleString()}.` : ''}
            {error?.nextStep ? ` ${error.nextStep}` : ''}
          </div>
        </div>
        <div className="toolbar-row" style={{ flexShrink: 0 }}>
          {onRetry && (
            <button type="button" className="btn" onClick={onRetry}>
              Retry connection
            </button>
          )}
          {onOpenDiagnostics && (
            <button type="button" className="btn btn-quiet" onClick={onOpenDiagnostics}>
              Diagnostics
            </button>
          )}
        </div>
      </div>
    );
  }

  if (state === 'unauthorized') {
    return (
      <div className="state-banner warning" role="alert">
        <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8 }}>
          <ShieldBan size={16} aria-hidden="true" style={{ marginTop: 2 }} />
          <div>
            <strong>Access denied (401/403).</strong>{' '}
            {error?.message ?? `You do not have permission to read ${resourceLabel} in ${scopeText}.`}{' '}
            {error?.nextStep ?? ''}
          </div>
        </div>
        <div className="toolbar-row" style={{ flexShrink: 0 }}>
          {onExplainRbac && (
            <button type="button" className="btn btn-ai" onClick={onExplainRbac}>
              <BrainCircuit size={13} aria-hidden="true" />
              Explain &amp; Draft Least-Privilege Role
            </button>
          )}
          {onOpenRbac && (
            <button type="button" className="btn" onClick={onOpenRbac}>
              Inspect Access/RBAC
            </button>
          )}
          {onRetry && (
            <button type="button" className="btn btn-quiet" onClick={onRetry}>
              Retry
            </button>
          )}
        </div>
      </div>
    );
  }

  if (state === 'not_found') {
    return (
      <div className="state-banner warning" role="status" aria-live="polite">
        <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8 }}>
          <FileQuestion size={16} aria-hidden="true" style={{ marginTop: 2 }} />
          <div>
            <strong>Not found (404).</strong>{' '}
            {error?.message ?? `${resourceLabel} was not found in ${scopeText}.`}
          </div>
        </div>
        {onRetry && (
          <button type="button" className="btn" onClick={onRetry}>
            Refresh
          </button>
        )}
      </div>
    );
  }

  return (
    <div className="state-banner danger" role="alert">
      <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8 }}>
        <OctagonAlert size={16} aria-hidden="true" style={{ marginTop: 2 }} />
        <div>
          <strong>Failed to load {resourceLabel}.</strong>{' '}
          {error?.message ?? 'Unexpected error occurred.'}
          {error?.correlationId ? ` (Ref: ${error.correlationId.slice(0, 8)})` : ''}
        </div>
      </div>
      {onRetry && (
        <button type="button" className="btn" style={{ flexShrink: 0 }} onClick={onRetry}>
          Retry
        </button>
      )}
    </div>
  );
}
