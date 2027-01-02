import { useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  BrainCircuit,
  Check,
  Copy,
  Edit3,
  GitBranch,
  RotateCw,
  ShieldAlert,
  Square,
  Terminal,
  Trash2,
} from 'lucide-react';
import { AiMarkdown } from './AiMarkdown';
import { withRealNames } from './hiddenNames';
import { withoutSuggestedQuestions } from './useAiSession';
import { gitOpsOwnerName } from '@/types/ipc';
import type {
  AiAnalysisStructuredResult,
  AiAnswerEnd,
  AiCitation,
  AiDraftRemediation,
  AiTokenUsage,
  ErrorDetail,
  GitOpsOwner,
  HiddenName,
  MutationRequest,
  RequestState,
} from '@/types/ipc';

interface AiAnalysisCardProps {
  title: string;
  question?: string | null;
  /** The names and addresses that were hidden from the AI. */
  names: HiddenName[];
  modelLabel?: string | null;
  endpointHost?: string | null;
  streaming: boolean;
  /** The answer ended early, because something stopped it. */
  stopped?: boolean;
  streamText: string;
  result: AiAnalysisStructuredResult | null;
  errorState: RequestState | null;
  errorDetail: ErrorDetail | null;
  usage: AiTokenUsage | null;
  durationMs: number | null;
  answerEnd: AiAnswerEnd | null;
  /** The evidence that did not fit the request. */
  missing?: string | null;
  /** A limit that it would fit. */
  roomierLimit?: number | null;
  onRaiseLimit?: (maxContextTokens: number) => void;
  /** The user sees the context of each question before it is sent. */
  reviewFirst?: boolean;
  gitOpsOwner?: GitOpsOwner | null;
  onStop: () => void;
  onRegenerate: () => void;
  onClear: () => void;
  /** Asks one of the questions that the AI suggests. */
  onAsk?: (question: string) => void;
  onClickCitation?: (citation: AiCitation) => void;
  onOpenYamlDraft?: (yamlContent: string) => void;
  onPreviewDraftMutation?: (req: MutationRequest) => void;
  onLoadDiagnosticExec?: (namespace: string, podName: string, container: string | null, command: string[]) => void;
  onOpenSettings?: () => void;
}

function formatShellArg(arg: string): string {
  if (arg.length === 0) return '""';
  if (/[\s"'\\]/.test(arg)) {
    return `"${arg.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;
  }
  return arg;
}

export function formatShellCommand(argv: string[]): string {
  return argv.map(formatShellArg).join(' ');
}

const INCOMPLETE: Record<Exclude<AiAnswerEnd, 'finished'>, { reason: string; nextStep: string }> = {
  tokenLimit: {
    reason: 'The model ran out of tokens.',
    nextStep: 'Raise Max Output Tokens in AI Settings or attach less context, then try again.',
  },
  contentFilter: {
    reason: "The AI provider's content filter stopped it.",
    nextStep: 'Change the question or attach less context, or choose another model in AI Settings.',
  },
  interrupted: {
    reason: 'The AI server stopped before it was done.',
    nextStep: 'Try again. If it keeps happening, check the AI server.',
  },
};

export function AiAnalysisCard({
  title,
  question = null,
  modelLabel,
  endpointHost,
  streaming,
  stopped = false,
  streamText,
  result,
  names,
  errorState,
  errorDetail,
  usage,
  durationMs,
  answerEnd,
  missing = null,
  roomierLimit = null,
  onRaiseLimit,
  reviewFirst = false,
  gitOpsOwner = null,
  onStop,
  onRegenerate,
  onClear,
  onAsk,
  onClickCitation,
  onOpenYamlDraft,
  onPreviewDraftMutation,
  onLoadDiagnosticExec,
  onOpenSettings,
}: AiAnalysisCardProps) {
  const incomplete = answerEnd && answerEnd !== 'finished' ? INCOMPLETE[answerEnd] : null;
  const [copied, setCopied] = useState(false);
  const [copiedDraftIdx, setCopiedDraftIdx] = useState<number | null>(null);
  const [liveStatus, setLiveStatus] = useState('');
  const stillGeneratingTimerRef = useRef<number | null>(null);
  const prevStreamingRef = useRef(false);
  const cardRef = useRef<HTMLElement>(null);
  useEffect(() => {
    // The card replaces the button that was pressed, so the keyboard continues here
    if (document.activeElement === document.body) cardRef.current?.focus({ preventScroll: true });
  }, []);

  // Narrator-safe, throttled lifecycle-only aria-live announcements (NEVER on streaming prose)
  useEffect(() => {
    if (streaming && !prevStreamingRef.current) {
      setLiveStatus(`AI analysis started for ${title}.`);
      stillGeneratingTimerRef.current = window.setInterval(() => {
        setLiveStatus('AI analysis still generating...');
      }, 12_000);
    } else if (!streaming && prevStreamingRef.current) {
      if (stillGeneratingTimerRef.current !== null) {
        window.clearInterval(stillGeneratingTimerRef.current);
        stillGeneratingTimerRef.current = null;
      }
      if (errorDetail) {
        setLiveStatus(`AI analysis failed: ${errorDetail.message}`);
      } else if (incomplete) {
        setLiveStatus(`AI analysis for ${title} is incomplete. ${incomplete.reason}`);
      } else if (result && !stopped) {
        setLiveStatus(`AI analysis complete for ${title}.`);
      } else {
        setLiveStatus('AI analysis stopped.');
      }
    }
    prevStreamingRef.current = streaming;
    return () => {
      if (stillGeneratingTimerRef.current !== null) {
        window.clearInterval(stillGeneratingTimerRef.current);
        stillGeneratingTimerRef.current = null;
      }
    };
  }, [streaming, stopped, title, result, errorDetail, incomplete]);

  const answerOfAi = result?.rawMarkdown || withoutSuggestedQuestions(streamText);
  const answer = withRealNames(answerOfAi, names);
  const displayedMarkdown = answer.trim() ? answer : '';
  const attribution = [endpointHost, modelLabel].filter(Boolean).join('/') || 'AI Assistant';

  const handleCopy = () => {
    if (!displayedMarkdown) return;
    void navigator.clipboard?.writeText(displayedMarkdown);
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1500);
  };

  const renderDraftCard = (draft: AiDraftRemediation, idx: number) => {
    const isGitOps = Boolean(gitOpsOwner);
    if (draft.kind === 'diagnosticExec') {
      const cmdLine = formatShellCommand(draft.command);
      return (
        <div key={idx} className="ai-draft-card">
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            <strong style={{ fontSize: '0.82rem' }}>{draft.title}</strong>
            <span className="status-pill warning">Proposed Command · Does Not Auto-Run</span>
          </div>
          {draft.rationale && (
            <p style={{ margin: 0, fontSize: '0.78rem', color: 'var(--wackops-ink-muted)' }}>
              {draft.rationale}
            </p>
          )}
          <pre className="code-box wrap" style={{ margin: 0, fontSize: '0.76rem' }}>
            {cmdLine}
          </pre>
          <div className="toolbar-row">
            <button
              type="button"
              className="btn"
              onClick={() => {
                void navigator.clipboard?.writeText(cmdLine);
                setCopiedDraftIdx(idx);
                window.setTimeout(() => setCopiedDraftIdx((cur) => (cur === idx ? null : cur)), 1500);
              }}
            >
              {copiedDraftIdx === idx ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
              {copiedDraftIdx === idx ? 'Copied' : 'Copy'}
            </button>
            {onLoadDiagnosticExec && (
              <button
                type="button"
                className="btn btn-ai"
                onClick={() =>
                  onLoadDiagnosticExec(draft.namespace, draft.podName, draft.container ?? null, draft.command)
                }
              >
                <Terminal size={13} aria-hidden="true" />
                Load into Exec input (does not run)
              </button>
            )}
          </div>
        </div>
      );
    }

    const yamlText =
      draft.kind === 'applyYamlPatch' || draft.kind === 'createYaml' ? draft.yamlContent : null;

    const toMutationRequest = (): MutationRequest => {
      switch (draft.kind) {
        case 'scale':
          return {
            contextId: draft.target.contextId,
            target: draft.target,
            mutationKind: 'scale',
            desiredReplicas: draft.desiredReplicas,
            yamlContent: null,
            configMapData: null,
            targetRevision: null,
            aiAttribution: attribution,
          };
        case 'restart':
          return {
            contextId: draft.target.contextId,
            target: draft.target,
            mutationKind: 'restart',
            desiredReplicas: null,
            yamlContent: null,
            configMapData: null,
            targetRevision: null,
            aiAttribution: attribution,
          };
        case 'patchConfigMap':
          return {
            contextId: draft.target.contextId,
            target: draft.target,
            mutationKind: 'patchConfigMap',
            desiredReplicas: null,
            yamlContent: null,
            configMapData: draft.configMapData,
            targetRevision: null,
            aiAttribution: attribution,
          };
        // The AI only guesses whether the object exists. The preview finds out.
        case 'applyYamlPatch':
        case 'createYaml':
          return {
            contextId: draft.target.contextId,
            target: draft.target,
            mutationKind: 'patchYaml',
            desiredReplicas: null,
            yamlContent: draft.yamlContent,
            configMapData: null,
            targetRevision: null,
            aiAttribution: attribution,
          };
      }
    };

    return (
      <div key={idx} className="ai-draft-card">
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
          <strong style={{ fontSize: '0.82rem' }}>{draft.title}</strong>
          <div style={{ display: 'inline-flex', gap: 6, flexWrap: 'wrap' }}>
            <span className="status-pill warning">Proposed Draft · Not Applied</span>
            {isGitOps && gitOpsOwner && (
              <span className="status-pill info" title={`Managed by ${gitOpsOwnerName(gitOpsOwner)}`}>
                <GitBranch size={12} aria-hidden="true" />
                {gitOpsOwner.tool} managed - live apply may drift
              </span>
            )}
          </div>
        </div>
        {draft.rationale && (
          <p style={{ margin: 0, fontSize: '0.78rem', color: 'var(--wackops-ink-muted)' }}>
            {draft.rationale}
          </p>
        )}
        {yamlText && (
          <pre className="code-box wrap" style={{ margin: 0, maxHeight: 190, fontSize: '0.75rem' }}>
            {yamlText}
          </pre>
        )}
        <div className="toolbar-row">
          {yamlText && (
            <button
              type="button"
              className={isGitOps ? 'btn btn-action' : 'btn'}
              onClick={() => {
                void navigator.clipboard?.writeText(yamlText);
                setCopiedDraftIdx(idx);
                window.setTimeout(() => setCopiedDraftIdx((cur) => (cur === idx ? null : cur)), 1500);
              }}
            >
              {copiedDraftIdx === idx ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
              {copiedDraftIdx === idx ? 'Copied' : isGitOps ? 'Copy GitOps Patch' : 'Copy YAML'}
            </button>
          )}
          {draft.kind === 'applyYamlPatch' && onOpenYamlDraft && (
            <button
              type="button"
              className="btn"
              onClick={() => onOpenYamlDraft(draft.yamlContent)}
            >
              <Edit3 size={13} aria-hidden="true" />
              Open in YAML Editor
            </button>
          )}
          {onPreviewDraftMutation && (
            <button
              type="button"
              className={isGitOps ? 'btn' : 'btn btn-primary'}
              onClick={() => onPreviewDraftMutation(toMutationRequest())}
            >
              <ShieldAlert size={13} aria-hidden="true" />
              {isGitOps ? 'Preview live hotfix' : 'Preview in Mutation Dialog'}
            </button>
          )}
        </div>
      </div>
    );
  };

  return (
    <article ref={cardRef} tabIndex={-1} className="ai-card" aria-label={`AI analysis: ${title}`}>
      {/* Single polite lifecycle-only status announcer for screen readers / Narrator */}
      <div role="status" aria-live="polite" className="visually-hidden">
        {liveStatus}
      </div>

      <div className="ai-card-header">
        <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
          <span className="status-pill ai">
            <BrainCircuit size={12} aria-hidden="true" />
            AI Hypothesis · Advisory
          </span>
          <strong style={{ fontSize: '0.84rem' }}>{title}</strong>
          {modelLabel && (
            <span className="status-pill stale mono" style={{ fontSize: '0.72rem' }}>
              {modelLabel}
            </span>
          )}
        </div>

        <div style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
          {streaming ? (
            <button type="button" className="btn btn-danger" style={{ padding: '3px 9px' }} onClick={onStop}>
              <Square size={12} aria-hidden="true" />
              Stop generating
            </button>
          ) : (
            <>
              {(displayedMarkdown || !errorDetail) && (
                <>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    style={{ padding: '3px 7px' }}
                    title={
                      reviewFirst
                        ? 'Shows the context of the same question again. Nothing is sent before you press Send.'
                        : 'Sends the same question again'
                    }
                    onClick={onRegenerate}
                  >
                    <RotateCw size={13} aria-hidden="true" />
                    {reviewFirst ? 'Review and ask again' : 'Ask again'}
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    style={{ padding: '3px 7px' }}
                    disabled={!displayedMarkdown}
                    onClick={handleCopy}
                  >
                    {copied ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
                    {copied ? 'Copied' : 'Copy'}
                  </button>
                </>
              )}
              <button
                type="button"
                className="btn btn-quiet"
                style={{ padding: '3px 7px' }}
                aria-label="Clear AI analysis"
                onClick={onClear}
              >
                <Trash2 size={13} aria-hidden="true" />
              </button>
            </>
          )}
        </div>
      </div>

      {question && <p className="ai-question">{withRealNames(question, names)}</p>}

      {errorDetail && (
        <div className="state-banner danger" role="alert">
          <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8 }}>
            <AlertTriangle size={15} aria-hidden="true" style={{ flexShrink: 0, marginTop: 2 }} />
            <div>
              <strong>
                {errorState === 'unauthorized'
                  ? 'AI Authentication Failed'
                  : errorState === 'offline'
                    ? 'AI Endpoint Unreachable'
                    : errorDetail.code === 'AI_RATE_LIMITED' || errorDetail.code === 'AI_QUOTA_EXHAUSTED'
                      ? 'AI Rate Limit / Quota Exceeded'
                      : errorDetail.code === 'AI_CONTEXT_TOO_LARGE'
                        ? 'Token Limit Exceeded'
                        : errorDetail.code === 'AI_NO_ANSWER'
                          ? 'No Answer From the Model'
                          : 'AI Request Failed'}
              </strong>{' '}
              {errorDetail.message}
              {errorDetail.nextStep ? ` ${errorDetail.nextStep}` : ''}
            </div>
          </div>
          <div className="toolbar-row" style={{ flexShrink: 0 }}>
            {errorDetail.retryable && (
              <button type="button" className="btn" onClick={onRegenerate}>
                Retry
              </button>
            )}
            {onOpenSettings && (
              <button type="button" className="btn btn-quiet" onClick={onOpenSettings}>
                AI Settings
              </button>
            )}
          </div>
        </div>
      )}

      {!streaming && stopped && !errorDetail && (
        <div className="state-banner warning">
          <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8 }}>
            <AlertTriangle size={15} aria-hidden="true" style={{ flexShrink: 0, marginTop: 2 }} />
            <div>
              <strong>{displayedMarkdown ? 'This answer is incomplete.' : 'There is no answer.'}</strong> It was stopped
              before it was done.
            </div>
          </div>
        </div>
      )}

      {!streaming && incomplete && (
        <div className="state-banner warning">
          <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8 }}>
            <AlertTriangle size={15} aria-hidden="true" style={{ flexShrink: 0, marginTop: 2 }} />
            <div>
              <strong>This answer is incomplete.</strong> {incomplete.reason} {incomplete.nextStep}
            </div>
          </div>
          <div className="toolbar-row" style={{ flexShrink: 0 }}>
            <button type="button" className="btn" onClick={onRegenerate}>
              Retry
            </button>
            {onOpenSettings && (
              <button type="button" className="btn btn-quiet" onClick={onOpenSettings}>
                AI Settings
              </button>
            )}
          </div>
        </div>
      )}

      {streaming && !displayedMarkdown && (
        <div style={{ fontSize: '0.8rem', color: 'var(--wackops-ink-muted)', padding: '6px 0' }}>
          Waiting for the answer from {endpointHost ?? 'the AI server'}. Some models think for a while first.
          <span className="ai-stream-cursor" aria-hidden="true" />
        </div>
      )}

      {displayedMarkdown && (
        <div>
          <AiMarkdown
            markdown={displayedMarkdown}
            citations={result?.citations ?? []}
            onClickCitation={onClickCitation}
          />
          {streaming && <span className="ai-stream-cursor" aria-hidden="true" />}
        </div>
      )}

      {displayedMarkdown && missing && (
        <div className="ai-names-note ai-missing-note">
          <p>The AI did not see everything. {missing}</p>
          {roomierLimit && onRaiseLimit && !streaming && (
            <button
              type="button"
              className="btn"
              title="Sends the same question with more of its evidence. The model must support this limit."
              onClick={() => onRaiseLimit(roomierLimit)}
            >
              {reviewFirst ? 'Review and ask again' : 'Ask again'} with up to {roomierLimit.toLocaleString()} tokens
            </button>
          )}
        </div>
      )}

      {answer !== answerOfAi && (
        <p className="ai-names-note">
          Names and addresses are filled in on this computer. The AI only saw placeholders such as [IP_1].
        </p>
      )}

      {result && result.citations.length > 0 && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
          <span style={{ fontSize: '0.73rem', fontWeight: 600, color: 'var(--wackops-ink-muted)' }}>
            Evidence Citations (Rust-verified against sent context)
          </span>
          <div className="ai-citation-row">
            {result.citations
              .filter((cite, idx, arr) => {
                const dedupKey = `${cite.kind}|${cite.targetLabel}|${cite.verified}`;
                return (
                  arr.findIndex((other) => `${other.kind}|${other.targetLabel}|${other.verified}` === dedupKey) === idx
                );
              })
              .map((cite, idx) =>
                cite.verified && onClickCitation ? (
                  <button
                    key={`${cite.tag}-${idx}`}
                    type="button"
                    className="ai-citation-chip"
                    onClick={() => onClickCitation(cite)}
                  >
                    {cite.targetLabel}
                  </button>
                ) : (
                  <span
                    key={`${cite.tag}-${idx}`}
                    className={`ai-citation-chip${cite.verified ? '' : ' unverified'}`}
                  >
                    {cite.targetLabel}
                    {cite.verified ? '' : ' (unverified)'}
                  </span>
                ),
              )}
          </div>
        </div>
      )}

      {result && result.drafts.length > 0 && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          <span style={{ fontSize: '0.74rem', fontWeight: 700, color: 'var(--wackops-ink-muted)' }}>
            Proposed Draft Remediations (Untrusted - Human Preview Required)
          </span>
          {result.drafts.map((d, idx) => renderDraftCard(d, idx))}
        </div>
      )}

      {onAsk && result && result.followUps.length > 0 && (
        <div className="ai-next" role="group" aria-label="Ask next">
          <span aria-hidden="true">Ask next</span>
          {result.followUps.map((next) => (
            <button key={next} type="button" className="btn" onClick={() => onAsk(next)}>
              {withRealNames(next, names)}
            </button>
          ))}
        </div>
      )}

      {!streaming && (durationMs !== null || usage?.totalTokens) && (
        <div
          className="tabular"
          style={{
            display: 'flex',
            alignItems: 'center',
            gap: 10,
            flexWrap: 'wrap',
            fontSize: '0.73rem',
            color: 'var(--wackops-ink-muted)',
            borderTop: '1px solid var(--wackops-border-subtle)',
            paddingTop: 6,
          }}
        >
          {durationMs !== null && (
            <span>
              {incomplete ? 'Stopped after' : 'Completed in'} {(durationMs / 1000).toFixed(1)}s
            </span>
          )}
          {usage?.totalTokens && (
            <span>
              Tokens: {usage.promptTokens ?? '?'} in / {usage.completionTokens ?? '?'} out ({usage.totalTokens} total)
            </span>
          )}
        </div>
      )}
    </article>
  );
}
