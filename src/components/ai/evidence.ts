import { getApi } from '@/api/client';
import type {
  AiAttachmentSpec,
  DependencyGraph,
  Generation,
  GraphNode,
  HealthStatus,
  IncidentFinding,
  IncidentReport,
  NamespaceScope,
  PrepareAiPromptRequest,
  ResourceDetail,
  ResourceRef,
  ScopedResponse,
  TypedEdge,
  UnreadSource,
} from '@/types/ipc';
import { incidentGapNote } from '@/types/ipc';
import { crashLogs, evidenceFor, wasStopped, type AiPlaybook, type LogSource } from './playbooks';

const LOG_TAIL_LINES = 200;
const ACCESS_KINDS = ['Role', 'RoleBinding', 'ServiceAccount'];
const HEALTH_ORDER = ['danger', 'warning', 'unknown'];
const MAX_PODS_READ = 5;
/** A Job tries 7 times by default, and only its Pods tell which try is the newest. */
const MAX_TRIES_READ = 10;

/** Broken things come first. */
const rank = (health: HealthStatus | '') =>
  (HEALTH_ORDER.indexOf(health) + HEALTH_ORDER.length + 1) % (HEALTH_ORDER.length + 1);

/** Everything reachable from one object along the edges, nearest first. */
function follow(edges: TypedEdge[], start: string, from: 'sourceUid' | 'targetUid', to: 'sourceUid' | 'targetUid') {
  const byFrom = new Map<string, TypedEdge[]>();
  for (const e of edges) byFrom.set(e[from], [...(byFrom.get(e[from]) ?? []), e]);
  const seen = new Set([start]);
  const found: TypedEdge[] = [];
  for (const uid of seen) {
    for (const e of byFrom.get(uid) ?? []) {
      found.push(e);
      seen.add(e[to]);
    }
  }
  return { found, seen };
}

/**
 * Puts one connection of each kind first, then a second of each, broken ones before others. The
 * AI gets a limited number, and many Pods must not hide the Service in front of them.
 */
function mixKinds(edges: TypedEdge[], rankOf: (edge: TypedEdge) => number): TypedEdge[] {
  const counts = new Map<string, number>();
  return [...edges]
    .sort((a, b) => rankOf(a) - rankOf(b))
    .map((edge) => {
      const kinds = `${edge.sourceKind}>${edge.targetKind}`;
      const turn = counts.get(kinds) ?? 0;
      counts.set(kinds, turn + 1);
      return { edge, turn };
    })
    .sort((a, b) => a.turn - b.turn)
    .map(({ edge }) => edge);
}

/**
 * What depends on an object and what it needs, directly or through others. A Deployment reaches
 * its Pods through a ReplicaSet, and users reach it through an Ingress and a Service.
 */
export function neighborhood(
  graph: DependencyGraph,
  focus: ResourceRef,
): Extract<AiAttachmentSpec, { kind: 'topologyNeighborhood' }> {
  const up = follow(graph.edges, focus.uid, 'targetUid', 'sourceUid');
  const down = follow(graph.edges, focus.uid, 'sourceUid', 'targetUid');
  const ranks = new Map(graph.nodes.map((n) => [n.uid, rank(n.health)]));
  const rankOf = (e: TypedEdge) => Math.min(ranks.get(e.sourceUid) ?? rank(''), ranks.get(e.targetUid) ?? rank(''));
  return {
    kind: 'topologyNeighborhood',
    focus,
    upstream: mixKinds(up.found, rankOf),
    downstream: mixKinds(down.found, rankOf),
    neighborSummaries: graph.nodes
      .filter((n) => n.uid !== focus.uid && (up.seen.has(n.uid) || down.seen.has(n.uid)))
      .sort((a, b) => rank(a.health) - rank(b.health))
      .map((n) => `${n.kind}/${n.name} (${n.statusLabel}, health=${n.health})`),
  };
}

/** Something the answer needs that is missing: in the app's own words for the AI, with the error for the user. */
interface Gap {
  what: string;
  detail?: string;
}
type Evidence = { attachment?: AiAttachmentSpec; gaps: Gap[] };

const messageOf = (err: unknown) =>
  typeof err === 'object' && err && 'message' in err ? String(err.message) : String(err);

async function readLogs(target: ResourceRef, { container, previous }: LogSource): Promise<Evidence> {
  const name = `The ${previous ? 'previous ' : ''}logs of container '${container}'`;
  const namespace = target.namespace ?? '';
  try {
    const lines = await getApi().fetchPodLogs(
      target.contextId,
      namespace,
      target.name,
      container,
      previous,
      true,
      LOG_TAIL_LINES,
    );
    if (lines.length === 0) return { gaps: [{ what: `${name} are empty.` }] };
    return { attachment: { kind: 'podLogs', namespace, podName: target.name, container, previous, lines }, gaps: [] };
  } catch (err) {
    return { gaps: [{ what: `${name} could not be read.`, detail: messageOf(err) }] };
  }
}

interface ConnectionNeeds {
  neighbors: boolean;
  /** The logs of its Pods. */
  podLogs: boolean;
}

async function readConnections(target: ResourceRef, generation: Generation, needs: ConnectionNeeds): Promise<Evidence[]> {
  const what = 'The connected resources could not be read.';
  try {
    const { data, error } = await getApi().getDependencyGraph(
      target.contextId,
      generation,
      target.namespace ? { kind: 'single', namespace: target.namespace } : { kind: 'allNamespaces' },
    );
    if (!data) return [{ gaps: [{ what, detail: error?.message }] }];
    return [
      ...(needs.neighbors ? [neighborsIn(data, target)] : []),
      ...(needs.podLogs ? await readPodsOf(data, target, generation) : []),
    ];
  } catch (err) {
    return [{ gaps: [{ what, detail: messageOf(err) }] }];
  }
}

function neighborsIn(data: DependencyGraph, target: ResourceRef): Evidence {
  const gaps = data.unread.map(({ resource, error: reason }) => ({
    what: `The ${resource} could not be read, so connections to them are unknown.`,
    detail: reason.message,
  }));
  if (!data.nodes.some((n) => n.uid === target.uid)) {
    return { gaps: [...gaps, { what: 'The dependency map does not include this resource.' }] };
  }
  return { attachment: neighborhood(data, target), gaps };
}

/** Reads the first of these Pods. */
function readDetails(pods: ResourceRef[], generation: Generation, limit = MAX_PODS_READ) {
  return Promise.all(
    pods.slice(0, limit).map((pod) =>
      getApi()
        .getResourceDetail(pod, generation)
        .then(({ data, error }) => ({ pod, detail: data, error: error?.message }))
        .catch((err) => ({ pod, detail: null, error: messageOf(err) })),
    ),
  );
}

const unreadPod = (pod: ResourceRef, error?: string): Gap => ({
  what: `Pod ${pod.name} could not be read, so its logs may be missing.`,
  detail: error,
});

/**
 * The Pods to read, the ones that say most about their workload first. One healthy Pod is always
 * among them, because many broken ones may have no logs.
 */
function podsToRead(graph: DependencyGraph, target: ResourceRef): { pods: ResourceRef[]; total: number } {
  const owners = graph.edges.filter((e) => e.edgeKind === 'ownerRef');
  const owned = follow(owners, target.uid, 'targetUid', 'sourceUid').seen;
  // Old Pods that ended stay in the list. Only for a Job they are what counts
  const over = target.kind === 'Job' ? ['Terminating'] : ['Terminating', 'Failed', 'Succeeded'];
  const order = (n: GraphNode) => rank(n.health) + (over.includes(n.statusLabel) ? HEALTH_ORDER.length + 1 : 0);
  const found = graph.nodes.filter((n) => n.kind === 'Pod' && owned.has(n.uid)).sort((a, b) => order(a) - order(b));
  const healthy = found.findIndex((n) => n.health === 'healthy');
  if (healthy >= MAX_PODS_READ) found.splice(MAX_PODS_READ - 1, 0, ...found.splice(healthy, 1));
  const pods = found.map(({ uid, name, namespace }) => ({
    contextId: target.contextId,
    apiVersion: 'v1',
    kind: 'Pod',
    plural: 'pods',
    namespace,
    name,
    uid,
    resourceVersion: null,
  }));
  return { pods, total: found.length };
}

/** The state and events of the Pod that says most about a workload, and its logs or those of the next one that has some. */
async function readPodsOf(graph: DependencyGraph, target: ResourceRef, generation: Generation): Promise<Evidence[]> {
  const { pods, total } = podsToRead(graph, target);
  if (total === 0) {
    // A Deployment reaches its Pods through ReplicaSets
    const needed = target.kind === 'Deployment' ? ['pods', 'replicasets'] : ['pods'];
    const unread = graph.unread.find((u) => needed.includes(u.resource));
    const what = unread ? 'Its Pods are not known, so their logs are missing.' : 'It has no Pods now, so there are no logs.';
    return [{ gaps: [{ what, detail: unread?.error.message }] }];
  }
  const isJob = target.kind === 'Job';
  const read = await readDetails(pods, generation, isJob ? MAX_TRIES_READ : MAX_PODS_READ);
  const gaps = read.flatMap(({ pod, detail, error }) => (detail ? [] : [unreadPod(pod, error)]));
  const details = read.flatMap(({ pod, detail }) => (detail ? [{ pod, detail }] : []));
  const order = (detail: ResourceDetail) => {
    const { health } = detail.summary;
    const stopped = isJob ? detail.summary.statusLabel === 'Terminating' : wasStopped(detail);
    // A Pod that crashed lately and works again says more than one that never did
    const ranked = crashLogs(detail) ? Math.min(rank(health), rank('healthy') - 0.5) : rank(health);
    return ranked + (stopped ? HEALTH_ORDER.length + 1 : 0);
  };
  const newer = (a: ResourceDetail, b: ResourceDetail) =>
    Date.parse(b.summary.createdAt ?? '') - Date.parse(a.summary.createdAt ?? '') || 0;
  details.sort((a, b) => order(a.detail) - order(b.detail) || (isJob ? newer(a.detail, b.detail) : 0));
  const [worst] = details;
  if (!worst) return [{ gaps }];
  const candidates = details.map(({ pod, detail }) => ({ pod, logs: evidenceFor(detail).logs }));
  const source = candidates.find((c) => c.logs);
  const notes: Gap[] = [];
  if (!source) {
    const all = total === 1 ? 'Its Pod has no useful logs.' : 'Its Pods have no useful logs.';
    const some = `The Pods that were read (${details.length} of ${total}) have no useful logs.`;
    notes.push({ what: total > details.length ? some : all });
  } else if (source.pod !== worst.pod) {
    notes.push({ what: `Pod ${worst.pod.name} has no useful logs, so the logs are those of Pod ${source.pod.name}.` });
  }
  if (total > 1) {
    const others = total === 2 ? 'the other one' : `the ${total - 1} others`;
    notes.push({ what: `The state and events are those of Pod ${worst.pod.name}, not of ${others}.` });
  }
  const logs = source?.logs && (await readLogs(source.pod, source.logs));
  return [
    { attachment: { kind: 'resourceSummary', target: worst.pod }, gaps },
    { attachment: { kind: 'resourceEvents', target: worst.pod }, gaps: [] },
    {
      attachment: logs?.attachment,
      gaps: [...(logs?.gaps ?? []).map((g) => ({ ...g, what: `Pod ${source?.pod.name}: ${g.what}` })), ...notes],
    },
  ];
}

/** Takes a part of the evidence, or says what is missing. */
async function take<T>(what: string, read: Promise<ScopedResponse<T>>): Promise<{ data: T | null; gaps: Gap[] }> {
  try {
    const { data, error } = await read;
    return { data, gaps: data && !error ? [] : [{ what: `${what} could not be read.`, detail: error?.message }] };
  } catch (err) {
    return { data: null, gaps: [{ what: `${what} could not be read.`, detail: messageOf(err) }] };
  }
}

/** What is known about the GPUs of a Pod or Node, and about all of them if the Pod waits for one. */
async function readGpu(target: ResourceRef, generation: Generation): Promise<Evidence> {
  const { contextId } = target;
  const unreadGaps = (unread: UnreadSource[] = []) =>
    unread.map(({ resource, error }) => ({ what: `${resource} could not be read.`, detail: error.message }));
  const details = await take('The GPU details', getApi().getGpuDetails(target, generation));
  if (!details.data) return details;
  const { pod, node, unread } = details.data;
  const gaps = unreadGaps(unread);
  if (!pod && !node) {
    return { gaps: gaps.length > 0 ? gaps : [{ what: 'This resource has no GPU data any more.' }] };
  }
  if (!node) {
    const waits = pod !== null && pod.pod.gpus > 0 && unread.length === 0;
    if (!waits) return { attachment: { kind: 'gpu', pod, nodes: [], cluster: null, live: null }, gaps };
    const all = await take(
      'The GPU nodes',
      getApi().getGpuOverview(contextId, generation, { kind: 'allNamespaces' }),
    );
    const cluster = all.data && {
      totals: all.data.totals,
      waiting: all.data.podsComplete ? all.data.waiting.length : null,
    };
    return {
      attachment: { kind: 'gpu', pod, nodes: all.data?.nodes ?? [], cluster, live: null },
      gaps: [...all.gaps, ...unreadGaps(all.data?.unread)],
    };
  }
  const [whole, live] = await Promise.all([
    // The details of a Pod do not say who else uses its node
    pod ? take('The other GPU Pods on the node', getApi().getGpuDetails(node.target, generation)) : details,
    take('The live GPU data', getApi().getGpuLive(contextId, generation, node.target.name)),
  ]);
  const silent = (live.data?.nodes ?? []).flatMap(({ node: name, error }) =>
    error ? [{ what: `The live GPU data of node ${name} could not be read.`, detail: error.message }] : [],
  );
  return {
    attachment: {
      kind: 'gpu',
      pod,
      nodes: [whole.data?.node ?? node],
      cluster: null,
      live: live.gaps.length > 0 ? null : live.data,
    },
    gaps: [...gaps, ...(pod ? [...whole.gaps, ...unreadGaps(whole.data?.unread)] : []), ...live.gaps, ...silent],
  };
}

export interface ResourceQuestionSpec extends Pick<AiPlaybook, 'taskKind' | 'prompt' | 'neighbors' | 'withoutLogs'> {
  /** Read these logs, whatever the state of the Pod calls for. */
  logs?: LogSource;
}

/** A question with what was added to it, so that the next one can build on it. */
export interface AskedQuestion {
  question: ResourceQuestionSpec;
  extraAttachments: AiAttachmentSpec[];
  includeYaml: boolean;
  followsUp: boolean;
}

interface ResourceQuestion {
  target: ResourceRef;
  detail: ResourceDetail | null;
  generation: Generation;
  question: ResourceQuestionSpec;
  extraAttachments?: AiAttachmentSpec[];
  includeYaml?: boolean;
}

/**
 * Adds to a question what the state of the resource calls for, such as the logs of the run that
 * crashed. The AI and the user are told what is missing.
 */
export async function buildResourceQuestion({
  target,
  detail,
  generation,
  question,
  extraAttachments = [],
  includeYaml = true,
}: ResourceQuestion): Promise<{ request: PrepareAiPromptRequest; gaps: string[]; question: string }> {
  const known =
    detail ??
    (await getApi()
      .getResourceDetail(target, generation)
      .then((res) => res.data)
      .catch(() => null));
  const needs = known
    ? evidenceFor(known, question)
    : { logs: undefined, podLogs: false, neighbors: question.neighbors ?? false };
  const logs = question.logs ?? needs.logs;
  const has = (kind: AiAttachmentSpec['kind']) => extraAttachments.some((a) => a.kind === kind);
  const connections = {
    neighbors: needs.neighbors && !has('topologyNeighborhood'),
    podLogs: needs.podLogs && !has('podLogs'),
  };
  const all = await Promise.all([
    ...(logs && !has('podLogs') ? [readLogs(target, logs)] : []),
    ...(connections.neighbors || connections.podLogs ? [readConnections(target, generation, connections)] : []),
    ...(known?.usesGpu ? [readGpu(target, generation)] : []),
  ]);
  const read = all.flat();
  const gaps = read.flatMap((r) => r.gaps);
  return {
    request: {
      contextId: target.contextId,
      generation,
      taskKind: question.taskKind,
      userPrompt: [question.prompt, ...(gaps.length > 0 ? [`Note: ${gaps.map((g) => g.what).join(' ')}`] : [])].join(
        '\n\n',
      ),
      attachments: [
        { kind: 'resourceSummary', target },
        { kind: 'resourceEvents', target },
        ...(includeYaml && target.kind !== 'Secret' ? [{ kind: 'resourceYaml' as const, target }] : []),
        ...read.flatMap((r) => r.attachment ?? []),
        // What a role allows says little without the bindings that give it to somebody
        ...(ACCESS_KINDS.includes(target.kind) && target.namespace && !has('namespaceAccess')
          ? [{ kind: 'namespaceAccess' as const, namespace: target.namespace }]
          : []),
        ...extraAttachments,
      ],
    },
    question: question.prompt,
    gaps: gaps.map((g) => (g.detail ? `${g.what} ${g.detail}` : g.what)),
  };
}

/** Takes the logs of the first of the most urgent Pods that is a crash. */
async function readWorstCrash(findings: IncidentFinding[], generation: Generation): Promise<Evidence> {
  const incidents = findings.filter((f) => f.category === 'incident' && f.target.kind === 'Pod');
  const pods = [...new Map(incidents.map(({ target }) => [target.uid, target])).values()];
  const gaps: Gap[] = [];
  // Line numbers of more Pods would be mixed up
  for (const { pod, detail, error } of await readDetails(pods, generation)) {
    if (!detail) gaps.push(unreadPod(pod, error));
    const logs = detail && crashLogs(detail);
    if (!logs) continue;
    const read = await readLogs(pod, logs);
    return { ...read, gaps: [...gaps, ...read.gaps.map((g) => ({ ...g, what: `Pod ${pod.name}: ${g.what}` }))] };
  }
  return { gaps };
}

async function readOverview(contextId: string, generation: Generation, scope: NamespaceScope): Promise<Evidence> {
  try {
    const overview = await getApi().getHomeOverview(contextId, generation, scope);
    return { attachment: { kind: 'clusterOverview', scope, overview }, gaps: [] };
  } catch (err) {
    return { gaps: [{ what: 'The counts of nodes, Pods and workloads could not be read.', detail: messageOf(err) }] };
  }
}

interface ClusterCheck {
  contextId: string;
  generation: Generation;
  scope: NamespaceScope;
  /** Reads the findings of `scope`. */
  readReport: () => Promise<IncidentReport | null>;
  question: string;
  taskKind: 'checkCluster' | 'askQuestion';
}

/** A question about everything in scope, with the findings, the counts and the logs of the worst crash, all read now. */
export async function buildClusterCheck({ contextId, generation, scope, readReport, question, taskKind }: ClusterCheck) {
  const [report, overview] = await Promise.all([readReport(), readOverview(contextId, generation, scope)]);
  if (!report) {
    const message = 'The findings could not be read, so nothing was sent to the AI.';
    const nextStep = 'Check the connection to the cluster and retry.';
    throw Object.assign(new Error(message), { code: 'FINDINGS_UNREAD', retryable: true, nextStep });
  }
  const findings = report.findings.filter((f) => f.category !== 'hygiene');
  const crash = await readWorstCrash(findings, generation);
  const gaps = [...overview.gaps, ...crash.gaps];
  const notes = [
    ...(report.unread.length > 0 ? [incidentGapNote(report.unread.map((u) => u.resource))] : []),
    ...gaps.map((g) => g.what),
  ];
  const attachments: AiAttachmentSpec[] = [
    ...(overview.attachment ? [overview.attachment] : []),
    { kind: 'incidents', findings },
    ...(crash.attachment ? [crash.attachment] : []),
  ];
  return {
    request: { contextId, generation, taskKind, userPrompt: [question, ...notes].join(' '), attachments },
    question,
    gaps: gaps.map((g) => (g.detail ? `${g.what} ${g.detail}` : g.what)),
  };
}
