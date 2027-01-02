import { useId, useRef, useState } from 'react';
import {
  AlertTriangle,
  ChevronDown,
  ChevronRight,
  Eye,
  Globe,
  HardDrive,
  Send,
  ShieldCheck,
} from 'lucide-react';
import type { PreparedPromptManifest } from '@/types/ipc';
import { missingEvidence, totalRedactions } from '@/types/ipc';

export const PSEUDONYMIZED = 'private IPv4 addresses, internal hostnames, emails and user names in paths';
export const STILL_VISIBLE =
  'Names of resources, namespaces, labels and other fields, public and IPv6 addresses, hostnames without an internal ending such as .svc or .local, and any part of a user name after a space';

interface AiContextManifestProps {
  manifest: PreparedPromptManifest;
  /** A change is being worked in, so this manifest is no longer the one to send. */
  preparing: boolean;
  onToggleAttachment: (attachmentId: string, enabled: boolean) => void;
  onToggleScrubPii: (enabled: boolean) => void;
  onRaiseLimit: (maxContextTokens: number) => void;
  onSend: () => void;
  onCancel?: () => void;
}

export function AiContextManifest({
  manifest,
  preparing,
  onToggleAttachment,
  onToggleScrubPii,
  onRaiseLimit,
  onSend,
  onCancel,
}: AiContextManifestProps) {
  const [expanded, setExpanded] = useState(manifest.egressPolicy === 'ask');
  const [previewId, setPreviewId] = useState<string | null>(null);
  const maskingNoteId = useId();
  const limitNoteId = useId();
  const toggleRef = useRef<HTMLButtonElement>(null);

  const isLocal = manifest.endpointClass === 'loopback' || manifest.endpointClass === 'privateNetwork';
  const redactionCount = totalRedactions(manifest.redactionStats);
  const includedCount = manifest.attachments.filter((a) => a.included).length;
  const pct = Math.min(
    100,
    Math.round((manifest.estimatedTokens / Math.max(1, manifest.maxContextTokens)) * 100),
  );
  const missing = missingEvidence(manifest);
  const isOverLimit = manifest.estimatedTokens > manifest.maxContextTokens;
  const activePreview = manifest.attachments.find((a) => a.id === previewId) ?? null;

  return (
    <section className="ai-manifest-bar" aria-label="AI context egress manifest">
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
        <button
          ref={toggleRef}
          type="button"
          className="btn btn-quiet"
          style={{ padding: '2px 4px', minHeight: 24, fontWeight: 600, fontSize: '0.8rem', color: 'var(--wackops-ai-text)' }}
          aria-expanded={expanded}
          onClick={() => setExpanded((v) => !v)}
        >
          {expanded ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
          <span>
            Context to send ({includedCount}/{manifest.attachments.length} attachments)
          </span>
        </button>

        <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
          <span
            className={`status-pill ${isLocal ? 'healthy' : 'warning'}`}
            title={`Endpoint host: ${manifest.endpointHost} (${manifest.endpointClass})`}
          >
            {isLocal ? <HardDrive size={12} aria-hidden="true" /> : <Globe size={12} aria-hidden="true" />}
            {manifest.endpointClass === 'loopback'
              ? `Local · ${manifest.endpointHost}`
              : manifest.endpointClass === 'privateNetwork'
                ? `Private · ${manifest.endpointHost}`
                : `External Cloud · ${manifest.endpointHost}`}
          </span>
          <span className="status-pill ai tabular" title="Secrets, tokens, keys, and metadata stripped before egress">
            <ShieldCheck size={12} aria-hidden="true" />
            {redactionCount} redacted
          </span>
          <span className="status-pill stale tabular">
            ~{manifest.estimatedTokens.toLocaleString()} / {manifest.maxContextTokens.toLocaleString()} tok
          </span>
        </div>
      </div>

      <div className="ai-token-meter" aria-hidden="true">
        <div
          className={`ai-token-meter-fill${pct >= 85 ? ' warn' : ''}`}
          style={{ width: `${pct}%` }}
        />
      </div>

      {manifest.warnings.length > 0 && (
        <div className="state-banner warning" style={{ padding: '6px 10px', fontSize: '0.78rem' }}>
          <div style={{ display: 'flex', alignItems: 'flex-start', gap: 6 }}>
            <AlertTriangle size={14} aria-hidden="true" style={{ flexShrink: 0, marginTop: 2 }} />
            <div>{manifest.warnings.join(' ')}</div>
          </div>
        </div>
      )}

      {expanded && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap', fontSize: '0.76rem' }}>
            <span style={{ color: 'var(--wackops-ink-muted)' }}>
              Model: <strong className="mono">{manifest.model}</strong> ({manifest.profileName})
            </span>
            <label style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}>
              <input
                type="checkbox"
                checked={manifest.scrubNetworkAndPii}
                aria-describedby={maskingNoteId}
                onChange={(e) => onToggleScrubPii(e.target.checked)}
              />
              Pseudonymize {PSEUDONYMIZED}
            </label>
          </div>
          <p id={maskingNoteId} style={{ margin: 0, fontSize: '0.74rem', color: 'var(--wackops-ink-muted)' }}>
            {manifest.scrubNetworkAndPii
              ? `${STILL_VISIBLE} stay visible to the AI server.`
              : 'Apart from secrets, names and addresses are sent as they are.'}
          </p>

          <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            {manifest.attachments.map((att) => (
              <div
                key={att.id}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: '2px 8px',
                  padding: '5px 8px',
                  borderRadius: 5,
                  background: 'var(--wackops-bg-surface)',
                  border: '1px solid var(--wackops-border-subtle)',
                  fontSize: '0.78rem',
                }}
              >
                <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6, minWidth: 0, flex: '1 1 180px' }}>
                  <input
                    type="checkbox"
                    checked={att.included || att.leftOut}
                    onChange={(e) => onToggleAttachment(att.id, e.target.checked)}
                  />
                  <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {att.label}
                  </span>
                  {(att.leftOut || att.truncated) && (
                    <span className="status-pill warning">{att.leftOut ? 'Left out' : 'Shortened'}</span>
                  )}
                </label>
                <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                  <span className="tabular" style={{ fontSize: '0.72rem', color: 'var(--wackops-ink-muted)' }}>
                    ~{att.estimatedTokens} tok
                  </span>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    style={{ padding: '2px 6px', minHeight: 22, fontSize: '0.73rem' }}
                    aria-pressed={previewId === att.id}
                    onClick={() => setPreviewId((cur) => (cur === att.id ? null : att.id))}
                  >
                    <Eye size={12} aria-hidden="true" />
                    Preview
                  </button>
                </div>
              </div>
            ))}
          </div>

          {activePreview && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
              <div style={{ fontSize: '0.74rem', fontWeight: 600, color: 'var(--wackops-ink-muted)' }}>
                Exact redacted payload for {activePreview.label}:
              </div>
              <pre className="code-box wrap" style={{ margin: 0, maxHeight: 180, fontSize: '0.74rem' }}>
                {activePreview.redactedPreview}
              </pre>
            </div>
          )}
        </div>
      )}

      {(missing || isOverLimit) && (
        <div className="state-banner warning ai-shortened">
          <AlertTriangle size={14} aria-hidden="true" />
          <div id={limitNoteId}>
            <strong>
              {!missing
                ? `This is more than the limit of ${manifest.maxContextTokens.toLocaleString()} tokens.`
                : manifest.roomierLimit
                  ? `The AI will not see everything within ${manifest.maxContextTokens.toLocaleString()} tokens.`
                  : 'The AI will not see everything, because this is the most that WackOps sends at once.'}
            </strong>{' '}
            {missing} {manifest.roomierLimit && 'A larger limit holds for this conversation. The model must support it.'}
          </div>
          {manifest.roomierLimit && (
            <button
              type="button"
              className="btn"
              disabled={preparing}
              onClick={() => {
                // This button goes away
                toggleRef.current?.focus();
                onRaiseLimit(manifest.roomierLimit!);
              }}
            >
              Allow {manifest.roomierLimit.toLocaleString()} tokens
            </button>
          )}
        </div>
      )}

      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'flex-end', gap: 8 }}>
        {onCancel && (
          <button type="button" className="btn btn-quiet" onClick={onCancel}>
            Dismiss
          </button>
        )}
        <button
          type="button"
          className="btn btn-ai"
          disabled={preparing}
          aria-describedby={missing || isOverLimit ? limitNoteId : undefined}
          onClick={onSend}
        >
          <Send size={13} aria-hidden="true" />
          {preparing ? 'Preparing...' : `Send to ${manifest.endpointHost}`}
        </button>
      </div>
    </section>
  );
}
