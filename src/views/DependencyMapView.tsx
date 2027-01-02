import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AlertTriangle, ArrowRight, BrainCircuit, List, Maximize2, Network, RefreshCw, ZoomIn, ZoomOut } from 'lucide-react';
import { getApi } from '@/api/client';
import { BlastRadiusReport, useBlastRadius } from '@/components/BlastRadiusSection';
import { HealthBadge } from '@/components/StatusBadge';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import { UnreadBanner } from '@/components/UnreadBanner';
import type {
  AiAvailability,
  ContextInfo,
  DependencyGraph,
  EdgeKind,
  ErrorDetail,
  Generation,
  GraphNode,
  NamespaceScope,
  RequestState,
  ResourceRef,
  SimulatedChange,
} from '@/types/ipc';
import { allowsNumericCount, scopeLabel } from '@/types/ipc';

interface DependencyMapViewProps {
  context: ContextInfo | null;
  generation: Generation;
  scope: NamespaceScope;
  aiAvailability?: AiAvailability;
  onSelectResource?: (ref: ResourceRef) => void;
  onAnalyzeBlastRadius?: (ref: ResourceRef) => void;
  onFreshness?: (
    contextId: string,
    state: RequestState,
    lastContactAt: string | null,
    error?: ErrorDetail | null,
  ) => void;
}

const EDGE_LABELS: Record<EdgeKind, { label: string; color: string }> = {
  ownerRef: { label: 'Ownership (ownerRef)', color: 'var(--wackops-map-edge-owner)' },
  scheduledOn: { label: 'Hosted on Node (spec.nodeName)', color: 'var(--wackops-map-edge-node)' },
  serviceSelector: { label: 'Service Selector → Pod', color: 'var(--wackops-map-edge-svc)' },
  ingressBackend: { label: 'Ingress → Service', color: 'var(--wackops-map-edge-ing)' },
  configRef: { label: 'Config / Secret / PVC Ref', color: 'var(--wackops-map-edge-cfg)' },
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

const CARD_W = 212;
const CARD_H = 54;
const SUBCOL_GAP = 30;
const COL_GAP = 84;
const ROW_GAP = 22;
const HEADER_Y = 26;
const TOP_BUS_OFFSET = 40;
const CARDS_TOP_Y = 82;
const PAD_X = 32;
const PAD_BOTTOM = 78;
const OVERVIEW_NODE_LIMIT = 64;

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

/** Smart middle truncation that preserves distinguishing suffix (e.g. Pod hash or CronJob run ID). */
function compactCardName(name: string, maxLen = 25): string {
  if (name.length <= maxLen) return name;
  const keepEnd = 8;
  const keepStart = maxLen - keepEnd - 1;
  return `${name.slice(0, keepStart)}…${name.slice(-keepEnd)}`;
}

const SIMULATIONS: Array<{ change: SimulatedChange; label: string; kinds?: string[] }> = [
  { change: 'delete', label: 'Delete' },
  { change: 'restart', label: 'Restart', kinds: ['Deployment', 'StatefulSet', 'DaemonSet'] },
  { change: 'scaleToZero', label: 'Scale to 0', kinds: ['Deployment', 'StatefulSet'] },
];

interface PositionedNode {
  node: GraphNode;
  groupIdx: number;
  subCol: number;
  subColCount: number;
  row: number;
  x: number;
  y: number;
}

/** Build an SVG orthogonal path with clean rounded corners from a sequence of (x, y) waypoints. */
function buildRoundedOrthogonalPath(pts: Array<[number, number]>, radius = 7): string {
  if (pts.length < 2) return '';
  // Collapse consecutive duplicates and collinear midpoints
  const clean: Array<[number, number]> = [pts[0]!];
  for (let i = 1; i < pts.length; i += 1) {
    const prev = clean[clean.length - 1]!;
    const cur = pts[i]!;
    if (Math.abs(cur[0] - prev[0]) < 0.5 && Math.abs(cur[1] - prev[1]) < 0.5) continue;
    clean.push(cur);
  }
  const simplified: Array<[number, number]> = [clean[0]!];
  for (let i = 1; i < clean.length - 1; i += 1) {
    const a = simplified[simplified.length - 1]!;
    const b = clean[i]!;
    const c = clean[i + 1]!;
    const sameX = Math.abs(a[0] - b[0]) < 0.5 && Math.abs(b[0] - c[0]) < 0.5;
    const sameY = Math.abs(a[1] - b[1]) < 0.5 && Math.abs(b[1] - c[1]) < 0.5;
    if (!sameX && !sameY) simplified.push(b);
  }
  if (clean.length > 1) {
    const lastClean = clean[clean.length - 1]!;
    const prevSimp = simplified[simplified.length - 1]!;
    if (Math.hypot(lastClean[0] - prevSimp[0], lastClean[1] - prevSimp[1]) >= 0.5) {
      simplified.push(lastClean);
    }
  }
  if (simplified.length < 2) return '';
  if (simplified.length === 2) {
    const [p0, p1] = simplified;
    return `M ${p0![0].toFixed(1)} ${p0![1].toFixed(1)} L ${p1![0].toFixed(1)} ${p1![1].toFixed(1)}`;
  }

  let d = `M ${simplified[0]![0].toFixed(1)} ${simplified[0]![1].toFixed(1)}`;
  for (let i = 1; i < simplified.length - 1; i += 1) {
    const prev = simplified[i - 1]!;
    const curr = simplified[i]!;
    const next = simplified[i + 1]!;
    const dx1 = curr[0] - prev[0];
    const dy1 = curr[1] - prev[1];
    const len1 = Math.hypot(dx1, dy1);
    const dx2 = next[0] - curr[0];
    const dy2 = next[1] - curr[1];
    const len2 = Math.hypot(dx2, dy2);
    if (len1 < 0.5 || len2 < 0.5) {
      d += ` L ${curr[0].toFixed(1)} ${curr[1].toFixed(1)}`;
      continue;
    }
    const r = Math.min(radius, len1 / 2, len2 / 2);
    const pInX = curr[0] - (dx1 / len1) * r;
    const pInY = curr[1] - (dy1 / len1) * r;
    const pOutX = curr[0] + (dx2 / len2) * r;
    const pOutY = curr[1] + (dy2 / len2) * r;
    d += ` L ${pInX.toFixed(1)} ${pInY.toFixed(1)} Q ${curr[0].toFixed(1)} ${curr[1].toFixed(1)} ${pOutX.toFixed(1)} ${pOutY.toFixed(1)}`;
  }
  const last = simplified[simplified.length - 1]!;
  d += ` L ${last[0].toFixed(1)} ${last[1].toFixed(1)}`;
  return d;
}

export function DependencyMapView({
  context,
  generation,
  scope,
  aiAvailability = 'unconfigured',
  onSelectResource,
  onAnalyzeBlastRadius,
  onFreshness,
}: DependencyMapViewProps) {
  const aiReady = aiAvailability === 'ready';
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
  const [viewMode, setViewMode] = useState<'graph' | 'list'>('graph');
  const [selectedNode, setSelectedNode] = useState<GraphNode | null>(null);
  const [simulated, setSimulated] = useState<{
    contextId: string;
    node: GraphNode;
    change: SimulatedChange;
  } | null>(null);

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
        setConnectedOnly(res.data.nodes.length > 35);
        setShowAllNodes(false);
        // P0-3: On dense multi-namespace clusters (> 50 nodes), focus initial view on the most
        // relevant namespace so the graph opens legible at ~80-100% zoom instead of 35% micro-text.
        if (scope.kind !== 'single' && res.data.nodes.length > 50) {
          const nsStats = new Map<string, { count: number; unhealthy: number }>();
          for (const n of res.data.nodes) {
            if (!n.namespace) continue;
            const entry = nsStats.get(n.namespace) ?? { count: 0, unhealthy: 0 };
            entry.count += 1;
            if (n.health === 'danger' || n.health === 'warning') entry.unhealthy += 1;
            nsStats.set(n.namespace, entry);
          }
          // Prefer a manageable namespace (6..45 nodes) with workloads/incidents, else smallest dense app ns
          const candidates = Array.from(nsStats.entries())
            .filter(([ns]) => ns !== 'kube-system')
            .sort((a, b) => {
              const aManageable = a[1].count >= 5 && a[1].count <= 45 ? 0 : 1;
              const bManageable = b[1].count >= 5 && b[1].count <= 45 ? 0 : 1;
              return (
                aManageable - bManageable ||
                b[1].unhealthy - a[1].unhealthy ||
                b[1].count - a[1].count
              );
            });
          if (candidates[0]) {
            setNsFilter(candidates[0][0]);
          }
        }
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

  const namespacesWithCounts = useMemo(() => {
    if (!graph) return [];
    const counts = new Map<string, number>();
    for (const n of graph.nodes) {
      if (n.namespace) counts.set(n.namespace, (counts.get(n.namespace) ?? 0) + 1);
    }
    return Array.from(counts.entries())
      .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
      .map(([ns, count]) => ({ ns, count }));
  }, [graph]);

  const quickNamespaces = useMemo(() => {
    const top = namespacesWithCounts.slice(0, 5);
    if (nsFilter !== 'all' && !top.some((t) => t.ns === nsFilter)) {
      const found = namespacesWithCounts.find((t) => t.ns === nsFilter);
      if (found) return [found, ...top.slice(0, 4)];
    }
    return top;
  }, [namespacesWithCounts, nsFilter]);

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

    let filtered = graph.nodes.filter((n) => {
      if (kindFilter !== 'all' && n.kind !== kindFilter) return false;
      if (nsFilter !== 'all') {
        if (n.namespace !== nsFilter && n.kind !== 'Node') return false;
      }
      if (connectedOnly && (degreeByUid.get(n.uid) ?? 0) === 0) return false;
      if (q) {
        const hay = `${n.kind} ${n.name} ${n.namespace ?? ''} ${n.statusLabel}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });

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

  // Packed column layout with exact outer bounding box (zero clipped rightmost columns)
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
    const columnBounds = new Map<number, { left: number; right: number }>();

    let curX = PAD_X;
    let maxRight = PAD_X + CARD_W;
    let maxBottom = 120;

    for (const gi of sortedGroupIndices) {
      const groupNodes = grouped.get(gi)!;
      groupNodes.sort((a, b) => {
        const nsCmp = (a.namespace ?? '').localeCompare(b.namespace ?? '');
        return nsCmp !== 0 ? nsCmp : a.name.localeCompare(b.name);
      });

      const title = COLUMN_GROUPS[gi]?.title ?? 'Other';
      const maxRowsPerSubCol = Math.max(8, Math.min(12, Math.ceil(Math.sqrt(groupNodes.length * 1.5))));
      const subCols = Math.ceil(groupNodes.length / maxRowsPerSubCol);

      const colLeft = curX;
      headers.push({ title, count: groupNodes.length, x: curX });

      groupNodes.forEach((node, idx) => {
        const sc = Math.floor(idx / maxRowsPerSubCol);
        const row = idx % maxRowsPerSubCol;
        const x = curX + sc * (CARD_W + SUBCOL_GAP);
        const y = CARDS_TOP_Y + row * (CARD_H + ROW_GAP);
        positioned.set(node.uid, { node, groupIdx: gi, subCol: sc, subColCount: subCols, row, x, y });
        maxRight = Math.max(maxRight, x + CARD_W);
        maxBottom = Math.max(maxBottom, y + CARD_H);
      });

      const colRight = curX + subCols * CARD_W + Math.max(0, subCols - 1) * SUBCOL_GAP;
      columnBounds.set(gi, { left: colLeft, right: colRight });
      curX = colRight + COL_GAP;
    }

    return {
      positioned,
      headers,
      columnBounds,
      maxBottom,
      width: maxRight + PAD_X,
      height: maxBottom + PAD_BOTTOM,
    };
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
    const viewW = Math.max(320, el.clientWidth - 28);
    const viewH = Math.max(220, el.clientHeight - 28);
    const scaleX = viewW / layout.width;
    const scaleY = viewH / layout.height;
    // Floor to 2 decimals BEFORE computing centered offsets so Fit never overflows right/bottom edge
    const rawFit = Math.max(0.1, Math.min(1.08, Math.min(scaleX, scaleY)));
    const fitZoom = Math.max(0.1, Math.floor(rawFit * 100) / 100);
    const scaledW = layout.width * fitZoom;
    const scaledH = layout.height * fitZoom;
    const offsetX = Math.max(12, Math.floor((el.clientWidth - scaledW) / 2));
    const offsetY = Math.max(12, Math.floor((el.clientHeight - scaledH) / 2));
    setZoom(fitZoom);
    setPan({ x: offsetX, y: offsetY });
  }, [layout]);

  useEffect(() => {
    if (allowsNumericCount(state) && layout.positioned.size > 0 && viewMode === 'graph') {
      const id = window.requestAnimationFrame(() => fitToView());
      return () => window.cancelAnimationFrame(id);
    }
    return undefined;
  }, [state, layout, viewMode, fitToView]);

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
  }, [state, graph, viewMode]);

  const contextId = context?.id;
  const buildNodeResourceRef = useCallback(
    (node: GraphNode): ResourceRef | null =>
      contextId === undefined
        ? null
        : {
            contextId,
            apiVersion: node.apiVersion || guessApiVersion(node.kind),
            kind: node.kind,
            plural: node.plural || guessPlural(node.kind),
            namespace: node.namespace,
            name: node.name,
            uid: node.uid,
            resourceVersion: null,
          },
    [contextId],
  );

  // It ends when another node is selected, or the map is read again
  if (simulated && (simulated.node !== selectedNode || simulated.contextId !== contextId)) setSimulated(null);
  const change = simulated?.change ?? null;
  const simulate = useCallback(async () => {
    const ref = selectedNode && buildNodeResourceRef(selectedNode);
    return ref && change ? getApi().simulateChange(ref, change) : null;
  }, [selectedNode, change, buildNodeResourceRef]);
  const radius = useBlastRadius(change && selectedNode ? `${contextId}|${selectedNode.uid}|${change}` : null, simulate);
  const affected = useMemo(() => {
    const found = change && radius?.status === 'ready' ? radius.radius : null;
    return found && new Map(found.affected.map((a) => [a.resource.uid, a]));
  }, [change, radius]);
  const isPartOfChange = (uid: string) => selectedNode?.uid === uid || Boolean(affected?.has(uid));
  const markedCount = affected ? displayedNodes.filter((n) => affected.has(n.uid)).length : 0;

  const openNodeInInspector = (node: GraphNode) => {
    const ref = buildNodeResourceRef(node);
    if (ref && onSelectResource) {
      onSelectResource(ref);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 10, flex: 1, minHeight: 0 }}>
      <div className="view-header">
        <div>
          <h1 className="view-title">
            Dependency Map{' '}
            <span className="tabular" style={{ color: 'var(--wackops-ink-muted)', fontWeight: 500 }}>
              (
              {allowsNumericCount(state) && graph
                ? `${displayedNodes.length}${truncated ? ` of ${totalMatchingNodes}` : ''} nodes · ${visibleEdges.length} typed edges`
                : '--'}
              )
            </span>
          </h1>
          <p className="view-scope-subtitle">
            Verified Kubernetes relationships with explicit provenance in{' '}
            <strong>{nsFilter !== 'all' ? `ns: ${nsFilter}` : scopeLabel(scope)}</strong>.
          </p>
        </div>
        <div className="toolbar-row">
          <input
            type="search"
            className="input"
            style={{ width: 170 }}
            aria-label="Filter graph nodes"
            placeholder="Search node..."
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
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
          <div className="segmented-group" role="group" aria-label="Dependency Map presentation">
            <button
              type="button"
              className="segmented-btn"
              aria-pressed={viewMode === 'graph'}
              onClick={() => setViewMode('graph')}
            >
              <Network size={13} aria-hidden="true" />
              <span>Graph</span>
            </button>
            <button
              type="button"
              className="segmented-btn"
              aria-pressed={viewMode === 'list'}
              onClick={() => setViewMode('list')}
            >
              <List size={13} aria-hidden="true" />
              <span>Node List</span>
            </button>
          </div>
          <button type="button" className="btn" onClick={() => void load()} disabled={!context}>
            <RefreshCw size={14} aria-hidden="true" />
            Refresh
          </button>
        </div>
      </div>

      {/* Single consolidated local namespace quick-scope bar (no redundant 3rd selector) */}
      {scope.kind !== 'single' && namespacesWithCounts.length > 1 && (
        <div className="toolbar-row" style={{ gap: 6 }}>
          <span style={{ fontSize: '0.74rem', color: 'var(--wackops-ink-muted)', fontWeight: 600 }}>
            Focus namespace:
          </span>
          <button
            type="button"
            className={nsFilter === 'all' ? 'btn btn-primary mono' : 'btn mono'}
            style={{ minHeight: 26, padding: '2px 9px', fontSize: '0.75rem' }}
            aria-pressed={nsFilter === 'all'}
            onClick={() => setNsFilter('all')}
          >
            All ({graph?.nodes.length ?? 0})
          </button>
          {quickNamespaces.map(({ ns, count }) => (
            <button
              key={ns}
              type="button"
              className={nsFilter === ns ? 'btn btn-primary mono' : 'btn mono'}
              style={{ minHeight: 26, padding: '2px 9px', fontSize: '0.75rem' }}
              aria-pressed={nsFilter === ns}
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
              <span style={{ width: 12, height: 3, background: v.color, display: 'inline-block', borderRadius: 2 }} />
              {v.label}
            </span>
          ))}
        </div>
        {truncated && (
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span style={{ color: 'var(--wackops-ink-muted)' }}>
              Showing top {OVERVIEW_NODE_LIMIT} connected/unhealthy nodes out of {totalMatchingNodes}.
            </span>
            <button
              type="button"
              className="btn"
              style={{ minHeight: 26, padding: '2px 9px', fontSize: '0.75rem' }}
              onClick={() => setShowAllNodes(true)}
            >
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
        <UnreadBanner unread={graph.unread}>
          Objects and connections may be missing or out of date.
        </UnreadBanner>
      )}

      {allowsNumericCount(state) && graph && (
        <div style={{ display: 'grid', gridTemplateColumns: selectedNode ? '1fr 330px' : '1fr', gap: 12, flex: 1, minHeight: 0 }}>
          {viewMode === 'list' ? (
            <div className="card" style={{ overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 6 }}>
              <h2 style={{ margin: '0 0 4px', fontSize: '0.9rem' }}>
                Accessible Node Directory ({displayedNodes.length})
              </h2>
              {displayedNodes.length === 0 ? (
                <p style={{ margin: 0, color: 'var(--wackops-ink-muted)', fontSize: '0.82rem' }}>
                  No nodes match the current filter.
                </p>
              ) : (
                displayedNodes.map((node) => {
                  const deg = degreeByUid.get(node.uid) ?? 0;
                  const isSel = selectedNode?.uid === node.uid;
                  const effect = affected?.get(node.uid);
                  return (
                    <button
                      key={node.uid}
                      type="button"
                      className="incident-row"
                      style={isSel ? { borderColor: 'var(--wackops-brand-accent)', background: 'var(--wackops-bg-selected)' } : undefined}
                      onClick={() => setSelectedNode(node)}
                    >
                      <div className="incident-row-main">
                        <div className="incident-row-title">
                          <span className="status-pill info" style={{ fontSize: '0.7rem' }}>{node.kind}</span>
                          <span className="mono">{node.name}</span>
                          {node.namespace && (
                            <span className="status-pill stale mono" style={{ fontSize: '0.68rem' }}>{node.namespace}</span>
                          )}
                        </div>
                        <div className="incident-row-summary">
                          {node.statusLabel} · {deg} {deg === 1 ? 'edge' : 'edges'}
                        </div>
                        {effect && (
                          <div className={`map-effect${effect.isLoss ? ' loss' : ''}`}>
                            {effect.isLoss ? (
                              <AlertTriangle size={13} role="img" aria-label="Loss" />
                            ) : (
                              <ArrowRight size={13} aria-hidden="true" />
                            )}
                            In the simulation: {effect.effect}
                          </div>
                        )}
                      </div>
                      <HealthBadge health={node.health} label={node.statusLabel} />
                    </button>
                  );
                })
              )}
            </div>
          ) : (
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
                      : graph.nodes.length > 0
                        ? 'Try another search, kind or namespace.'
                        : graph.unread.length > 0
                          ? 'WackOps found no resources in this scope, but it could not read everything.'
                          : 'Zero resources found in this scope.'}
                  </p>
                  {connectedOnly && (
                    <button type="button" className="btn" onClick={() => setConnectedOnly(false)}>
                      Include isolated nodes
                    </button>
                  )}
                </div>
              ) : (
                <svg
                  width="100%"
                  height="100%"
                  role="group"
                  aria-label={`Kubernetes dependency graph with ${displayedNodes.length} nodes and ${visibleEdges.length} edges`}
                >
                  <g transform={`translate(${pan.x}, ${pan.y}) scale(${zoom})`}>
                    {layout.headers.map((h) => (
                      <text
                        key={h.title}
                        x={h.x}
                        y={HEADER_Y}
                        fontSize={12}
                        fontWeight={700}
                        fill="var(--wackops-ink-muted)"
                      >
                        {h.title} ({h.count})
                      </text>
                    ))}

                    {visibleEdges.map((edge, edgeIdx) => {
                      const s = layout.positioned.get(edge.sourceUid);
                      const t = layout.positioned.get(edge.targetUid);
                      if (!s || !t) return null;
                      const meta = EDGE_LABELS[edge.edgeKind];
                      const highlighted = affected
                        ? isPartOfChange(edge.sourceUid) && isPartOfChange(edge.targetUid)
                        : selectedNode && (edge.sourceUid === selectedNode.uid || edge.targetUid === selectedNode.uid);
                      const goingRight = s.x <= t.x;
                      const sx = goingRight ? s.x + CARD_W : s.x;
                      const sy = s.y + CARD_H / 2;
                      const tx = goingRight ? t.x : t.x + CARD_W;
                      const ty = t.y + CARD_H / 2;

                      const sBounds = layout.columnBounds.get(s.groupIdx);
                      const tBounds = layout.columnBounds.get(t.groupIdx);

                      // Detect whether any other column tier sits between s.groupIdx and t.groupIdx
                      const minG = Math.min(s.groupIdx, t.groupIdx);
                      const maxG = Math.max(s.groupIdx, t.groupIdx);
                      let hasInterveningTier = false;
                      for (const gKey of layout.columnBounds.keys()) {
                        if (gKey > minG && gKey < maxG) {
                          hasInterveningTier = true;
                          break;
                        }
                      }

                      const leavesInnerSubCol = goingRight
                        ? s.subCol < s.subColCount - 1
                        : s.subCol > 0;
                      const entersInnerSubCol = goingRight
                        ? t.subCol > 0
                        : t.subCol < t.subColCount - 1;
                      const sameTier = s.groupIdx === t.groupIdx;

                      let d: string;
                      if (sameTier && Math.abs(t.subCol - s.subCol) === 1) {
                        // Adjacent sub-columns in the same tier: cross the empty 30px gutter directly
                        const gx = (sx + tx) / 2;
                        d = `M ${sx} ${sy} C ${gx} ${sy}, ${gx} ${ty}, ${tx} ${ty}`;
                      } else if (!sameTier && !hasInterveningTier && !leavesInnerSubCol && !entersInnerSubCol && sBounds && tBounds) {
                        // Direct outer-to-outer connection across an empty inter-tier gutter: smooth S-curve
                        const gutterCenter = goingRight
                          ? (sBounds.right + tBounds.left) / 2
                          : (tBounds.right + sBounds.left) / 2;
                        const laneJitter = ((edgeIdx % 7) - 3) * 4;
                        const gx = gutterCenter + laneJitter;
                        d = `M ${sx} ${sy} C ${gx} ${sy}, ${gx} ${ty}, ${tx} ${ty}`;
                      } else {
                        // Orthogonal gutter-routed path: exits into the empty vertical sub-column/tier
                        // gutter, travels horizontally along an unobstructed row-gap or top/bottom
                        // highway corridor, then enters the target's adjacent vertical gutter.
                        // Guarantees zero edges pass behind unrelated card bodies.
                        const vOffsetS = 11 + (edgeIdx % 4) * 3;
                        const vOffsetT = 11 + ((edgeIdx + 2) % 4) * 3;
                        const x1 = goingRight ? sx + vOffsetS : sx - vOffsetS;
                        const x2 = goingRight ? tx - vOffsetT : tx + vOffsetT;

                        let busY: number;
                        if (hasInterveningTier) {
                          // Tier-skipping edges route through dedicated top/bottom open highways
                          const laneSlot = edgeIdx % 5;
                          if (edge.edgeKind === 'scheduledOn') {
                            busY = layout.maxBottom + 16 + laneSlot * 7;
                          } else if (edge.edgeKind === 'serviceSelector' || edge.edgeKind === 'ingressBackend') {
                            busY = TOP_BUS_OFFSET + laneSlot * 4;
                          } else {
                            // Row-gap highway directly above the target row (100% clear across all columns)
                            busY = t.y - ROW_GAP / 2 + ((edgeIdx % 3) - 1) * 4;
                          }
                        } else {
                          // Inner sub-column or same-tier connection: route via the empty horizontal
                          // row-gap channel directly above (or below) the target card.
                          const gapLane = ((edgeIdx % 3) - 1) * 4;
                          busY =
                            sy <= ty
                              ? t.y - ROW_GAP / 2 + gapLane
                              : t.y + CARD_H + ROW_GAP / 2 + gapLane;
                        }

                        d = buildRoundedOrthogonalPath(
                          [
                            [sx, sy],
                            [x1, sy],
                            [x1, busY],
                            [x2, busY],
                            [x2, ty],
                            [tx, ty],
                          ],
                          7,
                        );
                      }

                      const cleanTitle = `${edge.provenanceDetail} (${edge.provenanceField})`.replace(/->/g, '→');
                      return (
                        <path
                          key={edge.id}
                          d={d}
                          fill="none"
                          stroke={meta.color}
                          strokeWidth={highlighted ? 2.6 : 1.5}
                          strokeOpacity={selectedNode ? (highlighted ? 0.96 : 0.16) : 0.8}
                        >
                          <title>{cleanTitle}</title>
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
                      const effect = affected?.get(node.uid);
                      const dimmed = Boolean(selectedNode && !isSel && !(affected ? effect : connectedToSel));
                      const stripeColor =
                        node.health === 'healthy'
                          ? 'var(--wackops-healthy-icon)'
                          : node.health === 'danger'
                            ? 'var(--wackops-danger-icon)'
                            : node.health === 'warning'
                              ? 'var(--wackops-warning-icon)'
                              : node.health === 'info'
                                ? 'var(--wackops-info-icon)'
                                : 'var(--wackops-stale-icon)';
                      const EffectIcon = effect?.isLoss ? AlertTriangle : ArrowRight;
                      const effectColor = effect?.isLoss ? 'var(--wackops-warning-icon)' : 'var(--wackops-info-icon)';
                      const stroke = isSel
                        ? 'var(--wackops-brand-accent)'
                        : effect
                          ? effectColor
                          : node.health === 'danger'
                          ? 'var(--wackops-danger-icon)'
                          : node.health === 'warning'
                            ? 'var(--wackops-warning-icon)'
                            : 'var(--wackops-border-control)';
                      return (
                        <g
                          key={node.uid}
                          transform={`translate(${pos.x}, ${pos.y})`}
                          role="button"
                          tabIndex={0}
                          opacity={dimmed ? 0.35 : 1}
                          aria-label={`${node.kind} ${node.name}${node.namespace ? ` in ${node.namespace}` : ''}, ${node.statusLabel}${effect ? `. In the simulation: ${effect.effect}` : ''}`}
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
                            fill="var(--wackops-bg-surface)"
                            stroke={stroke}
                            strokeWidth={isSel || effect ? 2.2 : 1.15}
                          />
                          <rect
                            x={1}
                            y={6}
                            width={3.5}
                            height={CARD_H - 12}
                            rx={2}
                            fill={stripeColor}
                          />
                          <text x={13} y={19} fontSize={10} fontWeight={600} fill="var(--wackops-ink-muted)">
                            {(() => {
                              const hdr = `${node.kind}${node.namespace ? ` · ${node.namespace}` : ''}`;
                              return hdr.length > 28 ? `${hdr.slice(0, 27)}…` : hdr;
                            })()}
                          </text>
                          <text x={13} y={38} fontSize={12} fontWeight={600} fill="var(--wackops-ink-primary)">
                            {compactCardName(node.name, 25)}
                          </text>
                          {effect && <EffectIcon x={CARD_W - 23} y={7} size={15} color={effectColor} aria-hidden="true" />}
                          <title>{`${node.kind} ${node.namespace ? `${node.namespace}/` : ''}${node.name} (${node.statusLabel})${effect ? `. In the simulation: ${effect.effect}` : ''}`}</title>
                        </g>
                      );
                    })}
                  </g>
                </svg>
              )}
            </div>
          )}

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
                <div style={{ fontSize: '0.76rem', color: 'var(--wackops-ink-muted)' }}>
                  {selectedNode.namespace ?? 'Cluster-scoped'}
                </div>
                <div className="toolbar-row" style={{ marginTop: 8 }}>
                  {onSelectResource && (
                    <button
                      type="button"
                      className="btn"
                      onClick={() => openNodeInInspector(selectedNode)}
                    >
                      Inspect {selectedNode.kind}
                    </button>
                  )}
                  {aiReady &&
                    onAnalyzeBlastRadius &&
                    (selectedNode.health === 'danger' || selectedNode.health === 'warning') && (
                      <button
                        type="button"
                        className="btn btn-ai"
                        onClick={() => {
                          const ref = buildNodeResourceRef(selectedNode);
                          if (ref) onAnalyzeBlastRadius(ref);
                        }}
                      >
                        <BrainCircuit size={13} aria-hidden="true" />
                        Analyze Blast Radius
                      </button>
                    )}
                </div>
              </div>

              <section className="blast-radius" aria-labelledby="map-simulate-title">
                <h3 id="map-simulate-title">Simulate a change</h3>
                <div className="segmented-group" role="group" aria-labelledby="map-simulate-title">
                  {SIMULATIONS.filter(({ kinds: only }) => !only || only.includes(selectedNode.kind)).map((option) => (
                    <button
                      key={option.change}
                      type="button"
                      className="segmented-btn"
                      aria-pressed={change === option.change}
                      onClick={() =>
                        setSimulated(
                          change === option.change || contextId === undefined
                            ? null
                            : { contextId, node: selectedNode, change: option.change },
                        )
                      }
                    >
                      {option.label}
                    </button>
                  ))}
                </div>
                {change === null ? (
                  <p className="blast-radius-note">Shows what it would affect. Nothing changes in the cluster.</p>
                ) : (
                  <BlastRadiusReport state={radius} onSelect={onSelectResource} />
                )}
                {affected && affected.size > 0 && (
                  <p className="blast-radius-note">
                    Marked on the map: {markedCount} of {affected.size} affected objects.
                    {markedCount < affected.size && ' The others are hidden by a filter, or this map does not contain them.'}
                  </p>
                )}
              </section>

              <div>
                <h3 style={{ margin: '0 0 6px', fontSize: '0.82rem' }}>
                  {selectedNode.kind === 'Node'
                    ? `Hosted Pods / Scheduled Workloads (${selectedEdges.hostedOrDependents.length})`
                    : `Incoming / Owned Dependencies (${selectedEdges.hostedOrDependents.length})`}
                </h3>
                {selectedEdges.hostedOrDependents.length === 0 ? (
                  <p style={{ margin: 0, fontSize: '0.78rem', color: 'var(--wackops-ink-muted)' }}>None observed.</p>
                ) : (
                  <ul style={{ margin: 0, paddingLeft: 16, fontSize: '0.78rem' }}>
                    {selectedEdges.hostedOrDependents.map((e) => (
                      <li key={e.id} style={{ marginBottom: 4 }}>
                        <span className="mono">{e.sourceLabel}</span> - {e.provenanceDetail} (
                        <code>{e.provenanceField.replace(/->/g, '→')}</code>)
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
                  <p style={{ margin: 0, fontSize: '0.78rem', color: 'var(--wackops-ink-muted)' }}>None observed.</p>
                ) : (
                  <ul style={{ margin: 0, paddingLeft: 16, fontSize: '0.78rem' }}>
                    {selectedEdges.outgoing.map((e) => (
                      <li key={e.id} style={{ marginBottom: 4 }}>
                        <span className="mono">{e.targetLabel}</span> - {e.provenanceDetail} (
                        <code>{e.provenanceField.replace(/->/g, '→')}</code>)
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
