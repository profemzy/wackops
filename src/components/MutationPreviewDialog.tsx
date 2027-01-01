import { useEffect, useRef, useState } from 'react';
import { AlertTriangle, BrainCircuit, CheckCircle2, GitBranch, Lock, ShieldBan, X } from 'lucide-react';
import { GitPatchSection } from '@/components/GitPatchSection';
import { errorText } from '@/errorText';
import { gitOpsDriftWarning, gitOpsOwnerName } from '@/types/ipc';
import type { ActionExecutionResult, ActionPreview, GitPatch, MutationKind } from '@/types/ipc';

/** Git needs a whole file for these instead of a patch. */
const WITHOUT_PATCH: MutationKind[] = ['createYaml', 'delete', 'rolloutUndo'];

type PatchState = { previewId: string } & (
  | { status: 'loading' }
  | { status: 'failed'; error: string }
  | { status: 'ready'; patch: GitPatch }
);

interface MutationPreviewDialogProps {
  preview: ActionPreview | null;
  aiAttribution?: string | null;
  executing: boolean;
  refreshing: boolean;
  error: { title: string; message: string } | null;
  onCancel: () => void;
  onConfirm: (confirmationText: string | null) => Promise<ActionExecutionResult | void>;
  onRefresh: () => void;
  onGetGitPatch: () => Promise<GitPatch>;
  onExplainRbacDenial?: (reason: string) => void;
}

export function MutationPreviewDialog({
  preview,
  aiAttribution = null,
  executing,
  refreshing,
  error,
  onCancel,
  onConfirm,
  onRefresh,
  onGetGitPatch,
  onExplainRbacDenial,
}: MutationPreviewDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const [typed, setTyped] = useState({ previewId: '', text: '' });
  const [patchState, setPatchState] = useState<PatchState | null>(null);

  useEffect(() => {
    const el = dialogRef.current;
    if (!el) return;
    if (preview) {
      if (!el.open) el.showModal();
      // The safe default, also when a failure or refresh disables or removes the focused button
      cancelRef.current?.focus();
    } else if (el.open) {
      el.close();
    }
  }, [preview, error]);

  if (!preview) {
    return <dialog ref={dialogRef} aria-label="Change preview" />;
  }

  // Typed text counts only for the preview it was entered for, never for a refreshed one
  const confirmInput = typed.previewId === preview.previewId ? typed.text : '';
  const typedOk = !preview.requiresTypedConfirmation || confirmInput === preview.target.name;
  const busy = executing || refreshing;
  const owner = preview.gitopsOwner ?? null;
  const { previewId } = preview;
  const gitPatch = patchState?.previewId === previewId ? patchState : null;
  const offersPatch =
    !preview.isNoop &&
    !owner?.createdFrom &&
    preview.target.kind !== 'Secret' &&
    !WITHOUT_PATCH.includes(preview.mutationKind);
  const loadPatch = async () => {
    setPatchState({ previewId, status: 'loading' });
    let next: PatchState;
    try {
      next = { previewId, status: 'ready', patch: await onGetGitPatch() };
    } catch (err) {
      next = { previewId, status: 'failed', error: errorText(err) };
    }
    setPatchState((now) => (now?.previewId === previewId ? next : now));
  };
  const applyEnabled = preview.canExecute && typedOk && !busy && !error;
  const refreshButton = (
    <button type="button" className="btn" style={{ flexShrink: 0 }} disabled={busy} onClick={onRefresh}>
      {refreshing ? 'Refreshing...' : 'Refresh preview'}
    </button>
  );

  return (
    <dialog
      ref={dialogRef}
      aria-labelledby="preview-dialog-title"
      onCancel={(e) => {
        e.preventDefault();
        if (!busy) onCancel();
      }}
    >
      <div className="dialog-inner">
        <div className="dialog-header">
          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            <h1 id="preview-dialog-title">Preview change</h1>
            {aiAttribution && (
              <span className="status-pill ai" title={`Drafted by ${aiAttribution}`}>
                <BrainCircuit size={12} aria-hidden="true" />
                Source: AI Draft ({aiAttribution})
              </span>
            )}
          </div>
          <button
            type="button"
            className="btn btn-quiet"
            aria-label="Cancel preview"
            disabled={busy}
            onClick={onCancel}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>

        <div className="dialog-content">
          <div className="card" style={{ padding: 12 }}>
            <div className="kv-grid">
              <span className="kv-key">Context</span>
              <span className="kv-val mono">{preview.contextId}</span>
              <span className="kv-key">Target</span>
              <span className="kv-val mono">
                {preview.target.kind}/{preview.target.name}
                {preview.target.namespace ? ` (ns: ${preview.target.namespace})` : ' (cluster-scoped)'}
              </span>
              <span className="kv-key">Action</span>
              <span className="kv-val">{preview.summary}</span>
            </div>
          </div>

          {owner && (
            <div className="state-banner info">
              <span>
                <strong>Managed by {gitOpsOwnerName(owner)}.</strong> {gitOpsDriftWarning(owner)}
              </span>
            </div>
          )}

          <div className="toolbar-row">
            <span className={`status-pill ${preview.writeModeActive ? 'warning' : 'info'}`}>
              <Lock size={13} aria-hidden="true" />
              {preview.writeModeActive ? 'Write Mode armed' : 'Read-Only mode'}
            </span>
            <span
              className={`status-pill ${
                preview.rbacVerdict.status === 'allowed'
                  ? 'healthy'
                  : preview.rbacVerdict.status === 'denied'
                    ? 'danger'
                    : 'warning'
              }`}
            >
              {preview.rbacVerdict.status === 'allowed' ? (
                <CheckCircle2 size={13} aria-hidden="true" />
              ) : (
                <ShieldBan size={13} aria-hidden="true" />
              )}
              RBAC: {preview.rbacVerdict.status}
            </span>
            <span className={`status-pill ${preview.dryRunPassed ? 'healthy' : 'danger'}`}>
              {preview.dryRunPassed ? (
                <CheckCircle2 size={13} aria-hidden="true" />
              ) : (
                <AlertTriangle size={13} aria-hidden="true" />
              )}
              Dry-run: {preview.dryRunPassed ? 'passed' : 'failed'}
            </span>
          </div>

          {preview.securityWarnings && preview.securityWarnings.length > 0 && (
            <div className="state-banner danger" role="alert">
              <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8 }}>
                <AlertTriangle size={15} aria-hidden="true" style={{ flexShrink: 0, marginTop: 2 }} />
                <div>
                  <strong>Security risk warnings detected (typed confirmation required):</strong>
                  <ul style={{ margin: '4px 0 0', paddingLeft: 18 }}>
                    {preview.securityWarnings.map((w, i) => (
                      <li key={i}>{w}</li>
                    ))}
                  </ul>
                </div>
              </div>
            </div>
          )}

          {preview.blockedReason && (
            <div className="state-banner warning" role="alert">
              <span>{preview.blockedReason}</span>
              {preview.rbacVerdict.status === 'denied' && onExplainRbacDenial && (
                <button
                  type="button"
                  className="btn btn-ai"
                  style={{ flexShrink: 0 }}
                  onClick={() => {
                    const reason =
                      preview.rbacVerdict.status === 'denied'
                        ? preview.rbacVerdict.reason
                        : preview.blockedReason ?? 'RBAC denied';
                    onCancel();
                    onExplainRbacDenial(reason);
                  }}
                >
                  <BrainCircuit size={13} aria-hidden="true" />
                  Explain &amp; Draft Least-Privilege Role
                </button>
              )}
              {!error && refreshButton}
            </div>
          )}

          {error && (
            <div className="state-banner danger" role="alert">
              <span>
                <strong>{error.title}:</strong> {error.message}
              </span>
              {refreshButton}
            </div>
          )}

          <div>
            <h2 style={{ margin: '0 0 6px', fontSize: '0.85rem' }}>Expected effect</h2>
            <ul style={{ margin: 0, paddingLeft: 18, fontSize: '0.83rem' }}>
              {preview.impactLines.map((line, i) => (
                <li key={i}>{line}</li>
              ))}
            </ul>
            <p style={{ margin: '6px 0 0', fontSize: '0.78rem', color: 'var(--wackops-ink-muted)' }}>
              {preview.dryRunMessage}
            </p>
          </div>

          <div>
            <h2 style={{ margin: '0 0 6px', fontSize: '0.85rem' }}>Semantic diff</h2>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
              {preview.diffLines.length === 0 ? (
                <div className="diff-line">No field changes detected.</div>
              ) : (
                preview.diffLines.map((d, i) => (
                  <div key={i} className={`diff-line ${d.kind}`}>
                    {d.display}
                  </div>
                ))
              )}
            </div>
          </div>

          {gitPatch?.status === 'ready' && <GitPatchSection patch={gitPatch.patch} />}
          {gitPatch?.status === 'failed' && (
            <div className="state-banner danger" role="alert">
              <span>
                <strong>No patch for Git:</strong> {gitPatch.error}
              </span>
            </div>
          )}

          {preview.requiresTypedConfirmation && preview.canExecute && !error && (
            <div>
              <label htmlFor="confirm-resource-name" style={{ display: 'block', fontWeight: 600, marginBottom: 4 }}>
                Type <span className="mono">{preview.target.name}</span> to confirm this change:
              </label>
              <input
                id="confirm-resource-name"
                type="text"
                className="input mono"
                style={{ width: '100%' }}
                value={confirmInput}
                onChange={(e) => setTyped({ previewId: preview.previewId, text: e.target.value })}
                placeholder={preview.target.name}
                autoComplete="off"
              />
            </div>
          )}
        </div>

        <div className="dialog-footer">
          <button ref={cancelRef} type="button" className="btn" disabled={busy} onClick={onCancel}>
            Cancel
          </button>
          {offersPatch && gitPatch?.status !== 'ready' && (
            <button
              type="button"
              className={owner ? 'btn btn-primary' : 'btn'}
              disabled={busy || gitPatch?.status === 'loading'}
              onClick={() => void loadPatch()}
            >
              <GitBranch size={14} aria-hidden="true" />
              {gitPatch?.status === 'loading' ? 'Reading...' : 'Get patch for Git'}
            </button>
          )}
          <button
            type="button"
            className={preview.mutationKind === 'delete' ? 'btn btn-danger' : owner ? 'btn' : 'btn btn-primary'}
            disabled={!applyEnabled}
            onClick={() => void onConfirm(preview.requiresTypedConfirmation ? confirmInput : null)}
          >
            {executing
              ? 'Applying...'
              : preview.mutationKind === 'delete'
                ? 'Delete resource'
                : 'Apply change'}
          </button>
        </div>
      </div>
    </dialog>
  );
}
