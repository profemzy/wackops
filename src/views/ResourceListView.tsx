import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { FileCode2, Plus, RefreshCw, ScrollText, Terminal } from 'lucide-react';
import { getApi } from '@/api/client';
import { DataTable, type ColumnDef } from '@/components/DataTable';
import { HealthBadge } from '@/components/StatusBadge';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import type { InspectorTab } from '@/components/inspector/ResourceInspector';
import type {
  ApiResourceDescriptor,
  ContextInfo,
  ErrorDetail,
  Generation,
  MutationRequest,
  NamespaceScope,
  RequestState,
  ResourceRef,
  ResourceSummary,
} from '@/types/ipc';
import { allowsNumericCount, formatAge, scopeLabel } from '@/types/ipc';

export type ResourceSection =
  | 'nodes'
  | 'pods'
  | 'workloads'
  | 'network'
  | 'configuration'
  | 'storage'
  | 'access'
  | 'crds';

interface ResourceTabSpec {
  label: string;
  plural: string;
  apiVersion: string;
  clusterScoped?: boolean;
}

function kindToPlural(kind: string, fallback: string): string {
  const map: Record<string, string> = {
    Pod: 'pods',
    Node: 'nodes',
    Namespace: 'namespaces',
    Deployment: 'deployments',
    StatefulSet: 'statefulsets',
    DaemonSet: 'daemonsets',
    ReplicaSet: 'replicasets',
    Job: 'jobs',
    CronJob: 'cronjobs',
    Service: 'services',
    Ingress: 'ingresses',
    NetworkPolicy: 'networkpolicies',
    ConfigMap: 'configmaps',
    Secret: 'secrets',
    PersistentVolumeClaim: 'persistentvolumeclaims',
    PersistentVolume: 'persistentvolumes',
    StorageClass: 'storageclasses',
    ServiceAccount: 'serviceaccounts',
    Role: 'roles',
    ClusterRole: 'clusterroles',
    RoleBinding: 'rolebindings',
    ClusterRoleBinding: 'clusterrolebindings',
  };
  return map[kind] ?? fallback;
}

const SECTION_TABS: Record<Exclude<ResourceSection, 'crds'>, ResourceTabSpec[]> = {
  nodes: [{ label: 'Nodes', plural: 'nodes', apiVersion: 'v1', clusterScoped: true }],
  pods: [{ label: 'Pods', plural: 'pods', apiVersion: 'v1' }],
  workloads: [
    { label: 'Deployments', plural: 'deployments', apiVersion: 'apps/v1' },
    { label: 'StatefulSets', plural: 'statefulsets', apiVersion: 'apps/v1' },
    { label: 'DaemonSets', plural: 'daemonsets', apiVersion: 'apps/v1' },
    { label: 'ReplicaSets', plural: 'replicasets', apiVersion: 'apps/v1' },
    { label: 'Jobs', plural: 'jobs', apiVersion: 'batch/v1' },
    { label: 'CronJobs', plural: 'cronjobs', apiVersion: 'batch/v1' },
  ],
  network: [
    { label: 'Services', plural: 'services', apiVersion: 'v1' },
    { label: 'Ingresses', plural: 'ingresses', apiVersion: 'networking.k8s.io/v1' },
    { label: 'NetworkPolicies', plural: 'networkpolicies', apiVersion: 'networking.k8s.io/v1' },
  ],
  configuration: [
    { label: 'ConfigMaps', plural: 'configmaps', apiVersion: 'v1' },
    { label: 'Secrets', plural: 'secrets', apiVersion: 'v1' },
  ],
  storage: [
    { label: 'PVCs', plural: 'persistentvolumeclaims', apiVersion: 'v1' },
    { label: 'PVs', plural: 'persistentvolumes', apiVersion: 'v1', clusterScoped: true },
    { label: 'StorageClasses', plural: 'storageclasses', apiVersion: 'storage.k8s.io/v1', clusterScoped: true },
  ],
  access: [
    { label: 'ServiceAccounts', plural: 'serviceaccounts', apiVersion: 'v1' },
    { label: 'Roles', plural: 'roles', apiVersion: 'rbac.authorization.k8s.io/v1' },
    { label: 'ClusterRoles', plural: 'clusterroles', apiVersion: 'rbac.authorization.k8s.io/v1', clusterScoped: true },
    { label: 'RoleBindings', plural: 'rolebindings', apiVersion: 'rbac.authorization.k8s.io/v1' },
    { label: 'ClusterRoleBindings', plural: 'clusterrolebindings', apiVersion: 'rbac.authorization.k8s.io/v1', clusterScoped: true },
  ],
};

interface ResourceListViewProps {
  section: ResourceSection;
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  writeModeActive: boolean;
  selectedUid: string | null;
  density: 'comfortable' | 'compact';
  headingLevel?: 'h1' | 'h2';
  onSelectResource: (ref: ResourceRef, initialTab?: InspectorTab) => void;
  onVisibleResourcesChange?: (refs: ResourceRef[]) => void;
  onPreviewMutation: (req: MutationRequest) => void;
  onOpenDiagnostics: () => void;
  onOpenRbac: () => void;
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

export function ResourceListView({
  section,
  context,
  generation,
  scope,
  writeModeActive,
  selectedUid,
  density,
  headingLevel = 'h1',
  onSelectResource,
  onVisibleResourcesChange,
  onPreviewMutation,
  onOpenDiagnostics,
  onOpenRbac,
  onFreshness,
}: ResourceListViewProps) {
  const [tabIdx, setTabIdx] = useState(0);
  const [search, setSearch] = useState('');
  const [podFacet, setPodFacet] = useState<'all' | 'failing' | 'running' | 'succeeded'>('all');
  const [state, setState] = useState<RequestState>('idle');
  const [rows, setRows] = useState<ResourceSummary[]>([]);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [lastSuccessAt, setLastSuccessAt] = useState<string | null>(null);

  // CRD catalog state
  const [crds, setCrds] = useState<ApiResourceDescriptor[]>([]);
  const [selectedCrd, setSelectedCrd] = useState<ApiResourceDescriptor | null>(null);

  // Create YAML drawer toggle
  const [showCreateYaml, setShowCreateYaml] = useState(false);
  const [createYamlText, setCreateYamlText] = useState(
    'apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: example-config\n  namespace: default\ndata:\n  key: value\n',
  );

  const searchInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    setTabIdx(0);
    setPodFacet('all');
    setSearch('');
    setShowCreateYaml(false);
  }, [section]);

  useEffect(() => {
    setShowCreateYaml(false);
  }, [context?.id, writeModeActive]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') {
        // Yield Ctrl+F to active LogViewer/YamlViewer when focus is inside the inspector or Focus Mode is active
        const active = document.activeElement as HTMLElement | null;
        if (active?.closest('.inspector-pane') || document.querySelector('.workspace-body.inspector-focused')) {
          return;
        }
        e.preventDefault();
        searchInputRef.current?.focus();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  // Load CRD catalog when in `crds` section
  const contextId = context?.id ?? null;
  useEffect(() => {
    if (section !== 'crds' || !contextId) return;
    let cancelled = false;
    setCrds([]);
    setSelectedCrd(null);
    setState('loading');
    getApi()
      .listApiResources(contextId, generation)
      .then((res) => {
        if (cancelled || res.contextId !== contextId) return;
        if (res.data) {
          const onlyCrds = res.data.filter((d) => d.isCrd);
          setCrds(onlyCrds);
          setSelectedCrd((prev) => {
            if (prev && onlyCrds.some((c) => c.plural === prev.plural && c.apiVersion === prev.apiVersion)) {
              return prev;
            }
            return onlyCrds[0] ?? null;
          });
          setState(res.state);
        } else {
          setCrds([]);
          setSelectedCrd(null);
          setState(res.state);
          setError(res.error);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setState('error');
          setError({
            code: 'DISCOVERY_ERROR',
            message: String(err),
            httpStatus: null,
            retryable: true,
            nextStep: null,
            correlationId: 'local',
          });
        }
      });
    return () => {
      cancelled = true;
    };
  }, [section, contextId, generation]);

  const activeSpec: ResourceTabSpec | null = useMemo(() => {
    if (section === 'crds') {
      if (!selectedCrd) return null;
      return {
        label: selectedCrd.kind,
        plural: selectedCrd.plural,
        apiVersion: selectedCrd.apiVersion,
        clusterScoped: !selectedCrd.namespaced,
      };
    }
    const list = SECTION_TABS[section];
    return list[tabIdx] ?? list[0] ?? null;
  }, [section, tabIdx, selectedCrd]);

  const effectiveScope: NamespaceScope = activeSpec?.clusterScoped
    ? { kind: 'clusterScoped' }
    : scope;

  const listSeqRef = useRef(0);
  const prevQueryKeyRef = useRef<string | null>(null);
  const scopeNamespaceKey = effectiveScope.kind === 'single' ? effectiveScope.namespace : '';
  const loadList = async () => {
    if (!context || !activeSpec) {
      setRows([]);
      setState('idle');
      return;
    }
    const targetCtxId = context.id;
    const queryKey = `${targetCtxId}|${activeSpec.apiVersion}|${activeSpec.plural}|${effectiveScope.kind}|${scopeNamespaceKey}`;
    const reqSeq = ++listSeqRef.current;
    if (prevQueryKeyRef.current !== queryKey) {
      prevQueryKeyRef.current = queryKey;
      setRows([]);
      setState('loading');
    } else {
      setState((prev) => (prev === 'live' ? 'refreshing' : 'loading'));
    }
    setError(null);
    try {
      const res = await getApi().listResources(
        targetCtxId,
        generation,
        activeSpec.plural,
        activeSpec.apiVersion,
        effectiveScope,
      );
      if (reqSeq !== listSeqRef.current || res.contextId !== targetCtxId) return;
      setState(res.state);
      setError(res.error);
      setLastSuccessAt(res.lastSuccessAt);
      onFreshness?.(targetCtxId, res.state, res.lastSuccessAt, res.error);
      if (res.data) {
        setRows(res.data);
      } else {
        setRows([]);
      }
    } catch (err) {
      if (reqSeq !== listSeqRef.current) return;
      const errDetail: ErrorDetail = {
        code: 'LIST_ERROR',
        message: String(err),
        httpStatus: null,
        retryable: true,
        nextStep: null,
        correlationId: 'local',
      };
      setState('error');
      setError(errDetail);
      setRows([]);
      onFreshness?.(targetCtxId, 'error', null, errDetail);
    }
  };

  useEffect(() => {
    void loadList();
    return () => {
      listSeqRef.current += 1;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [contextId, generation, activeSpec?.plural, activeSpec?.apiVersion, effectiveScope.kind, scopeNamespaceKey]);

  const podFacetCounts = useMemo(() => {
    if (section !== 'pods') return { all: 0, running: 0, succeeded: 0, failing: 0 };
    let running = 0;
    let succeeded = 0;
    let failing = 0;
    for (const r of rows) {
      if (r.statusLabel === 'Running') running += 1;
      if (r.statusLabel === 'Succeeded') succeeded += 1;
      if (r.health === 'danger' || r.health === 'warning') failing += 1;
    }
    return { all: rows.length, running, succeeded, failing };
  }, [rows, section]);

  const filteredRows = useMemo(() => {
    const q = search.trim().toLowerCase();
    return rows.filter((r) => {
      if (section === 'pods') {
        if (podFacet === 'failing' && r.health !== 'danger' && r.health !== 'warning') return false;
        if (podFacet === 'running' && r.statusLabel !== 'Running') return false;
        if (podFacet === 'succeeded' && r.statusLabel !== 'Succeeded') return false;
      }
      if (!q) return true;
      const hay = `${r.resourceRef.name} ${r.resourceRef.namespace ?? ''} ${r.statusLabel} ${r.nodeName ?? ''}`.toLowerCase();
      return hay.includes(q);
    });
  }, [rows, search, section, podFacet]);

  const handleSortedRowsChange = useCallback(
    (sorted: ResourceSummary[]) => {
      if (!onVisibleResourcesChange) return;
      if (allowsNumericCount(state)) {
        onVisibleResourcesChange(sorted.map((r) => r.resourceRef));
      } else {
        onVisibleResourcesChange([]);
      }
    },
    [onVisibleResourcesChange, state],
  );

  useEffect(() => {
    if (!onVisibleResourcesChange) return;
    if (!allowsNumericCount(state)) {
      onVisibleResourcesChange([]);
    }
  }, [state, onVisibleResourcesChange]);

  const columns: ColumnDef<ResourceSummary>[] = useMemo(() => {
    const isPodList = activeSpec?.plural === 'pods';
    const cols: ColumnDef<ResourceSummary>[] = [
      {
        id: 'name',
        header: 'Name',
        sortable: true,
        sortValue: (r) => r.resourceRef.name,
        render: (r) => (
          <div className="name-cell-wrap">
            <span className="mono name-cell-text" style={{ fontWeight: 600 }} title={r.resourceRef.name}>
              {r.resourceRef.name}
            </span>
            <span className="row-quick-actions" onClick={(e) => e.stopPropagation()}>
              {isPodList && (
                <button
                  type="button"
                  className="row-quick-btn"
                  aria-label={`Open logs for ${r.resourceRef.name}`}
                  title="Inspect container logs"
                  onClick={() => onSelectResource(r.resourceRef, 'logs')}
                >
                  <ScrollText size={11} aria-hidden="true" />
                  Logs
                </button>
              )}
              <button
                type="button"
                className="row-quick-btn"
                aria-label={`Open YAML for ${r.resourceRef.name}`}
                title="Inspect YAML manifest"
                onClick={() => onSelectResource(r.resourceRef, 'yaml')}
              >
                <FileCode2 size={11} aria-hidden="true" />
                YAML
              </button>
              {isPodList && (
                <button
                  type="button"
                  className="row-quick-btn"
                  aria-label={`Open exec and ports for ${r.resourceRef.name}`}
                  title="Exec & Port-Forward"
                  onClick={() => onSelectResource(r.resourceRef, 'debug')}
                >
                  <Terminal size={11} aria-hidden="true" />
                </button>
              )}
            </span>
          </div>
        ),
      },
    ];
    if (!activeSpec?.clusterScoped) {
      cols.push({
        id: 'namespace',
        header: 'Namespace',
        sortable: true,
        width: '150px',
        sortValue: (r) => r.resourceRef.namespace ?? '',
        render: (r) => <span className="mono cell-secondary">{r.resourceRef.namespace ?? '-'}</span>,
      });
    }
    cols.push({
      id: 'status',
      header: 'Status',
      sortable: true,
      width: '140px',
      sortValue: (r) => r.statusLabel,
      render: (r) => <HealthBadge health={r.health} label={r.statusLabel} />,
    });

    if (activeSpec?.plural === 'pods') {
      cols.push(
        {
          id: 'ready',
          header: 'Ready',
          sortable: true,
          width: '80px',
          sortValue: (r) => r.summaryFields['Ready'] ?? '',
          render: (r) => <span className="tabular">{r.summaryFields['Ready'] ?? '-'}</span>,
        },
        {
          id: 'restarts',
          header: 'Restarts',
          sortable: true,
          type: 'number',
          width: '96px',
          sortValue: (r) => r.restarts ?? 0,
          render: (r) => {
            const count = r.restarts ?? 0;
            const cls =
              count >= 5
                ? 'tabular cell-restart-danger'
                : count > 0
                  ? 'tabular cell-restart-warn'
                  : 'tabular cell-secondary';
            return <span className={cls}>{count}</span>;
          },
        },
        {
          id: 'node',
          header: 'Node',
          sortable: true,
          width: '126px',
          sortValue: (r) => r.nodeName ?? '',
          render: (r) => <span className="mono cell-secondary">{r.nodeName ?? '-'}</span>,
        },
      );
    } else if (['deployments', 'statefulsets', 'daemonsets', 'replicasets'].includes(activeSpec?.plural ?? '')) {
      cols.push({
        id: 'replicas',
        header: 'Ready / Desired',
        sortable: true,
        type: 'number',
        sortValue: (r) => r.replicasDesired ?? 0,
        render: (r) => (
          <span className="tabular">
            {r.replicasReady ?? 0} / {r.replicasDesired ?? 0}
          </span>
        ),
      });
    } else if (activeSpec?.plural === 'nodes') {
      cols.push(
        {
          id: 'roles',
          header: 'Roles',
          sortable: true,
          sortValue: (r) => r.summaryFields['Roles'] ?? '',
          render: (r) => <span>{r.summaryFields['Roles'] ?? '-'}</span>,
        },
        {
          id: 'version',
          header: 'Version',
          sortable: true,
          sortValue: (r) => r.summaryFields['Version'] ?? '',
          render: (r) => <span className="mono">{r.summaryFields['Version'] ?? '-'}</span>,
        },
        {
          id: 'ip',
          header: 'Internal IP',
          sortable: true,
          sortValue: (r) => r.podIp ?? '',
          render: (r) => <span className="mono">{r.podIp ?? '-'}</span>,
        },
      );
    } else if (activeSpec?.plural === 'jobs') {
      cols.push({
        id: 'completions',
        header: 'Completions',
        sortable: true,
        sortValue: (r) => r.summaryFields['Completions'] ?? '',
        render: (r) => <span className="tabular">{r.summaryFields['Completions'] ?? '-'}</span>,
      });
    } else if (activeSpec?.plural === 'cronjobs') {
      cols.push(
        {
          id: 'schedule',
          header: 'Schedule',
          sortable: true,
          sortValue: (r) => r.summaryFields['Schedule'] ?? '',
          render: (r) => <span className="mono">{r.summaryFields['Schedule'] ?? '-'}</span>,
        },
        {
          id: 'suspended',
          header: 'Suspended',
          sortable: true,
          sortValue: (r) => r.summaryFields['Suspended'] ?? '',
          render: (r) => <span>{r.summaryFields['Suspended'] ?? '-'}</span>,
        },
      );
    } else if (activeSpec?.plural === 'services') {
      cols.push(
        {
          id: 'clusterIp',
          header: 'Cluster IP',
          sortable: true,
          sortValue: (r) => r.summaryFields['Cluster IP'] ?? '',
          render: (r) => <span className="mono">{r.summaryFields['Cluster IP'] ?? '-'}</span>,
        },
        {
          id: 'ports',
          header: 'Ports',
          sortable: true,
          sortValue: (r) => r.summaryFields['Ports'] ?? '',
          render: (r) => <span className="mono">{r.summaryFields['Ports'] ?? '-'}</span>,
        },
      );
    } else if (activeSpec?.plural === 'ingresses') {
      cols.push(
        {
          id: 'class',
          header: 'Class',
          sortable: true,
          sortValue: (r) => r.summaryFields['Class'] ?? '',
          render: (r) => <span className="mono">{r.summaryFields['Class'] ?? '-'}</span>,
        },
        {
          id: 'hosts',
          header: 'Hosts',
          sortable: true,
          sortValue: (r) => r.summaryFields['Hosts'] ?? '',
          render: (r) => <span className="mono">{r.summaryFields['Hosts'] ?? '*'}</span>,
        },
      );
    } else if (activeSpec?.plural === 'rolebindings' || activeSpec?.plural === 'clusterrolebindings') {
      cols.push(
        {
          id: 'role',
          header: 'Role',
          sortable: true,
          sortValue: (r) => r.summaryFields['Role'] ?? '',
          render: (r) => <span className="mono">{r.summaryFields['Role'] ?? '-'}</span>,
        },
        {
          id: 'subjects',
          header: 'Subjects',
          sortable: true,
          sortValue: (r) => r.summaryFields['Subjects'] ?? '',
          render: (r) => <span className="tabular">{r.summaryFields['Subjects'] ?? '-'}</span>,
        },
      );
    } else if (activeSpec?.plural === 'persistentvolumeclaims' || activeSpec?.plural === 'persistentvolumes') {
      cols.push(
        {
          id: 'capacity',
          header: 'Capacity',
          sortable: true,
          sortValue: (r) => r.summaryFields['Capacity'] ?? '',
          render: (r) => <span className="tabular">{r.summaryFields['Capacity'] ?? '-'}</span>,
        },
        {
          id: 'storageClass',
          header: 'StorageClass',
          sortable: true,
          sortValue: (r) => r.summaryFields['StorageClass'] ?? '',
          render: (r) => <span className="mono">{r.summaryFields['StorageClass'] ?? '-'}</span>,
        },
      );
    } else {
      cols.push({
        id: 'summary',
        header: 'Details',
        render: (r) => (
          <span style={{ color: 'var(--isakoso-ink-muted)' }}>
            {Object.entries(r.summaryFields)
              .slice(0, 3)
              .map(([k, v]) => `${k}: ${v}`)
              .join(' · ') || '-'}
          </span>
        ),
      });
    }

    cols.push({
      id: 'age',
      header: 'Age',
      sortable: true,
      type: 'number',
      width: '82px',
      sortValue: (r) => r.ageSeconds ?? 0,
      render: (r) => <span className="tabular cell-secondary">{formatAge(r.ageSeconds)}</span>,
    });
    return cols;
  }, [activeSpec, onSelectResource]);

  const titleLabel = activeSpec?.label ?? 'Custom Resources';
  const isFiltered = Boolean(search.trim()) || (section === 'pods' && podFacet !== 'all');
  const countDisplay = allowsNumericCount(state)
    ? isFiltered
      ? `${filteredRows.length} of ${rows.length}`
      : `${rows.length}`
    : '--';
  const isOffline = state === 'offline' || context?.connectionState === 'offline';

  return (
    <>
      <div className="view-header">
        <div>
          {headingLevel === 'h2' ? (
            <h2 className="view-title">
              {titleLabel}{' '}
              <span className="tabular" style={{ color: 'var(--isakoso-ink-muted)', fontWeight: 500 }}>
                ({countDisplay})
              </span>
            </h2>
          ) : (
            <h1 className="view-title">
              {titleLabel}{' '}
              <span className="tabular" style={{ color: 'var(--isakoso-ink-muted)', fontWeight: 500 }}>
                ({countDisplay})
              </span>
            </h1>
          )}
          <p className="view-scope-subtitle">
            Context: <strong className="mono">{context?.name ?? 'None'}</strong> · Scope:{' '}
            <strong>{scopeLabel(effectiveScope)}</strong>
          </p>
        </div>
        <div className="toolbar-row">
          <button
            type="button"
            className="btn"
            disabled={!writeModeActive || !context || isOffline}
            title={
              isOffline
                ? 'Cluster is offline; reconnect before creating resources'
                : !writeModeActive
                  ? 'Enable Write Mode to create resources from YAML'
                  : undefined
            }
            onClick={() => setShowCreateYaml((v) => !v)}
          >
            <Plus size={14} aria-hidden="true" />
            Create YAML
          </button>
          <button type="button" className="btn" onClick={() => void loadList()} disabled={!context}>
            <RefreshCw size={14} aria-hidden="true" />
            Refresh
          </button>
        </div>
      </div>

      {section !== 'crds' && SECTION_TABS[section].length > 1 && (
        <div className="tab-list" role="tablist" aria-label={`${section} resource kinds`}>
          {SECTION_TABS[section].map((t, idx) => (
            <button
              key={t.plural}
              type="button"
              role="tab"
              aria-selected={idx === tabIdx}
              className="tab-btn"
              onClick={() => setTabIdx(idx)}
            >
              {t.label}
            </button>
          ))}
        </div>
      )}

      {section === 'crds' && (
        <div className="toolbar-row">
          <label htmlFor="crd-select" style={{ fontSize: '0.8rem', fontWeight: 600 }}>
            Custom Resource Definition ({allowsNumericCount(state) ? crds.length : '--'}):
          </label>
          <select
            id="crd-select"
            className="select mono"
            style={{ minWidth: 280 }}
            value={selectedCrd ? `${selectedCrd.apiVersion}/${selectedCrd.plural}` : ''}
            onChange={(e) => {
              const found = crds.find((c) => `${c.apiVersion}/${c.plural}` === e.target.value) ?? null;
              setSelectedCrd(found);
            }}
          >
            {crds.length === 0 ? (
              <option value="">No CRDs discovered</option>
            ) : (
              crds.map((c) => (
                <option key={`${c.apiVersion}/${c.plural}`} value={`${c.apiVersion}/${c.plural}`}>
                  {c.kind} ({c.apiVersion}) - {c.namespaced ? 'Namespaced' : 'Cluster'}
                </option>
              ))
            )}
          </select>
        </div>
      )}

      {showCreateYaml && context && activeSpec && (
        <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
            <strong>Create resource from YAML (previewed with server-side dry-run)</strong>
            <button type="button" className="btn btn-quiet" onClick={() => setShowCreateYaml(false)}>
              Close
            </button>
          </div>
          <textarea
            aria-label="New Kubernetes manifest YAML"
            className="code-box"
            style={{ minHeight: 150, width: '100%' }}
            value={createYamlText}
            onChange={(e) => setCreateYamlText(e.target.value)}
          />
          <div className="toolbar-row" style={{ justifyContent: 'flex-end' }}>
            <button
              type="button"
              className="btn btn-primary"
              disabled={isOffline || !writeModeActive}
              onClick={() => {
                const apiMatch = createYamlText.match(/^\s*apiVersion:\s*([^\s#]+)/m);
                const kindMatch = createYamlText.match(/^\s*kind:\s*([^\s#]+)/m);
                const nameMatch = createYamlText.match(/^\s*name:\s*([^\s#]+)/m);
                const nsMatch = createYamlText.match(/^\s*namespace:\s*([^\s#]+)/m);
                const parsedKind = kindMatch?.[1] ?? activeSpec.label;
                const parsedPlural = kindToPlural(parsedKind, activeSpec.plural);
                onPreviewMutation({
                  contextId: context.id,
                  target: {
                    contextId: context.id,
                    apiVersion: apiMatch?.[1] ?? activeSpec.apiVersion,
                    kind: parsedKind,
                    plural: parsedPlural,
                    namespace: nsMatch?.[1] ?? (scope.kind === 'single' ? scope.namespace : 'default'),
                    name: nameMatch?.[1] ?? 'new-resource',
                    uid: 'create-preview',
                    resourceVersion: null,
                  },
                  mutationKind: 'createYaml',
                  desiredReplicas: null,
                  yamlContent: createYamlText,
                  configMapData: null,
                  targetRevision: null,
                });
              }}
            >
              Preview create
            </button>
          </div>
        </div>
      )}

      <div className="toolbar-row">
        <input
          ref={searchInputRef}
          type="search"
          className="input"
          style={{ minWidth: 260, flex: '0 1 360px' }}
          aria-label={`Filter ${titleLabel}`}
          placeholder={`Filter ${titleLabel} by name, namespace, or status (Ctrl+F)...`}
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        {section === 'pods' && (
          <div className="segmented-group" role="group" aria-label="Pod status filter">
            {(['all', 'running', 'succeeded', 'failing'] as const).map((f) => {
              const label =
                f === 'all'
                  ? 'All'
                  : f === 'running'
                    ? 'Running'
                    : f === 'succeeded'
                      ? 'Succeeded'
                      : 'Failing / Warning';
              const count = allowsNumericCount(state) ? podFacetCounts[f] : null;
              return (
                <button
                  key={f}
                  type="button"
                  className="segmented-btn"
                  aria-pressed={podFacet === f}
                  onClick={() => setPodFacet(f)}
                >
                  {f === 'failing' && (count ?? 0) > 0 && podFacet !== 'failing' && (
                    <span className="stat-dot danger" aria-hidden="true" />
                  )}
                  <span>{label}</span>
                  {count !== null && (
                    <span className="seg-count" aria-hidden="true">
                      {count}
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        )}
      </div>

      <RequestStateBanner
        state={state}
        resourceLabel={titleLabel}
        scopeText={`${context?.name ?? 'no context'} (${scopeLabel(effectiveScope)})`}
        error={error}
        lastSuccessAt={lastSuccessAt}
        onRetry={() => void loadList()}
        onOpenDiagnostics={onOpenDiagnostics}
        onOpenRbac={onOpenRbac}
      />

      {allowsNumericCount(state) && (
        <DataTable
          key={`${section}-${activeSpec?.plural ?? 'none'}`}
          caption={`${titleLabel} in ${scopeLabel(effectiveScope)}`}
          rows={filteredRows}
          columns={columns}
          getRowId={(r) => r.resourceRef.uid}
          selectedRowId={selectedUid}
          onSelectRow={(r) => onSelectResource(r.resourceRef)}
          onSortedRowsChange={handleSortedRowsChange}
          rowHeight={density === 'compact' ? 34 : 40}
          emptyContent={
            <div className="empty-state">
              <h2>
                No {titleLabel} in {scopeLabel(effectiveScope)}
              </h2>
              <p>
                {search.trim() || podFacet !== 'all'
                  ? 'No resources match your active filter.'
                  : `The Kubernetes API returned 0 ${titleLabel} for this scope.`}
              </p>
              {(search.trim() || podFacet !== 'all') && (
                <button
                  type="button"
                  className="btn"
                  onClick={() => {
                    setSearch('');
                    setPodFacet('all');
                  }}
                >
                  Clear filters
                </button>
              )}
            </div>
          }
        />
      )}
    </>
  );
}
