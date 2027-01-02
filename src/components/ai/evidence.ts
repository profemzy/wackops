import { getApi } from '@/api/client';
import type {
  AiAttachmentSpec,
  DependencyGraph,
  Generation,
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
import { crashLogs, evidenceFor, type AiPlaybook, type LogSource } from './playbooks';

const LOG_TAIL_LINES = 200;
const HEALTH_ORDER = ['danger', 'warning', 'unknown'];
const MAX_PODS_READ = 5;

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

/**
 * Takes the logs of the first of these Pods that `pick` wants some of. Line numbers of more Pods
 * would be mixed up.
 */
async function readFirstLogs(
  pods: ResourceRef[],
  generation: Generation,
  pick: (detail: ResourceDetail) => LogSource | undefined,
): Promise<Evidence & { pod?: ResourceRef }> {
  const details = await Promise.all(
    pods.slice(0, MAX_PODS_READ).map((pod) =>
      getApi()
        .getResourceDetail(pod, generation)
        .then(({ data, error }) => ({ pod, detail: data, error: error?.message }))
        .catch((err) => ({ pod, detail: null, error: messageOf(err) })),
    ),
  );
  const gaps: Gap[] = [];
  for (const { pod, detail, error } of details) {
    const logs = detail && pick(detail);
    if (logs) {
      const read = await readLogs(pod, logs);
      return { ...read, pod, gaps: [...gaps, ...read.gaps.map((g) => ({ ...g, what: `Pod ${pod.name}: ${g.what}` }))] };
    }
    if (!detail) gaps.push({ what: `Pod ${pod.name} could not be read, so its logs may be missing.`, detail: error });
  }
  return { gaps };
}

/** The state and the logs of the Pod of a workload that says most about it. */
async function readPodsOf(graph: DependencyGraph, target: ResourceRef, generation: Generation): Promise<Evidence[]> {
  const owners = graph.edges.filter((e) => e.edgeKind === 'ownerRef');
  const owned = follow(owners, target.uid, 'targetUid', 'sourceUid').seen;
  const pods = graph.nodes
    .filter((n) => n.kind === 'Pod' && owned.has(n.uid))
    .sort((a, b) => rank(a.health) - rank(b.health));
  if (pods.length === 0) {
    const [unread] = graph.unread;
    const what = unread ? 'Its Pods are not known, so their logs are missing.' : 'It has no Pods now, so there are no logs.';
    return [{ gaps: [{ what, detail: unread?.error.message }] }];
  }
  const refs = pods.map(({ uid, name, namespace }) => ({
    contextId: target.contextId,
    apiVersion: 'v1',
    kind: 'Pod',
    plural: 'pods',
    namespace,
    name,
    uid,
    resourceVersion: null,
  }));
  const { pod, attachment, gaps } = await readFirstLogs(refs, generation, (detail) => evidenceFor(detail).logs);
  if (!pod) return [{ gaps: [...gaps, { what: 'No logs of its Pods were found.' }] }];
  const others = pods.length - 1;
  return [
    { attachment: { kind: 'resourceSummary', target: pod }, gaps },
    { attachment: { kind: 'resourceEvents', target: pod }, gaps: [] },
    {
      attachment,
      gaps: others > 0 ? [{ what: `Only Pod ${pod.name} was looked at closely, not the ${others === 1 ? 'other one' : `${others} others`}.` }] : [],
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
        ...extraAttachments,
      ],
    },
    question: question.prompt,
    gaps: gaps.map((g) => (g.detail ? `${g.what} ${g.detail}` : g.what)),
  };
}

/** Takes the logs of the first of the most urgent Pods that is a crash. */
function readWorstCrash(findings: IncidentFinding[], generation: Generation): Promise<Evidence> {
  const incidents = findings.filter((f) => f.category === 'incident' && f.target.kind === 'Pod');
  const pods = [...new Map(incidents.map(({ target }) => [target.uid, target])).values()];
  return readFirstLogs(pods, generation, crashLogs);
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
