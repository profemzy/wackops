import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Check, ChevronDown, FileCode2, Plus, RefreshCw, ScrollText, Terminal } from 'lucide-react';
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
import { allowsNumericCount, formatAge, formatRelativeTime, scopeLabel } from '@/types/ipc';

export type ResourceSection =
  | 'nodes'
  | 'pods'
  | 'workloads'
  | 'network'
  | 'configuration'
  | 'storage'
  | 'access'
  | 'crds';

export interface WorkloadsTabCounts {
  deployments?: number | null;
  statefulsets?: number | null;
  daemonsets?: number | null;
  cronjobs?: number | null;
}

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

function pluralizeCrdTitle(crd: ApiResourceDescriptor): string {
  const kind = crd.kind;
  if (kind.endsWith('s') || kind.endsWith('x') || kind.endsWith('ch') || kind.endsWith('sh')) {
    return `${kind}es`;
  }
  if (kind.endsWith('y') && !/[aeiou]y$/i.test(kind)) {
    return `${kind.slice(0, -1)}ies`;
  }
  return `${kind}s`;
}

function capitalizeSection(section: ResourceSection): string {
  const map: Record<ResourceSection, string> = {
    nodes: 'Nodes',
    pods: 'Pods',
    workloads: 'Workloads',
    network: 'Network',
    configuration: 'Configuration',
    storage: 'Storage',
    access: 'Access',
    crds: 'Custom Resources',
  };
  return map[section];
}

function parseLeadingNumber(text: string | undefined): number {
  if (!text) return 0;
  const m = text.match(/^(\d+(?:\.\d+)?)/);
  return m ? Number(m[1]) : 0;
}

/** Unit-aware parser for Kubernetes memory/storage quantities (e.g. "500.0 MiB", "5.0 GiB", "20Gi"). */
function parseCapacityBytes(text: string | undefined): number {
  if (!text) return 0;
  const m = text.trim().match(/^(\d+(?:\.\d+)?)\s*([KMGTPE]i?B?)?/i);
  if (!m) return 0;
  const val = Number(m[1]);
  const unit = (m[2] ?? '').toLowerCase();
  const multipliers: Record<string, number> = {
    '': 1,
    b: 1,
    k: 1e3,
    kb: 1e3,
    ki: 1024,
    kib: 1024,
    m: 1e6,
    mb: 1e6,
    mi: 1024 ** 2,
    mib: 1024 ** 2,
    g: 1e9,
    gb: 1e9,
    gi: 1024 ** 3,
    gib: 1024 ** 3,
    t: 1e12,
    tb: 1e12,
    ti: 1024 ** 4,
    tib: 1024 ** 4,
    p: 1e15,
    pi: 1024 ** 5,
    pib: 1024 ** 5,
  };
  return val * (multipliers[unit] ?? 1);
}

/** Unit-aware parser for CPU quantities (e.g. "4 cores", "500m", "2.5"). */
function parseCpuCores(text: string | undefined): number {
  if (!text) return 0;
  const trimmed = text.trim();
  const m = trimmed.match(/^(\d+(?:\.\d+)?)\s*(m|cores?)?/i);
  if (!m) return 0;
  const val = Number(m[1]);
  return m[2]?.toLowerCase() === 'm' ? val / 1000 : val;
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
  inspectorOpen?: boolean;
  density: 'comfortable' | 'compact';
  headingLevel?: 'h1' | 'h2';
  workloadsCounts?: WorkloadsTabCounts | null;
  onSelectResource: (ref: ResourceRef, initialTab?: InspectorTab) => void;
  onVisibleResourcesChange?: (refs: ResourceRef[]) => void;
  onPreviewMutation: (req: MutationRequest) => void;
  onOpenDiagnostics: () => void;
  onOpenRbac: () => void;
  onExplainRbacDenial?: (info: {
    verb: string;
    group: string;
    resource: string;
    namespace: string | null;
    reason: string;
  }) => void;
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
  inspectorOpen = false,
  density,
  headingLevel = 'h1',
  workloadsCounts = null,
  onSelectResource,
  onVisibleResourcesChange,
  onPreviewMutation,
  onOpenDiagnostics,
  onOpenRbac,
  onExplainRbacDenial,
  onFreshness,
}: ResourceListViewProps) {
  const [tabIdx, setTabIdx] = useState(0);
  const [search, setSearch] = useState('');
  const [podFacet, setPodFacet] = useState<'all' | 'failing' | 'running' | 'succeeded'>('all');
  const [state, setState] = useState<RequestState>('idle');
  const [rows, setRows] = useState<ResourceSummary[]>([]);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [lastSuccessAt, setLastSuccessAt] = useState<string | null>(null);

  // CRD catalog + searchable grouped combobox state
  const [crds, setCrds] = useState<ApiResourceDescriptor[]>([]);
  const [selectedCrd, setSelectedCrd] = useState<ApiResourceDescriptor | null>(null);
  const [crdMenuOpen, setCrdMenuOpen] = useState(false);
  const [crdFilter, setCrdFilter] = useState('');
  const crdMenuRef = useRef<HTMLDivElement>(null);
  const crdTriggerRef = useRef<HTMLButtonElement>(null);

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
    setCrdMenuOpen(false);
    setCrdFilter('');
  }, [section]);

  useEffect(() => {
    setShowCreateYaml(false);
  }, [context?.id, writeModeActive]);

  useEffect(() => {
    if (!crdMenuOpen) return undefined;
    const onMouseDown = (e: MouseEvent) => {
      if (crdMenuRef.current && e.target instanceof Node && !crdMenuRef.current.contains(e.target)) {
        setCrdMenuOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setCrdMenuOpen(false);
        crdTriggerRef.current?.focus();
      }
    };
    window.addEventListener('mousedown', onMouseDown);
    window.addEventListener('keydown', onKeyDown, true);
    return () => {
      window.removeEventListener('mousedown', onMouseDown);
      window.removeEventListener('keydown', onKeyDown, true);
    };
  }, [crdMenuOpen]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const inEditable =
        e.target instanceof HTMLInputElement ||
        e.target instanceof HTMLTextAreaElement ||
        e.target instanceof HTMLSelectElement;
      if (e.key === '/' && !e.ctrlKey && !e.metaKey && !e.altKey && !inEditable) {
        if (document.querySelector('dialog[open]')) return;
        e.preventDefault();
        searchInputRef.current?.focus();
        searchInputRef.current?.select();
        return;
      }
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

  const groupedCrds = useMemo(() => {
    const q = crdFilter.trim().toLowerCase();
    const filtered = q
      ? crds.filter((c) =>
          `${c.kind} ${c.plural} ${c.group} ${c.apiVersion}`.toLowerCase().includes(q),
        )
      : crds;
    const map = new Map<string, ApiResourceDescriptor[]>();
    for (const c of filtered) {
      const grp = c.group || 'core';
      const bucket = map.get(grp) ?? [];
      bucket.push(c);
      map.set(grp, bucket);
    }
    return Array.from(map.entries()).sort(([a], [b]) => a.localeCompare(b));
  }, [crds, crdFilter]);

  const activeSpec: ResourceTabSpec | null = useMemo(() => {
    if (section === 'crds') {
      if (!selectedCrd) return null;
      return {
        label: pluralizeCrdTitle(selectedCrd),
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
      const hay = `${r.resourceRef.name} ${r.resourceRef.namespace ?? ''} ${r.statusLabel} ${r.nodeName ?? ''} ${Object.values(r.summaryFields).join(' ')}`.toLowerCase();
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

  // Discover dynamic CRD columns from printerColumns or non-empty summaryFields
  const dynamicCrdColumns = useMemo(() => {
    if (section !== 'crds' || !selectedCrd) return [];
    const declared = (selectedCrd.printerColumns ?? []).filter(
      (c) => c.name.toLowerCase() !== 'age' && c.name.toLowerCase() !== 'name',
    );
    if (declared.length > 0) {
      return declared.slice(0, 4).map((c) => ({
        name: c.name,
        numeric: c.colType === 'integer' || c.colType === 'number',
      }));
    }
    const keys: string[] = [];
    for (const r of rows.slice(0, 25)) {
      for (const k of Object.keys(r.summaryFields)) {
        if (k.toLowerCase() !== 'age' && !keys.includes(k)) {
          keys.push(k);
        }
      }
      if (keys.length >= 3) break;
    }
    return keys.slice(0, 3).map((name) => ({ name, numeric: false }));
  }, [section, selectedCrd, rows]);

  const columns: ColumnDef<ResourceSummary>[] = useMemo(() => {
    const plural = activeSpec?.plural ?? '';
    const isPodList = plural === 'pods';
    const isConfigMap = plural === 'configmaps';
    const isSecret = plural === 'secrets';
    const isService = plural === 'services';
    const isServiceAccount = plural === 'serviceaccounts';
    const omitGenericStatus = isConfigMap || isSecret || isService || isServiceAccount;

    // P0-1: NAME cell contains ONLY the clean resource name (no quick-action buttons inside NAME)
    // Pure percentages summing to 100% prevent mixed %+px overflow under table-layout: fixed.
    const nameWidthFull = isPodList
      ? '35%'
      : isService
        ? '28%'
        : plural === 'nodes'
          ? '16%'
          : isConfigMap
            ? '48%'
            : isSecret
              ? '34%'
              : isServiceAccount
                ? '36%'
                : plural === 'cronjobs'
                  ? '26%'
                  : plural === 'ingresses'
                    ? '26%'
                    : plural === 'rolebindings' || plural === 'clusterrolebindings'
                      ? '28%'
                      : plural === 'persistentvolumeclaims' || plural === 'persistentvolumes'
                        ? '30%'
                        : section === 'crds' && dynamicCrdColumns.length > 0
                          ? `${Math.max(24, 58 - dynamicCrdColumns.length * 10)}%`
                          : '34%';

    const nameCol: ColumnDef<ResourceSummary> = {
      id: 'name',
      header: 'Name',
      sortable: true,
      width: inspectorOpen ? (isServiceAccount ? '50%' : '43%') : nameWidthFull,
      sortValue: (r) => r.resourceRef.name,
      render: (r) => (
        <span className="mono name-cell-text" style={{ fontWeight: 600 }} title={r.resourceRef.name}>
          {r.resourceRef.name}
        </span>
      ),
    };

    // P1-9: Compact master list in split-pane mode (pure % summing to 100%)
    if (inspectorOpen) {
      const compactCols: ColumnDef<ResourceSummary>[] = [nameCol];
      if (!omitGenericStatus) {
        compactCols.push({
          id: 'status',
          header: 'Status',
          sortable: true,
          width: '31%',
          sortValue: (r) => r.statusLabel,
          render: (r) => <HealthBadge health={r.health} label={r.statusLabel} title={r.statusLabel} />,
        });
      } else if (isService) {
        compactCols.push({
          id: 'type',
          header: 'Type',
          sortable: true,
          width: '31%',
          sortValue: (r) => r.summaryFields['Type'] ?? r.statusLabel,
          render: (r) => <span className="mono">{r.summaryFields['Type'] ?? r.statusLabel}</span>,
        });
      } else if (isConfigMap || isSecret) {
        compactCols.push({
          id: 'keys',
          header: 'Keys',
          sortable: true,
          type: 'number',
          width: '26%',
          sortValue: (r) => parseLeadingNumber(r.summaryFields['Keys']),
          render: (r) => <span className="tabular cell-secondary">{r.summaryFields['Keys'] ?? '0'}</span>,
        });
      } else if (isServiceAccount) {
        compactCols.push({
          id: 'secrets',
          header: 'Secrets',
          sortable: true,
          type: 'number',
          width: '22%',
          sortValue: (r) => parseLeadingNumber(r.summaryFields['Secrets']),
          render: (r) => <span className="tabular cell-secondary">{r.summaryFields['Secrets'] ?? '0'}</span>,
        });
      }
      if (!activeSpec?.clusterScoped) {
        compactCols.push({
          id: 'namespace',
          header: 'Namespace',
          sortable: true,
          width: isServiceAccount ? '28%' : isConfigMap || isSecret ? '31%' : '26%',
          sortValue: (r) => r.resourceRef.namespace ?? '',
          render: (r) => (
            <span className="mono cell-secondary" title={r.resourceRef.namespace ?? undefined}>
              {r.resourceRef.namespace ?? '-'}
            </span>
          ),
        });
      } else {
        compactCols.push({
          id: 'age',
          header: 'Age',
          sortable: true,
          type: 'number',
          width: '26%',
          sortValue: (r) => r.ageSeconds ?? 0,
          render: (r) => <span className="tabular cell-secondary">{formatAge(r.ageSeconds)}</span>,
        });
      }
      return compactCols;
    }

    const cols: ColumnDef<ResourceSummary>[] = [nameCol];

    if (!activeSpec?.clusterScoped) {
      cols.push({
        id: 'namespace',
        header: 'Namespace',
        sortable: true,
        width: isPodList ? '11%' : isConfigMap || isServiceAccount ? '20%' : '13%',
        sortValue: (r) => r.resourceRef.namespace ?? '',
        render: (r) => (
          <span className="mono cell-secondary" title={r.resourceRef.namespace ?? undefined}>
            {r.resourceRef.namespace ?? '-'}
          </span>
        ),
      });
    }

    if (!omitGenericStatus) {
      cols.push({
        id: 'status',
        header: 'Status',
        sortable: true,
        width: plural === 'nodes' ? '16%' : isPodList ? '12%' : '11%',
        sortValue: (r) => r.statusLabel,
        render: (r) => <HealthBadge health={r.health} label={r.statusLabel} title={r.statusLabel} />,
      });
    }

    if (isPodList) {
      cols.push(
        {
          id: 'ready',
          header: 'Ready',
          sortable: true,
          width: '6%',
          sortValue: (r) => r.summaryFields['Ready'] ?? '',
          render: (r) => <span className="tabular">{r.summaryFields['Ready'] ?? '-'}</span>,
        },
        {
          id: 'restarts',
          header: 'Restarts',
          sortable: true,
          type: 'number',
          width: '9%',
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
          width: '10%',
          sortValue: (r) => r.nodeName ?? '',
          render: (r) => (
            <span className="mono cell-secondary" title={r.nodeName ?? undefined}>
              {r.nodeName ?? '-'}
            </span>
          ),
        },
      );
    } else if (['deployments', 'statefulsets', 'daemonsets', 'replicasets'].includes(plural)) {
      cols.push({
        id: 'replicas',
        header: 'Ready / Desired',
        sortable: true,
        type: 'number',
        width: '28%',
        sortValue: (r) => r.replicasDesired ?? 0,
        render: (r) => (
          <span className="tabular">
            {r.replicasReady ?? 0}/{r.replicasDesired ?? 0}
          </span>
        ),
      });
    } else if (plural === 'nodes') {
      cols.push(
        {
          id: 'roles',
          header: 'Roles',
          sortable: true,
          width: '11%',
          sortValue: (r) => r.summaryFields['Roles'] ?? '',
          render: (r) => (
            <span title={r.summaryFields['Roles'] ?? undefined}>
              {r.summaryFields['Roles'] ?? '-'}
            </span>
          ),
        },
        {
          id: 'cpu',
          header: 'CPU',
          sortable: true,
          type: 'number',
          width: '7%',
          sortValue: (r) => parseCpuCores(r.summaryFields['CPU Capacity']),
          render: (r) => (
            <span className="tabular" title={r.summaryFields['CPU Capacity'] ?? undefined}>
              {r.summaryFields['CPU Capacity'] ?? '-'}
            </span>
          ),
        },
        {
          id: 'memory',
          header: 'Memory',
          sortable: true,
          type: 'number',
          width: '9%',
          sortValue: (r) => parseCapacityBytes(r.summaryFields['Memory Capacity']),
          render: (r) => <span className="tabular">{r.summaryFields['Memory Capacity'] ?? '-'}</span>,
        },
        {
          id: 'podsCap',
          header: 'Pods',
          sortable: true,
          type: 'number',
          width: '6%',
          sortValue: (r) => parseLeadingNumber(r.summaryFields['Pod Capacity']),
          render: (r) => <span className="tabular">{r.summaryFields['Pod Capacity'] ?? '-'}</span>,
        },
        {
          id: 'version',
          header: 'Version',
          sortable: true,
          width: '12%',
          sortValue: (r) => r.summaryFields['Version'] ?? '',
          render: (r) => (
            <span className="mono" title={r.summaryFields['Version'] ?? undefined}>
              {r.summaryFields['Version'] ?? '-'}
            </span>
          ),
        },
        {
          id: 'ip',
          header: 'Internal IP',
          sortable: true,
          width: '10%',
          sortValue: (r) => r.podIp ?? '',
          render: (r) => <span className="mono cell-secondary">{r.podIp ?? '-'}</span>,
        },
      );
    } else if (plural === 'jobs') {
      cols.push({
        id: 'completions',
        header: 'Completions',
        sortable: true,
        width: '28%',
        sortValue: (r) => r.summaryFields['Completions'] ?? '',
        render: (r) => <span className="tabular">{r.summaryFields['Completions'] ?? '-'}</span>,
      });
    } else if (plural === 'cronjobs') {
      cols.push(
        {
          id: 'schedule',
          header: 'Schedule',
          sortable: true,
          width: '13%',
          sortValue: (r) => r.summaryFields['Schedule'] ?? '',
          render: (r) => <span className="mono">{r.summaryFields['Schedule'] ?? '-'}</span>,
        },
        {
          id: 'lastSchedule',
          header: 'Last Schedule',
          sortable: true,
          width: '13%',
          sortValue: (r) => r.summaryFields['Last Schedule'] ?? '',
          render: (r) => (
            <span className="tabular cell-secondary" title={r.summaryFields['Last Schedule'] ?? undefined}>
              {formatRelativeTime(r.summaryFields['Last Schedule'])}
            </span>
          ),
        },
        {
          id: 'suspended',
          header: 'Suspended',
          sortable: true,
          width: '10%',
          sortValue: (r) => r.summaryFields['Suspended'] ?? '',
          render: (r) => <span>{r.summaryFields['Suspended'] ?? '-'}</span>,
        },
      );
    } else if (isService) {
      cols.push(
        {
          id: 'type',
          header: 'Type',
          sortable: true,
          width: '12%',
          sortValue: (r) => r.summaryFields['Type'] ?? r.statusLabel,
          render: (r) => (
            <span
              className="status-pill stale mono"
              style={{ fontSize: '0.73rem' }}
              title={r.summaryFields['Type'] ?? r.statusLabel}
            >
              <span>{r.summaryFields['Type'] ?? r.statusLabel}</span>
            </span>
          ),
        },
        {
          id: 'clusterIp',
          header: 'Cluster IP',
          sortable: true,
          width: '13%',
          sortValue: (r) => r.summaryFields['Cluster IP'] ?? '',
          render: (r) => <span className="mono cell-secondary">{r.summaryFields['Cluster IP'] ?? '-'}</span>,
        },
        {
          id: 'ports',
          header: 'Ports',
          sortable: true,
          width: '20%',
          sortValue: (r) => r.summaryFields['Ports'] ?? '',
          render: (r) => (
            <span className="mono" title={r.summaryFields['Ports'] ?? undefined}>
              {r.summaryFields['Ports'] ?? '-'}
            </span>
          ),
        },
      );
    } else if (plural === 'ingresses') {
      cols.push(
        {
          id: 'class',
          header: 'Class',
          sortable: true,
          width: '13%',
          sortValue: (r) => r.summaryFields['Class'] ?? '',
          render: (r) => <span className="mono">{r.summaryFields['Class'] ?? '-'}</span>,
        },
        {
          id: 'hosts',
          header: 'Hosts',
          sortable: true,
          width: '23%',
          sortValue: (r) => r.summaryFields['Hosts'] ?? '',
          render: (r) => (
            <span className="mono" title={r.summaryFields['Hosts'] ?? undefined}>
              {r.summaryFields['Hosts'] ?? '*'}
            </span>
          ),
        },
      );
    } else if (isConfigMap) {
      cols.push({
        id: 'keys',
        header: 'Keys',
        sortable: true,
        type: 'number',
        width: '18%',
        sortValue: (r) => parseLeadingNumber(r.summaryFields['Keys']),
        render: (r) => <span className="tabular">{r.summaryFields['Keys'] ?? '0'}</span>,
      });
    } else if (isSecret) {
      cols.push(
        {
          id: 'type',
          header: 'Type',
          sortable: true,
          width: '27%',
          sortValue: (r) => r.summaryFields['Type'] ?? r.statusLabel,
          render: (r) => (
            <span className="mono cell-secondary" title={r.summaryFields['Type'] ?? r.statusLabel}>
              {r.summaryFields['Type'] ?? r.statusLabel}
            </span>
          ),
        },
        {
          id: 'keys',
          header: 'Keys',
          sortable: true,
          type: 'number',
          width: '12%',
          sortValue: (r) => parseLeadingNumber(r.summaryFields['Keys']),
          render: (r) => <span className="tabular">{r.summaryFields['Keys'] ?? '0'}</span>,
        },
      );
    } else if (isServiceAccount) {
      cols.push(
        {
          id: 'secrets',
          header: 'Secrets',
          sortable: true,
          type: 'number',
          width: '12%',
          sortValue: (r) => parseLeadingNumber(r.summaryFields['Secrets']),
          render: (r) => <span className="tabular">{r.summaryFields['Secrets'] ?? '0'}</span>,
        },
        {
          id: 'pullSecrets',
          header: 'Image Pull Secrets',
          sortable: true,
          type: 'number',
          width: '18%',
          sortValue: (r) => parseLeadingNumber(r.summaryFields['Image Pull Secrets']),
          render: (r) => <span className="tabular">{r.summaryFields['Image Pull Secrets'] ?? '0'}</span>,
        },
      );
    } else if (plural === 'rolebindings' || plural === 'clusterrolebindings') {
      cols.push(
        {
          id: 'role',
          header: 'Role',
          sortable: true,
          width: '24%',
          sortValue: (r) => r.summaryFields['Role'] ?? '',
          render: (r) => (
            <span className="mono" title={r.summaryFields['Role'] ?? undefined}>
              {r.summaryFields['Role'] ?? '-'}
            </span>
          ),
        },
        {
          id: 'subjects',
          header: 'Subjects',
          sortable: true,
          type: 'number',
          width: '10%',
          sortValue: (r) => parseLeadingNumber(r.summaryFields['Subjects']),
          render: (r) => <span className="tabular">{r.summaryFields['Subjects'] ?? '-'}</span>,
        },
      );
    } else if (plural === 'persistentvolumeclaims' || plural === 'persistentvolumes') {
      cols.push(
        {
          id: 'capacity',
          header: 'Capacity',
          sortable: true,
          type: 'number',
          width: '12%',
          sortValue: (r) => parseCapacityBytes(r.summaryFields['Capacity']),
          render: (r) => <span className="tabular">{r.summaryFields['Capacity'] || '-'}</span>,
        },
        {
          id: 'storageClass',
          header: 'Storage Class',
          sortable: true,
          width: activeSpec?.clusterScoped ? '33%' : '20%',
          sortValue: (r) => r.summaryFields['StorageClass'] ?? '',
          render: (r) => (
            <span className="mono cell-secondary">{r.summaryFields['StorageClass'] || '-'}</span>
          ),
        },
      );
    } else if (section === 'crds' && dynamicCrdColumns.length > 0) {
      const perColPct = `${Math.floor(40 / dynamicCrdColumns.length)}%`;
      for (const dyn of dynamicCrdColumns) {
        cols.push({
          id: `crd-${dyn.name}`,
          header: dyn.name,
          sortable: true,
          type: dyn.numeric ? 'number' : 'text',
          width: perColPct,
          sortValue: (r) =>
            dyn.numeric
              ? parseLeadingNumber(r.summaryFields[dyn.name])
              : (r.summaryFields[dyn.name] ?? ''),
          render: (r) => {
            const val = r.summaryFields[dyn.name];
            return (
              <span className={dyn.numeric ? 'tabular' : 'mono cell-secondary'} title={val || undefined}>
                {val || '-'}
              </span>
            );
          },
        });
      }
    } else {
      cols.push({
        id: 'summary',
        header: 'Details',
        width: activeSpec?.clusterScoped ? '41%' : '28%',
        render: (r) => {
          const text = Object.entries(r.summaryFields)
            .slice(0, 3)
            .map(([k, v]) => `${k}: ${v}`)
            .join(' · ');
          return (
            <span style={{ color: 'var(--wackops-ink-muted)' }} title={text || undefined}>
              {text || '-'}
            </span>
          );
        },
      });
    }

    cols.push({
      id: 'age',
      header: 'Age',
      sortable: true,
      type: 'number',
      width: isPodList || plural === 'nodes' ? '6%' : '7%',
      sortValue: (r) => r.ageSeconds ?? 0,
      render: (r) => <span className="tabular cell-secondary">{formatAge(r.ageSeconds)}</span>,
    });

    // Dedicated trailing ACTIONS column (never overlays NAME text)
    cols.push({
      id: 'actions',
      header: 'Actions',
      type: 'actions',
      width: isPodList ? '11%' : '7%',
      render: (r) => (
        <span className="row-actions-inline" onClick={(e) => e.stopPropagation()}>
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
      ),
    });

    return cols;
  }, [activeSpec, inspectorOpen, onSelectResource, section, dynamicCrdColumns]);

  const titleLabel =
    section === 'crds'
      ? activeSpec
        ? `Custom Resources · ${activeSpec.label}`
        : 'Custom Resources'
      : activeSpec?.label ?? 'Custom Resources';
  const isFiltered = Boolean(search.trim()) || (section === 'pods' && podFacet !== 'all');
  const countDisplay = allowsNumericCount(state)
    ? isFiltered
      ? `${filteredRows.length} of ${rows.length}`
      : `${rows.length}`
    : '--';
  const isOffline = state === 'offline' || context?.connectionState === 'offline';

  const filterPlaceholder =
    activeSpec?.plural === 'nodes'
      ? inspectorOpen
        ? 'Filter Nodes by name, role, or status...'
        : 'Filter Nodes by name, role, or status (/ to filter)...'
      : inspectorOpen
        ? `Filter ${activeSpec?.label ?? 'resources'} by name, namespace, or status...`
        : `Filter ${activeSpec?.label ?? 'resources'} by name, namespace, or status (/ to filter)...`;

  const tableCaption =
    activeSpec?.plural === 'nodes'
      ? 'Cluster Nodes'
      : `${activeSpec?.label ?? 'Custom Resources'} in ${scopeLabel(effectiveScope)}`;

  return (
    <>
      <div className="view-header">
        <div>
          {headingLevel === 'h2' ? (
            <h2 className="view-title">
              {titleLabel}{' '}
              <span className="tabular" style={{ color: 'var(--wackops-ink-muted)', fontWeight: 500 }}>
                ({countDisplay})
              </span>
            </h2>
          ) : (
            <h1 className="view-title">
              {titleLabel}{' '}
              <span className="tabular" style={{ color: 'var(--wackops-ink-muted)', fontWeight: 500 }}>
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
        <div
          className="tab-list"
          role="tablist"
          aria-label={`${capitalizeSection(section)} resource kinds`}
        >
          {SECTION_TABS[section].map((t, idx) => {
            const tabCount =
              section === 'workloads' && workloadsCounts
                ? t.plural === 'deployments'
                  ? workloadsCounts.deployments
                  : t.plural === 'statefulsets'
                    ? workloadsCounts.statefulsets
                    : t.plural === 'daemonsets'
                      ? workloadsCounts.daemonsets
                      : t.plural === 'cronjobs'
                        ? workloadsCounts.cronjobs
                        : null
                : null;
            return (
              <button
                key={t.plural}
                type="button"
                role="tab"
                aria-selected={idx === tabIdx}
                aria-label={typeof tabCount === 'number' ? `${t.label} (${tabCount})` : t.label}
                className="tab-btn"
                onClick={() => setTabIdx(idx)}
              >
                {t.label}
                {typeof tabCount === 'number' && (
                  <>
                    {' '}
                    <span className="tabular" style={{ marginLeft: 3, color: 'var(--wackops-ink-muted)', fontWeight: 500 }}>
                      ({tabCount})
                    </span>
                  </>
                )}
              </button>
            );
          })}
        </div>
      )}

      {section === 'crds' && (
        <div className="toolbar-row">
          <span style={{ fontSize: '0.8rem', fontWeight: 600 }}>
            Custom Resource Definition ({allowsNumericCount(state) ? crds.length : '--'}):
          </span>
          <div ref={crdMenuRef} className="dropdown-wrap">
            <button
              ref={crdTriggerRef}
              type="button"
              className="bar-chip"
              style={{ minWidth: 320, justifyContent: 'space-between' }}
              aria-haspopup="dialog"
              aria-expanded={crdMenuOpen}
              aria-label="Select Custom Resource Definition"
              disabled={crds.length === 0}
              onClick={() => setCrdMenuOpen((o) => !o)}
            >
              <span className="mono" style={{ overflow: 'hidden', textOverflow: 'ellipsis' }}>
                {selectedCrd
                  ? `${selectedCrd.kind} (${selectedCrd.apiVersion})`
                  : 'No CRDs discovered'}
              </span>
              <ChevronDown size={14} aria-hidden="true" style={{ flexShrink: 0 }} />
            </button>

            {crdMenuOpen && (
              <div
                className="dropdown-panel"
                style={{ minWidth: 400, maxWidth: 520, maxHeight: 420 }}
                role="dialog"
                aria-label="Search Custom Resource Definitions"
              >
                <input
                  type="search"
                  className="input dropdown-search"
                  aria-label="Search CRDs by kind or API group"
                  placeholder="Search CRDs by kind, plural, or API group..."
                  value={crdFilter}
                  autoFocus
                  onChange={(e) => setCrdFilter(e.target.value)}
                />
                <div className="dropdown-list" role="listbox" aria-label="Custom Resource Definitions">
                  {groupedCrds.length === 0 ? (
                    <div style={{ padding: 10, fontSize: '0.8rem', color: 'var(--wackops-ink-muted)' }}>
                      No matching Custom Resource Definitions.
                    </div>
                  ) : (
                    groupedCrds.map(([grp, items]) => (
                      <div key={grp}>
                        <div className="palette-group-header mono">
                          {grp} ({items.length})
                        </div>
                        {items.map((c) => {
                          const key = `${c.apiVersion}/${c.plural}`;
                          const isSelected =
                            selectedCrd?.apiVersion === c.apiVersion &&
                            selectedCrd?.plural === c.plural;
                          return (
                            <button
                              key={key}
                              type="button"
                              role="option"
                              aria-selected={isSelected}
                              className="dropdown-item"
                              onClick={() => {
                                setSelectedCrd(c);
                                setCrdMenuOpen(false);
                              }}
                            >
                              <div style={{ minWidth: 0 }}>
                                <div style={{ fontWeight: 600 }} className="mono">
                                  {c.kind}
                                </div>
                                <div style={{ fontSize: '0.72rem', color: 'var(--wackops-ink-muted)' }} className="mono">
                                  {c.apiVersion} · {c.namespaced ? 'Namespaced' : 'Cluster'}
                                </div>
                              </div>
                              {isSelected && <Check size={14} aria-hidden="true" style={{ color: 'var(--wackops-brand-accent)', flexShrink: 0 }} />}
                            </button>
                          );
                        })}
                      </div>
                    ))
                  )}
                </div>
              </div>
            )}
          </div>
          {selectedCrd && (
            <span className="status-pill stale mono">
              {selectedCrd.namespaced ? 'Namespaced' : 'Cluster-scoped'}
            </span>
          )}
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
              className="btn btn-action"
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
          style={{ minWidth: 240, flex: '0 1 360px' }}
          aria-label={`Filter ${activeSpec?.label ?? 'Custom Resources'}`}
          placeholder={filterPlaceholder}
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
                  aria-label={count !== null ? `${label}, ${count}` : label}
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
        onExplainRbac={
          state === 'unauthorized' && onExplainRbacDenial && activeSpec
            ? () => {
                const grp = activeSpec.apiVersion.includes('/')
                  ? activeSpec.apiVersion.split('/')[0]!
                  : '';
                onExplainRbacDenial({
                  verb: 'list',
                  group: grp,
                  resource: activeSpec.plural,
                  namespace: effectiveScope.kind === 'single' ? effectiveScope.namespace : null,
                  reason: error?.message ?? `403 Forbidden listing ${activeSpec.plural}`,
                });
              }
            : undefined
        }
      />

      {allowsNumericCount(state) && (
        <DataTable
          key={`${section}-${activeSpec?.plural ?? 'none'}`}
          caption={tableCaption}
          rows={filteredRows}
          columns={columns}
          getRowId={(r) => r.resourceRef.uid}
          selectedRowId={selectedUid}
          onSelectRow={(r) => onSelectResource(r.resourceRef)}
          onSortedRowsChange={handleSortedRowsChange}
          defaultSort={{ colId: 'name', dir: 'ascending' }}
          rowHeight={density === 'compact' ? 34 : 40}
          tableLayout="fixed"
          emptyContent={
            <div className="empty-state">
              <h2>
                No {activeSpec?.label ?? 'resources'} in {scopeLabel(effectiveScope)}
              </h2>
              <p>
                {search.trim() || podFacet !== 'all'
                  ? 'No resources match your active filter.'
                  : `The Kubernetes API returned 0 ${activeSpec?.label ?? 'resources'} for this scope.`}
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
