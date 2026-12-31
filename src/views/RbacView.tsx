import { useEffect, useState } from 'react';
import { ChevronDown, ChevronRight, ShieldCheck } from 'lucide-react';
import { getApi } from '@/api/client';
import { HealthBadge } from '@/components/StatusBadge';
import { ResourceListView } from './ResourceListView';
import type { InspectorTab } from '@/components/inspector/ResourceInspector';
import type {
  ContextInfo,
  ErrorDetail,
  Generation,
  MutationRequest,
  NamespaceScope,
  RbacCheckResult,
  RequestState,
  ResourceRef,
} from '@/types/ipc';

interface RbacViewProps {
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  writeModeActive: boolean;
  selectedUid: string | null;
  inspectorOpen?: boolean;
  density: 'comfortable' | 'compact';
  onSelectResource: (ref: ResourceRef, initialTab?: InspectorTab) => void;
  onVisibleResourcesChange?: (refs: ResourceRef[]) => void;
  onPreviewMutation: (req: MutationRequest) => void;
  onOpenDiagnostics: () => void;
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
  scope,
  writeModeActive,
  selectedUid,
  inspectorOpen = false,
  density,
  onSelectResource,
  onVisibleResourcesChange,
  onPreviewMutation,
  onOpenDiagnostics,
  onFreshness,
}: RbacViewProps) {
  const [verb, setVerb] = useState('delete');
  const [resource, setResource] = useState('pods');
  const [group, setGroup] = useState('');
  const [ns, setNs] = useState(scope.kind === 'single' ? scope.namespace : '');
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<RbacCheckResult | null>(null);
  const [checkerExpanded, setCheckerExpanded] = useState(true);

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
          <span style={{ fontSize: '0.76rem', color: 'var(--isakoso-ink-muted)' }}>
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
              </div>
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
