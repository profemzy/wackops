import { useEffect, useState } from 'react';
import { ShieldCheck } from 'lucide-react';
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
  const [ns, setNs] = useState(scope.kind === 'single' ? scope.namespace : 'default');
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<RbacCheckResult | null>(null);

  useEffect(() => {
    setResult(null);
    if (scope.kind === 'single') {
      setNs(scope.namespace);
    }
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
    <div style={{ display: 'flex', flexDirection: 'column', gap: 12, flex: 1, minHeight: 0 }}>
      <section className="card">
        <div style={{ display: 'flex', alignItems: 'center', gap: 8, marginBottom: 8 }}>
          <ShieldCheck size={16} aria-hidden="true" />
          <h1 style={{ margin: 0, fontSize: '1rem' }}>
            Access / RBAC - Live SelfSubjectAccessReview
          </h1>
        </div>
        <p style={{ margin: '0 0 10px', fontSize: '0.82rem', color: 'var(--isakoso-ink-muted)' }}>
          Queries the Kubernetes API server directly. Local Read-Only mode is enforced separately from cluster RBAC.
        </p>
        <div className="toolbar-row">
          <label style={{ fontSize: '0.8rem' }}>
            Verb
            <select className="select" style={{ marginLeft: 6 }} value={verb} onChange={(e) => setVerb(e.target.value)}>
              {['get', 'list', 'watch', 'create', 'update', 'patch', 'delete'].map((v) => (
                <option key={v} value={v}>
                  {v}
                </option>
              ))}
            </select>
          </label>
          <label style={{ fontSize: '0.8rem' }}>
            Resource
            <input
              type="text"
              className="input mono"
              style={{ width: 150, marginLeft: 6 }}
              value={resource}
              onChange={(e) => setResource(e.target.value)}
            />
          </label>
          <label style={{ fontSize: '0.8rem' }}>
            API Group
            <input
              type="text"
              className="input mono"
              style={{ width: 120, marginLeft: 6 }}
              value={group}
              onChange={(e) => setGroup(e.target.value)}
              placeholder="(core)"
            />
          </label>
          <label style={{ fontSize: '0.8rem' }}>
            Namespace
            <input
              type="text"
              className="input mono"
              style={{ width: 140, marginLeft: 6 }}
              value={ns}
              onChange={(e) => setNs(e.target.value)}
              placeholder="(cluster)"
            />
          </label>
          <button type="button" className="btn btn-primary" disabled={!context || checking} onClick={() => void runCheck()}>
            {checking ? 'Checking...' : 'Can I?'}
          </button>
        </div>

        {result && (
          <div style={{ marginTop: 10, display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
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
