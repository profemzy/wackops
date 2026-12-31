import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Maximize2, RefreshCw, ZoomIn, ZoomOut } from 'lucide-react';
import { getApi } from '@/api/client';
import { HealthBadge } from '@/components/StatusBadge';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import type {
  ContextInfo,
  DependencyGraph,
  EdgeKind,
  ErrorDetail,
  Generation,
  GraphNode,
  NamespaceScope,
  RequestState,
  ResourceRef,
} from '@/types/ipc';
import { allowsNumericCount, scopeLabel } from '@/types/ipc';

interface DependencyMapViewProps {
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  onSelectResource?: (ref: ResourceRef) => void;
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

const EDGE_LABELS: Record<EdgeKind, { label: string; color: string }> = {
  ownerRef: { label: 'Ownership (ownerRef)', color: 'var(--isakoso-brand-text)' },
  scheduledOn: { label: 'Hosted on Node (spec.nodeName)', color: 'var(--isakoso-info-icon)' },
  serviceSelector: { label: 'Service Selector -> Pod', color: 'var(--isakoso-healthy-icon)' },
  ingressBackend: { label: 'Ingress -> Service', color: 'var(--isakoso-warning-icon)' },
  configRef: { label: 'Config / Secret / PVC Ref', color: 'var(--isakoso-stale-icon)' },
};

const COLUMN_GROUPS: Array<{ id: string; title: string; kinds: string[] }> = [
  { id: 'ingress', title: 'Ingress', kinds: ['Ingress'] },
  { id: 'service', title: 'Service', kinds: ['Service'] },
  { id: 'workload', title: 'Workload', kinds: ['Deployment', 'StatefulSet', 'DaemonSet', 'Job', 'CronJob'] },
  { id: 'rs', title: 'ReplicaSet', kinds: ['ReplicaSet'] },
  { id: 'pod', title: 'Pod', kinds: ['Pod'] },
  { id: 'config', title: 'Config & Storage', kinds: ['ConfigMap', 'Secret', 'PersistentVolumeClaim', 'ServiceAccount'] },
  { id: 'node', title: 'Node', kinds: ['Node'] },
];

const CARD_W = 196;
const CARD_H = 52;
const COL_GAP = 72;
const ROW_GAP = 16;
const HEADER_Y = 32;
const OVERVIEW_NODE_LIMIT = 80;

function kindGroupIndex(kind: string): number {
  const idx = COLUMN_GROUPS.findIndex((g) => g.kinds.includes(kind));
  return idx >= 0 ? idx : 3;
}

function guessApiVersion(kind: string): string {
  if (['Deployment', 'StatefulSet', 'DaemonSet', 'ReplicaSet'].includes(kind)) return 'apps/v1';
  if (['Job', 'CronJob'].includes(kind)) return 'batch/v1';
  if (['Ingress', 'NetworkPolicy'].includes(kind)) return 'networking.k8s.io/v1';
  return 'v1';
}

function guessPlural(kind: string): string {
  const map: Record<string, string> = {
    Pod: 'pods',
    Node: 'nodes',
    Deployment: 'deployments',
    StatefulSet: 'statefulsets',
    DaemonSet: 'daemonsets',
    ReplicaSet: 'replicasets',
    Job: 'jobs',
    CronJob: 'cronjobs',
    Service: 'services',
    Ingress: 'ingresses',
    ConfigMap: 'configmaps',
    Secret: 'secrets',
    PersistentVolumeClaim: 'persistentvolumeclaims',
    ServiceAccount: 'serviceaccounts',
  };
  return map[kind] ?? `${kind.toLowerCase()}s`;
}

interface PositionedNode {
  node: GraphNode;
  x: number;
  y: number;
}

export function DependencyMapView({
  context,
  generation,
  scope,
  onSelectResource,
  onFreshness,
}: DependencyMapViewProps) {
  const [state, setState] = useState<RequestState>('idle');
  const [graph, setGraph] = useState<DependencyGraph | null>(null);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [zoom, setZoom] = useState(1);
  const [pan, setPan] = useState({ x: 24, y: 24 });
  const [kindFilter, setKindFilter] = useState<string>('all');
  const [nsFilter, setNsFilter] = useState<string>('all');
  const [search, setSearch] = useState('');
  const [connectedOnly, setConnectedOnly] = useState(true);
  const [showAllNodes, setShowAllNodes] = useState(false);
  const [selectedNode, setSelectedNode] = useState<GraphNode | null>(null);

  const canvasRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{ x: number; y: number; panX: number; panY: number } | null>(null);
  const seqRef = useRef(0);
  const prevCtxRef = useRef<string | null>(null);

  const load = async () => {
    if (!context) {
      setGraph(null);
      return;
    }
    const targetCtxId = context.id;
    const seq = ++seqRef.current;
    const contextChanged = prevCtxRef.current !== targetCtxId;
    if (contextChanged) {
      prevCtxRef.current = targetCtxId;
      setGraph(null);
      setSelectedNode(null);
      setNsFilter('all');
      setShowAllNodes(false);
    }
    setState('loading');
    setError(null);
    try {
      const res = await getApi().getDependencyGraph(targetCtxId, generation, scope);
      if (seq !== seqRef.current || res.contextId !== targetCtxId) return;
      setState(res.state);
      setError(res.error);
      setGraph(res.data);
      setSelectedNode(null);
      onFreshness?.(targetCtxId, res.state, res.lastSuccessAt, res.error);
      if (res.data && contextChanged) {
        // Default to showing connected nodes on initial load when the cluster graph is dense
        setConnectedOnly(res.data.nodes.length > 40);
        setShowAllNodes(false);
      }
    } catch (err) {
      if (seq !== seqRef.current) return;
      setState('error');
      setError({
        code: 'GRAPH_ERROR',
        message: String(err),
        httpStatus: null,
        retryable: true,
        nextStep: 'Retry building dependency graph.',
        correlationId: 'local',
      });
    }
  };

  useEffect(() => {
    void load();
    return () => {
      seqRef.current += 1;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [context?.id, generation, scope.kind, scope.kind === 'single' ? scope.namespace : '']);

  const kinds = useMemo(() => {
    if (!graph) return [];
    return Array.from(new Set(graph.nodes.map((n) => n.kind))).sort();
  }, [graph]);

  const namespacesInGraph = useMemo(() => {
    if (!graph) return [];
    return Array.from(
      new Set(graph.nodes.map((n) => n.namespace).filter((ns): ns is string => Boolean(ns))),
    ).sort();
  }, [graph]);

  const topNamespaces = useMemo(() => {
    if (!graph) return [];
    const counts = new Map<string, number>();
    for (const n of graph.nodes) {
      if (n.namespace) counts.set(n.namespace, (counts.get(n.namespace) ?? 0) + 1);
    }
    return Array.from(counts.entries())
      .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
      .slice(0, 5)
      .map(([ns, count]) => ({ ns, count }));
  }, [graph]);

  const degreeByUid = useMemo(() => {
    const counts = new Map<string, number>();
    if (!graph) return counts;
    for (const e of graph.edges) {
      counts.set(e.sourceUid, (counts.get(e.sourceUid) ?? 0) + 1);
      counts.set(e.targetUid, (counts.get(e.targetUid) ?? 0) + 1);
    }
    return counts;
  }, [graph]);

  const { displayedNodes, totalMatchingNodes, truncated } = useMemo(() => {
    if (!graph) return { displayedNodes: [] as GraphNode[], totalMatchingNodes: 0, truncated: false };
    const q = search.trim().toLowerCase();

    // First filter by namespace, kind, search, and connected-only
    let filtered = graph.nodes.filter((n) => {
      if (kindFilter !== 'all' && n.kind !== kindFilter) return false;
      if (nsFilter !== 'all') {
        // Keep cluster-scoped Nodes connected to pods in this namespace
        if (n.namespace !== nsFilter && n.kind !== 'Node') return false;
      }
      if (connectedOnly && (degreeByUid.get(n.uid) ?? 0) === 0) return false;
      if (q) {
        const hay = `${n.kind} ${n.name} ${n.namespace ?? ''} ${n.statusLabel}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });

    // If namespace filter is active, prune Nodes not linked to any node in that namespace
    if (nsFilter !== 'all') {
      const nsUids = new Set(filtered.filter((n) => n.namespace === nsFilter).map((n) => n.uid));
      const linkedNodes = new Set<string>();
      for (const e of graph.edges) {
        if (nsUids.has(e.sourceUid)) linkedNodes.add(e.targetUid);
        if (nsUids.has(e.targetUid)) linkedNodes.add(e.sourceUid);
      }
      filtered = filtered.filter((n) => n.namespace === nsFilter || linkedNodes.has(n.uid));
    }

    const total = filtered.length;
    if (!showAllNodes && total > OVERVIEW_NODE_LIMIT) {
      // Preserve connected Workload -> ReplicaSet -> Pod chains by BFS-expanding from highest-priority seeds
      const filteredByUid = new Map(filtered.map((n) => [n.uid, n]));
      const adj = new Map<string, string[]>();
      for (const e of graph.edges) {
        if (!filteredByUid.has(e.sourceUid) || !filteredByUid.has(e.targetUid)) continue;
        const sl = adj.get(e.sourceUid);
        if (sl) sl.push(e.targetUid);
        else adj.set(e.sourceUid, [e.targetUid]);
        const tl = adj.get(e.targetUid);
        if (tl) tl.push(e.sourceUid);
        else adj.set(e.targetUid, [e.sourceUid]);
      }
      const healthRank = (h: GraphNode['health']) => (h === 'danger' ? 0 : h === 'warning' ? 1 : 2);
      const ranked = [...filtered].sort(
        (a, b) =>
          healthRank(a.health) - healthRank(b.health) ||
          (degreeByUid.get(b.uid) ?? 0) - (degreeByUid.get(a.uid) ?? 0) ||
          a.name.localeCompare(b.name),
      );
      const picked = new Set<string>();
      for (const seed of ranked) {
        if (picked.size >= OVERVIEW_NODE_LIMIT) break;
        if (picked.has(seed.uid)) continue;
        const queue = [seed.uid];
        picked.add(seed.uid);
        while (queue.length > 0 && picked.size < OVERVIEW_NODE_LIMIT) {
          const cur = queue.shift()!;
          const neighbors = (adj.get(cur) ?? []).slice(0, 8);
          for (const nb of neighbors) {
            if (picked.size >= OVERVIEW_NODE_LIMIT) break;
            if (!picked.has(nb)) {
              picked.add(nb);
              queue.push(nb);
            }
          }
        }
      }
      return {
        displayedNodes: filtered.filter((n) => picked.has(n.uid)),
        totalMatchingNodes: total,
        truncated: true,
      };
    }

    return { displayedNodes: filtered, totalMatchingNodes: total, truncated: false };
  }, [graph, kindFilter, nsFilter, search, connectedOnly, showAllNodes, degreeByUid]);

  // Compute compact packed column layout for the visible nodes so there are never empty gaps or off-screen columns
  const layout = useMemo(() => {
    const grouped = new Map<number, GraphNode[]>();
    for (const n of displayedNodes) {
      const gi = kindGroupIndex(n.kind);
      const list = grouped.get(gi);
      if (list) list.push(n);
      else grouped.set(gi, [n]);
    }

    const sortedGroupIndices = Array.from(grouped.keys()).sort((a, b) => a - b);
    const positioned = new Map<string, PositionedNode>();
    const headers: Array<{ title: string; count: number; x: number }> = [];

    let curX = 24;
    let maxY = 120;

    for (const gi of sortedGroupIndices) {
      const groupNodes = grouped.get(gi)!;
      groupNodes.sort((a, b) => {
        const nsCmp = (a.namespace ?? '').localeCompare(b.namespace ?? '');
        return nsCmp !== 0 ? nsCmp : a.name.localeCompare(b.name);
      });

      const title = COLUMN_GROUPS[gi]?.title ?? 'Other';
      // Wrap tall columns into neat sub-columns (up to 14 rows per sub-column) so the graph stays compact & readable
      const maxRowsPerSubCol = Math.max(8, Math.min(14, Math.ceil(Math.sqrt(groupNodes.length * 1.4))));
      const subCols = Math.ceil(groupNodes.length / maxRowsPerSubCol);

      headers.push({ title, count: groupNodes.length, x: curX });

      groupNodes.forEach((node, idx) => {
        const sc = Math.floor(idx / maxRowsPerSubCol);
        const row = idx % maxRowsPerSubCol;
        const x = curX + sc * (CARD_W + 20);
        const y = HEADER_Y + 22 + row * (CARD_H + ROW_GAP);
        positioned.set(node.uid, { node, x, y });
        maxY = Math.max(maxY, y + CARD_H + 28);
      });

      curX += subCols * (CARD_W + 20) - 20 + COL_GAP;
    }

    const width = Math.max(400, curX - COL_GAP + 32);
    return { positioned, headers, width, height: maxY };
  }, [displayedNodes]);

  const visibleEdges = useMemo(() => {
    if (!graph) return [];
    return graph.edges.filter(
      (e) => layout.positioned.has(e.sourceUid) && layout.positioned.has(e.targetUid),
    );
  }, [graph, layout.positioned]);

  const fitToView = useCallback(() => {
    const el = canvasRef.current;
    if (!el || layout.positioned.size === 0) {
      setZoom(1);
      setPan({ x: 20, y: 20 });
      return;
    }
    const rect = el.getBoundingClientRect();
    const viewW = Math.max(320, rect.width - 32);
    const viewH = Math.max(240, rect.height - 32);
    const scaleX = viewW / layout.width;
    const scaleY = viewH / layout.height;
    const fitZoom = Math.max(0.35, Math.min(1.05, Math.min(scaleX, scaleY)));
    const offsetX = Math.max(16, Math.round((rect.width - layout.width * fitZoom) / 2));
    const offsetY = Math.max(12, Math.round((rect.height - layout.height * fitZoom) / 2));
    setZoom(Number(fitZoom.toFixed(2)));
    setPan({ x: offsetX, y: offsetY });
  }, [layout]);

  useEffect(() => {
    if (allowsNumericCount(state) && layout.positioned.size > 0) {
      const id = window.requestAnimationFrame(() => fitToView());
      return () => window.cancelAnimationFrame(id);
    }
    return undefined;
  }, [state, layout, fitToView]);

  const selectedEdges = useMemo(() => {
    if (!graph || !selectedNode) return { hostedOrDependents: [], outgoing: [] };
    return {
      hostedOrDependents: graph.edges.filter((e) => e.targetUid === selectedNode.uid),
      outgoing: graph.edges.filter((e) => e.sourceUid === selectedNode.uid),
    };
  }, [graph, selectedNode]);

  useEffect(() => {
    const el = canvasRef.current;
    if (!el) return undefined;
    const onCanvasWheel = (e: WheelEvent) => {
      if (e.ctrlKey || e.metaKey) return;
      e.preventDefault();
      const delta = e.deltaY < 0 ? 0.1 : -0.1;
      setZoom((z) => Math.max(0.25, Math.min(2, Number((z + delta).toFixed(2)))));
    };
    el.addEventListener('wheel', onCanvasWheel, { passive: false });
    return () => el.removeEventListener('wheel', onCanvasWheel);
  }, [state, graph]);

  const openSelectedInInspector = () => {
    if (!selectedNode || !context || !onSelectResource) return;
    onSelectResource({
      contextId: context.id,
      apiVersion: selectedNode.apiVersion || guessApiVersion(selectedNode.kind),
      kind: selectedNode.kind,
      plural: selectedNode.plural || guessPlural(selectedNode.kind),
      namespace: selectedNode.namespace,
      name: selectedNode.name,
      uid: selectedNode.uid,
      resourceVersion: null,
    });
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 10, flex: 1, minHeight: 0 }}>
      <div className="view-header">
        <div>
          <h1 className="view-title">
            Dependency Map{' '}
            <span className="tabular" style={{ color: 'var(--isakoso-ink-muted)', fontWeight: 500 }}>
              (
              {allowsNumericCount(state) && graph
                ? `${displayedNodes.length}${truncated ? ` of ${totalMatchingNodes}` : ''} nodes · ${visibleEdges.length} typed edges`
                : '--'}
              )
            </span>
          </h1>
          <p className="view-scope-subtitle">
            Verified Kubernetes relationships with explicit provenance in <strong>{scopeLabel(scope)}</strong>.
          </p>
        </div>
        <div className="toolbar-row">
          <input
            type="search"
            className="input"
            style={{ width: 180 }}
            aria-label="Filter graph nodes"
            placeholder="Search node..."
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
          {scope.kind !== 'single' && namespacesInGraph.length > 1 && (
            <select
              className="select"
              aria-label="Filter graph by namespace"
              value={nsFilter}
              onChange={(e) => setNsFilter(e.target.value)}
            >
              <option value="all">All namespaces ({namespacesInGraph.length})</option>
              {namespacesInGraph.map((ns) => (
                <option key={ns} value={ns}>
                  ns: {ns}
                </option>
              ))}
            </select>
          )}
          <select
            className="select"
            aria-label="Filter graph by resource kind"
            value={kindFilter}
            onChange={(e) => setKindFilter(e.target.value)}
          >
            <option value="all">All kinds</option>
            {kinds.map((k) => (
              <option key={k} value={k}>
                {k}
              </option>
            ))}
          </select>
          <label style={{ display: 'inline-flex', alignItems: 'center', gap: 5, fontSize: '0.78rem' }}>
            <input
              type="checkbox"
              checked={connectedOnly}
              onChange={(e) => setConnectedOnly(e.target.checked)}
            />
            Connected only
          </label>
          <button type="button" className="btn" onClick={() => void load()} disabled={!context}>
            <RefreshCw size={14} aria-hidden="true" />
            Refresh
          </button>
        </div>
      </div>

      {scope.kind !== 'single' && topNamespaces.length > 1 && (
        <div className="toolbar-row" style={{ gap: 6 }}>
          <span style={{ fontSize: '0.74rem', color: 'var(--isakoso-ink-muted)', fontWeight: 600 }}>Quick scope:</span>
          <button
            type="button"
            className={nsFilter === 'all' ? 'btn btn-primary' : 'btn'}
            style={{ minHeight: 26, padding: '2px 9px', fontSize: '0.75rem' }}
            onClick={() => setNsFilter('all')}
          >
            All
          </button>
          {topNamespaces.map(({ ns, count }) => (
            <button
              key={ns}
              type="button"
              className={nsFilter === ns ? 'btn btn-primary mono' : 'btn mono'}
              style={{ minHeight: 26, padding: '2px 9px', fontSize: '0.75rem' }}
              onClick={() => setNsFilter(ns)}
            >
              {ns} ({count})
            </button>
          ))}
        </div>
      )}

      <div className="toolbar-row" style={{ fontSize: '0.75rem', justifyContent: 'space-between' }}>
        <div className="toolbar-row" style={{ gap: 12 }}>
          {Object.entries(EDGE_LABELS).map(([k, v]) => (
            <span key={k} style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}>
              <span style={{ width: 12, height: 3, background: v.color, display: 'inline-block' }} />
              {v.label}
            </span>
          ))}
        </div>
        {truncated && (
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span style={{ color: 'var(--isakoso-ink-muted)' }}>
              Showing top {OVERVIEW_NODE_LIMIT} connected/unhealthy nodes out of {totalMatchingNodes}. Filter by
              namespace to inspect a single service.
            </span>
            <button type="button" className="btn btn-quiet" onClick={() => setShowAllNodes(true)}>
              Show all {totalMatchingNodes}
            </button>
          </div>
        )}
      </div>

      <RequestStateBanner
        state={state}
        resourceLabel="Dependency Map"
        scopeText={scopeLabel(scope)}
        error={error}
        onRetry={() => void load()}
      />

      {allowsNumericCount(state) && graph && (
        <div style={{ display: 'grid', gridTemplateColumns: selectedNode ? '1fr 340px' : '1fr', gap: 12, flex: 1, minHeight: 0 }}>
          <div
            ref={canvasRef}
            className="map-canvas-wrap"
            style={{ cursor: 'grab' }}
            onMouseDown={(e) => {
              dragRef.current = { x: e.clientX, y: e.clientY, panX: pan.x, panY: pan.y };
            }}
            onMouseMove={(e) => {
              if (!dragRef.current) return;
              setPan({
                x: dragRef.current.panX + (e.clientX - dragRef.current.x),
                y: dragRef.current.panY + (e.clientY - dragRef.current.y),
              });
            }}
            onMouseUp={() => {
              dragRef.current = null;
            }}
            onMouseLeave={() => {
              dragRef.current = null;
            }}
          >
            {/* Floating Canvas Zoom/Fit HUD */}
            <div
              className="map-hud"
              role="group"
              aria-label="Graph viewport controls"
              onMouseDown={(e) => e.stopPropagation()}
            >
              <button
                type="button"
                className="btn btn-quiet"
                style={{ minHeight: 28, padding: '3px 8px', fontSize: '0.76rem' }}
                aria-label="Fit graph to view"
                title="Fit to view"
                onClick={fitToView}
              >
                <Maximize2 size={13} aria-hidden="true" />
                Fit
              </button>
              <button
                type="button"
                className="btn btn-quiet"
                style={{ minHeight: 28, padding: '3px 7px' }}
                aria-label="Zoom out graph"
                title="Zoom out"
                onClick={() => setZoom((z) => Math.max(0.25, +(z - 0.15).toFixed(2)))}
              >
                <ZoomOut size={13} aria-hidden="true" />
              </button>
              <span className="tabular" style={{ fontSize: '0.75rem', minWidth: 38, textAlign: 'center', fontWeight: 600 }}>
                {Math.round(zoom * 100)}%
              </span>
              <button
                type="button"
                className="btn btn-quiet"
                style={{ minHeight: 28, padding: '3px 7px' }}
                aria-label="Zoom in graph"
                title="Zoom in"
                onClick={() => setZoom((z) => Math.min(2, +(z + 0.15).toFixed(2)))}
              >
                <ZoomIn size={13} aria-hidden="true" />
              </button>
            </div>
            {displayedNodes.length === 0 ? (
              <div className="empty-state" style={{ margin: 20 }}>
                <h2>No nodes match the current graph filter</h2>
                <p>
                  {connectedOnly
                    ? 'No connected resources matched your filter. Try unchecking "Connected only" or switching to All namespaces.'
                    : 'Zero resources found in this scope.'}
                </p>
                {connectedOnly && (
                  <button type="button" className="btn" onClick={() => setConnectedOnly(false)}>
                    Include isolated nodes
                  </button>
                )}
              </div>
            ) : (
              <svg width="100%" height="100%" role="img" aria-label="Typed Kubernetes dependency graph">
                <g transform={`translate(${pan.x}, ${pan.y}) scale(${zoom})`}>
                  {layout.headers.map((h) => (
                    <text
                      key={h.title}
                      x={h.x}
                      y={HEADER_Y}
                      fontSize={12}
                      fontWeight={700}
                      fill="var(--isakoso-ink-muted)"
                    >
                      {h.title} ({h.count})
                    </text>
                  ))}

                  {visibleEdges.map((edge) => {
                    const s = layout.positioned.get(edge.sourceUid);
                    const t = layout.positioned.get(edge.targetUid);
                    if (!s || !t) return null;
                    const meta = EDGE_LABELS[edge.edgeKind];
                    const highlighted =
                      selectedNode && (edge.sourceUid === selectedNode.uid || edge.targetUid === selectedNode.uid);
                    const sx = s.x <= t.x ? s.x + CARD_W : s.x;
                    const sy = s.y + CARD_H / 2;
                    const tx = s.x <= t.x ? t.x : t.x + CARD_W;
                    const ty = t.y + CARD_H / 2;
                    const mx = (sx + tx) / 2;
                    return (
                      <path
                        key={edge.id}
                        d={`M ${sx} ${sy} C ${mx} ${sy}, ${mx} ${ty}, ${tx} ${ty}`}
                        fill="none"
                        stroke={meta.color}
                        strokeWidth={highlighted ? 2.4 : 1.25}
                        strokeOpacity={selectedNode ? (highlighted ? 0.95 : 0.12) : 0.55}
                      >
                        <title>{`${edge.provenanceDetail} (${edge.provenanceField})`}</title>
                      </path>
                    );
                  })}

                  {displayedNodes.map((node) => {
                    const pos = layout.positioned.get(node.uid);
                    if (!pos) return null;
                    const isSel = selectedNode?.uid === node.uid;
                    const connectedToSel =
                      selectedNode &&
                      visibleEdges.some(
                        (e) =>
                          (e.sourceUid === selectedNode.uid && e.targetUid === node.uid) ||
                          (e.targetUid === selectedNode.uid && e.sourceUid === node.uid),
                      );
                    const dimmed = Boolean(selectedNode && !isSel && !connectedToSel);
                    const stripeColor =
                      node.health === 'healthy'
                        ? 'var(--isakoso-healthy-icon)'
                        : node.health === 'danger'
                          ? 'var(--isakoso-danger-icon)'
                          : node.health === 'warning'
                            ? 'var(--isakoso-warning-icon)'
                            : node.health === 'info'
                              ? 'var(--isakoso-info-icon)'
                              : 'var(--isakoso-stale-icon)';
                    const stroke = isSel
                      ? 'var(--isakoso-brand-accent)'
                      : node.health === 'danger'
                        ? 'var(--isakoso-danger-icon)'
                        : node.health === 'warning'
                          ? 'var(--isakoso-warning-icon)'
                          : 'var(--isakoso-border-control)';
                    return (
                      <g
                        key={node.uid}
                        transform={`translate(${pos.x}, ${pos.y})`}
                        role="button"
                        tabIndex={0}
                        opacity={dimmed ? 0.35 : 1}
                        aria-label={`${node.kind} ${node.name} (${node.statusLabel})`}
                        style={{ cursor: 'pointer' }}
                        onMouseDown={(e) => e.stopPropagation()}
                        onClick={(e) => {
                          e.stopPropagation();
                          setSelectedNode(node);
                        }}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            setSelectedNode(node);
                          }
                        }}
                      >
                        <rect
                          width={CARD_W}
                          height={CARD_H}
                          rx={8}
                          fill="var(--isakoso-bg-surface)"
                          stroke={stroke}
                          strokeWidth={isSel ? 2.2 : 1.15}
                        />
                        <rect
                          x={1}
                          y={6}
                          width={3.5}
                          height={CARD_H - 12}
                          rx={2}
                          fill={stripeColor}
                        />
                        <text x={13} y={18} fontSize={10} fontWeight={600} fill="var(--isakoso-ink-muted)">
                          {(() => {
                            const hdr = `${node.kind}${node.namespace ? ` · ${node.namespace}` : ''}`;
                            return hdr.length > 27 ? `${hdr.slice(0, 26)}…` : hdr;
                          })()}
                        </text>
                        <text x={13} y={37} fontSize={12} fontWeight={600} fill="var(--isakoso-ink-primary)">
                          {node.name.length > 22 ? `${node.name.slice(0, 21)}…` : node.name}
                        </text>
                        <title>{`${node.kind} ${node.namespace ? `${node.namespace}/` : ''}${node.name} (${node.statusLabel})`}</title>
                      </g>
                    );
                  })}
                </g>
              </svg>
            )}
          </div>

          {selectedNode && (
            <aside className="card" style={{ overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 10 }}>
              <div>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <span className="status-pill info">{selectedNode.kind}</span>
                  <HealthBadge health={selectedNode.health} label={selectedNode.statusLabel} />
                </div>
                <h2 className="mono" style={{ margin: '8px 0 2px', fontSize: '0.94rem', wordBreak: 'break-word' }}>
                  {selectedNode.name}
                </h2>
                <div style={{ fontSize: '0.76rem', color: 'var(--isakoso-ink-muted)' }}>
                  {selectedNode.namespace ?? 'Cluster-scoped'}
                </div>
                {onSelectResource && (
                  <button
                    type="button"
                    className="btn"
                    style={{ marginTop: 8 }}
                    onClick={openSelectedInInspector}
                  >
                    Inspect {selectedNode.kind}
                  </button>
                )}
              </div>

              <div>
                <h3 style={{ margin: '0 0 6px', fontSize: '0.82rem' }}>
                  {selectedNode.kind === 'Node'
                    ? `Hosted Pods / Scheduled Workloads (${selectedEdges.hostedOrDependents.length})`
                    : `Incoming / Owned Dependencies (${selectedEdges.hostedOrDependents.length})`}
                </h3>
                {selectedEdges.hostedOrDependents.length === 0 ? (
                  <p style={{ margin: 0, fontSize: '0.78rem', color: 'var(--isakoso-ink-muted)' }}>None observed.</p>
                ) : (
                  <ul style={{ margin: 0, paddingLeft: 16, fontSize: '0.78rem' }}>
                    {selectedEdges.hostedOrDependents.map((e) => (
                      <li key={e.id} style={{ marginBottom: 4 }}>
                        <span className="mono">{e.sourceLabel}</span> - {e.provenanceDetail} (
                        <code>{e.provenanceField}</code>)
                      </li>
                    ))}
                  </ul>
                )}
              </div>

              <div>
                <h3 style={{ margin: '0 0 6px', fontSize: '0.82rem' }}>
                  Outgoing References ({selectedEdges.outgoing.length})
                </h3>
                {selectedEdges.outgoing.length === 0 ? (
                  <p style={{ margin: 0, fontSize: '0.78rem', color: 'var(--isakoso-ink-muted)' }}>None observed.</p>
                ) : (
                  <ul style={{ margin: 0, paddingLeft: 16, fontSize: '0.78rem' }}>
                    {selectedEdges.outgoing.map((e) => (
                      <li key={e.id} style={{ marginBottom: 4 }}>
                        <span className="mono">{e.targetLabel}</span> - {e.provenanceDetail} (
                        <code>{e.provenanceField}</code>)
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </aside>
          )}
        </div>
      )}
    </div>
  );
}
