import { useEffect, useRef, useState } from 'react';
import { BrainCircuit, ChevronDown, ChevronRight, ShieldCheck } from 'lucide-react';
import { getApi } from '@/api/client';
import { HealthBadge } from '@/components/StatusBadge';
import { AiContextManifest } from '@/components/ai/AiContextManifest';
import { AiAnalysisCard } from '@/components/ai/AiAnalysisCard';
import { AiConversation } from '@/components/ai/AiConversation';
import { whoCanDoWhat } from '@/components/ai/playbooks';
import { useAiSession } from '@/components/ai/useAiSession';
import { ResourceListView } from './ResourceListView';
import type { InspectorTab } from '@/components/inspector/ResourceInspector';
import type {
  AiAvailability,
  ContextInfo,
  ErrorDetail,
  Generation,
  MutationRequest,
  NamespaceScope,
  RbacCheckResult,
  RequestState,
  ResourceRef,
} from '@/types/ipc';
import { missingEvidence } from '@/types/ipc';

export interface ExternalRbacDenialTrigger {
  seq: number;
  verb: string;
  group: string;
  resource: string;
  namespace: string | null;
  reason: string;
}

interface RbacViewProps {
  context: ContextInfo | null;
  generation: Generation;
  aiGeneration?: Generation;
  scope: NamespaceScope;
  writeModeActive: boolean;
  selectedUid: string | null;
  inspectorOpen?: boolean;
  density: 'comfortable' | 'compact';
  aiAvailability?: AiAvailability;
  externalDenial?: ExternalRbacDenialTrigger | null;
  /** The view asks the AI about the denial once. It must not ask again when it is opened later. */
  onExternalDenialHandled?: () => void;
  onSelectResource: (ref: ResourceRef, initialTab?: InspectorTab) => void;
  onVisibleResourcesChange?: (refs: ResourceRef[]) => void;
  onPreviewMutation: (req: MutationRequest) => void;
  onOpenDiagnostics: () => void;
  onOpenAiSettings?: () => void;
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

export function RbacView({
  context,
  generation,
  aiGeneration,
  scope,
  writeModeActive,
  selectedUid,
  inspectorOpen = false,
  density,
  aiAvailability = 'unconfigured',
  externalDenial = null,
  onExternalDenialHandled,
  onSelectResource,
  onVisibleResourcesChange,
  onPreviewMutation,
  onOpenDiagnostics,
  onOpenAiSettings,
  onFreshness,
}: RbacViewProps) {
  const aiReady = aiAvailability === 'ready';
  const effectiveAiGen = aiGeneration ?? generation;
  const aiSession = useAiSession(context?.id ?? null, effectiveAiGen);
  const [verb, setVerb] = useState('delete');
  const [resource, setResource] = useState('pods');
  const [group, setGroup] = useState('');
  const [ns, setNs] = useState(scope.kind === 'single' ? scope.namespace : '');
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<RbacCheckResult | null>(null);
  const [checkerExpanded, setCheckerExpanded] = useState(true);
  const handledExternalSeqRef = useRef(0);
  const namespace = ns.trim();
  // From the request, because "Dismiss" brings the earlier question back
  const askedAccess = aiSession.lastRequest()?.attachments.find((a) => a.kind === 'namespaceAccess');
  const askedDenial = aiSession.lastRequest()?.attachments.find((a) => a.kind === 'rbacDenial');
  let aiTitle = 'RBAC Least-Privilege Diagnosis';
  if (askedAccess) aiTitle = `Access in namespace ${askedAccess.namespace}`;
  else if (askedDenial) {
    const where = askedDenial.namespace ? `in namespace ${askedDenial.namespace}` : 'in the whole cluster';
    aiTitle += `: ${askedDenial.verb} ${askedDenial.resource} ${where}`;
  }

  const triggerRbacAi = (denial: {
    verb: string;
    group: string;
    resource: string;
    subresource?: string | null;
    namespace?: string | null;
    name?: string | null;
    reason: string;
  }) => {
    if (!aiReady || !context) return;
    void aiSession.prepare({
      contextId: context.id,
      generation: effectiveAiGen,
      taskKind: 'diagnoseRbac',
      userPrompt: `Explain why '${denial.verb}' on '${denial.resource}' was denied and draft a minimal least-privilege Kubernetes Role (or ClusterRole if cluster-scoped) YAML block.`,
      attachments: [
        {
          kind: 'rbacDenial',
          verb: denial.verb,
          group: denial.group,
          resource: denial.resource,
          subresource: denial.subresource ?? null,
          namespace: denial.namespace ?? null,
          name: denial.name ?? null,
          reason: denial.reason,
        },
      ],
    });
  };

  const isReading =
    aiSession.state.preparing && (!aiSession.state.manifest || aiSession.state.manifestConsumed);

  const askWhoCanDoWhat = () => {
    if (!context) return;
    void aiSession.prepare({
      contextId: context.id,
      generation: effectiveAiGen,
      taskKind: 'askQuestion',
      userPrompt: whoCanDoWhat(namespace),
      attachments: [{ kind: 'namespaceAccess', namespace }],
    });
  };

  useEffect(() => {
    if (aiReady && context && externalDenial && externalDenial.seq > handledExternalSeqRef.current) {
      handledExternalSeqRef.current = externalDenial.seq;
      setVerb(externalDenial.verb);
      setGroup(externalDenial.group);
      setResource(externalDenial.resource);
      setNs(externalDenial.namespace ?? '');
      setCheckerExpanded(true);
      triggerRbacAi(externalDenial);
      onExternalDenialHandled?.();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [aiReady, context?.id, externalDenial]);

  useEffect(() => {
    setResult(null);
    setNs(scope.kind === 'single' ? scope.namespace : '');
  }, [context?.id, scope]);

  const runCheck = async () => {
    if (!context) return;
    setChecking(true);
    try {
      const res = await getApi().checkRbac({
        contextId: context.id,
        namespace: ns.trim() || null,
        verb,
        group: group.trim(),
        resource: resource.trim(),
        subresource: null,
        name: null,
      });
      setResult(res);
    } finally {
      setChecking(false);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 10, flex: 1, minHeight: 0 }}>
      <section className="card" style={{ padding: '10px 14px' }}>
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
          <h1 style={{ margin: 0, fontSize: '0.95rem', fontWeight: 700, display: 'inline-flex', alignItems: 'center' }}>
            <button
              type="button"
              className="btn btn-quiet"
              style={{ padding: '2px 6px', fontWeight: 700, fontSize: 'inherit' }}
              aria-expanded={checkerExpanded}
              onClick={() => setCheckerExpanded((v) => !v)}
            >
              {checkerExpanded ? <ChevronDown size={15} aria-hidden="true" /> : <ChevronRight size={15} aria-hidden="true" />}
              <ShieldCheck size={15} aria-hidden="true" />
              <span>Access / RBAC - SelfSubjectAccessReview</span>
            </button>
          </h1>
          <span style={{ fontSize: '0.76rem', color: 'var(--wackops-ink-muted)' }}>
            Live API server check · separate from local Read&#8209;Only mode
          </span>
        </div>

        {checkerExpanded && (
          <div style={{ marginTop: 8, display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div className="toolbar-row">
              <label style={{ fontSize: '0.79rem', display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                Verb
                <select className="select" value={verb} onChange={(e) => setVerb(e.target.value)}>
                  {['get', 'list', 'watch', 'create', 'update', 'patch', 'delete'].map((v) => (
                    <option key={v} value={v}>
                      {v}
                    </option>
                  ))}
                </select>
              </label>
              <label style={{ fontSize: '0.79rem', display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                Resource
                <input
                  type="text"
                  className="input mono"
                  style={{ width: 136 }}
                  value={resource}
                  onChange={(e) => setResource(e.target.value)}
                />
              </label>
              <label style={{ fontSize: '0.79rem', display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                API Group
                <input
                  type="text"
                  className="input mono"
                  style={{ width: 112 }}
                  value={group}
                  onChange={(e) => setGroup(e.target.value)}
                  placeholder="(core)"
                />
              </label>
              <label style={{ fontSize: '0.79rem', display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                Namespace
                <input
                  type="text"
                  className="input mono"
                  style={{ width: 136 }}
                  value={ns}
                  onChange={(e) => setNs(e.target.value)}
                  placeholder="(all / cluster)"
                />
              </label>
              <button
                type="button"
                className="btn btn-action"
                disabled={!context || checking}
                onClick={() => void runCheck()}
              >
                {checking ? 'Checking...' : 'Can I?'}
              </button>
              {aiReady && (
                <button
                  type="button"
                  className="btn btn-ai"
                  style={{ whiteSpace: 'normal', overflowWrap: 'anywhere' }}
                  disabled={!context || !namespace || aiSession.state.preparing || aiSession.state.streaming}
                  title={namespace ? undefined : 'Enter a namespace first'}
                  onClick={askWhoCanDoWhat}
                >
                  <BrainCircuit size={13} aria-hidden="true" />
                  {namespace ? `Who can do what in ${namespace}?` : 'Who can do what in a namespace?'}
                </button>
              )}
            </div>

            {result && (
              <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                <HealthBadge
                  health={
                    result.verdict.status === 'allowed'
                      ? 'healthy'
                      : result.verdict.status === 'denied'
                        ? 'danger'
                        : 'warning'
                  }
                  label={`Server verdict: ${result.verdict.status.toUpperCase()}`}
                />
                <span style={{ fontSize: '0.82rem' }}>
                  {result.verdict.status === 'allowed'
                    ? `Allowed to '${result.request.verb}' ${result.request.resource} in ${result.request.namespace ?? 'cluster scope'}.`
                    : result.verdict.status === 'denied'
                      ? result.verdict.reason
                      : result.verdict.error}
                </span>
                {aiReady && result.verdict.status === 'denied' && (
                  <button
                    type="button"
                    className="btn btn-ai"
                    onClick={() =>
                      triggerRbacAi({
                        verb: result.request.verb,
                        group: result.request.group,
                        resource: result.request.resource,
                        subresource: result.request.subresource,
                        namespace: result.request.namespace,
                        name: result.request.name,
                        reason: result.verdict.status === 'denied' ? result.verdict.reason : '',
                      })
                    }
                  >
                    <BrainCircuit size={13} aria-hidden="true" />
                    Explain &amp; Draft Least-Privilege Role
                  </button>
                )}
              </div>
            )}

            {aiReady && <AiConversation turns={aiSession.state.turns} onStartOver={() => void aiSession.clear()} />}

            {aiReady && (
              <div className="ai-preparing">
                <span role="status">{isReading && 'Reading what the answer needs...'}</span>
                {isReading && (
                  <button type="button" className="btn btn-quiet" onClick={() => void aiSession.cancelQuestion()}>
                    Cancel
                  </button>
                )}
              </div>
            )}

            {aiReady &&
              aiSession.state.manifest &&
              !aiSession.state.manifestConsumed &&
              !aiSession.state.streaming &&
              !aiSession.state.result && (
                <AiContextManifest
                  manifest={aiSession.state.manifest}
                  preparing={aiSession.state.preparing}
                  onToggleAttachment={(id, enabled) => void aiSession.toggleAttachment(id, enabled)}
                  onToggleScrubPii={(enabled) => void aiSession.toggleScrubPii(enabled)}
                  onRaiseLimit={(limit) => void aiSession.raiseLimit(limit)}
                  onSend={() =>
                    aiSession.state.manifest && void aiSession.sendManifest(aiSession.state.manifest)
                  }
                  onCancel={() => void aiSession.cancelQuestion()}
                />
              )}

            {aiReady &&
              (aiSession.state.streaming ||
                aiSession.state.result ||
                aiSession.state.streamText ||
                aiSession.state.stopped ||
                aiSession.state.errorDetail) && (
                <AiAnalysisCard
                  title={aiTitle}
                  question={aiSession.state.turns.length > 0 ? aiSession.state.question : null}
                  names={aiSession.names}
                  missing={missingEvidence(aiSession.state.manifest)}
                  roomierLimit={aiSession.state.manifest?.roomierLimit}
                  onRaiseLimit={(limit) => void aiSession.raiseLimit(limit)}
                  modelLabel={aiSession.state.manifest?.model}
                  endpointHost={aiSession.state.manifest?.endpointHost}
                  streaming={aiSession.state.streaming}
                  stopped={aiSession.state.stopped}
                  streamText={aiSession.state.streamText}
                  result={aiSession.state.result}
                  errorState={aiSession.state.errorState}
                  errorDetail={aiSession.state.errorDetail}
                  usage={aiSession.state.usage}
                  durationMs={aiSession.state.durationMs}
                  answerEnd={aiSession.state.answerEnd}
                  reviewFirst={aiSession.state.manifest?.egressPolicy === 'ask'}
                  onStop={() => void aiSession.stopStream()}
                  onRegenerate={() => void aiSession.regenerate()}
                  onClear={() => void aiSession.clear()}
                  onAsk={(question) => void aiSession.followUp(question)}
                  onPreviewDraftMutation={(req) => {
                    if (!context) return;
                    onPreviewMutation({
                      ...req,
                      contextId: req.contextId || context.id,
                      target: {
                        ...req.target,
                        contextId: req.target.contextId || context.id,
                      },
                    });
                  }}
                  onOpenSettings={onOpenAiSettings}
                />
              )}
          </div>
        )}
      </section>

      <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', gap: 8 }}>
        <ResourceListView
          section="access"
          headingLevel="h2"
          context={context}
          generation={generation}
          scope={scope}
          writeModeActive={writeModeActive}
          selectedUid={selectedUid}
          inspectorOpen={inspectorOpen}
          density={density}
          onSelectResource={onSelectResource}
          onVisibleResourcesChange={onVisibleResourcesChange}
          onPreviewMutation={onPreviewMutation}
          onOpenDiagnostics={onOpenDiagnostics}
          onOpenRbac={() => {}}
          onFreshness={onFreshness}
        />
      </div>
    </div>
  );
}
