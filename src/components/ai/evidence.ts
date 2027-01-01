import { getApi } from '@/api/client';
import type {
  AiAttachmentSpec,
  DependencyGraph,
  Generation,
  PrepareAiPromptRequest,
  ResourceDetail,
  ResourceRef,
} from '@/types/ipc';
import { evidenceFor, type AiPlaybook, type LogSource } from './playbooks';

const LOG_TAIL_LINES = 200;

/** The objects that are directly connected to one, as the AI gets them. */
export function neighborhood(
  graph: DependencyGraph,
  focus: ResourceRef,
): Extract<AiAttachmentSpec, { kind: 'topologyNeighborhood' }> {
  const upstream = graph.edges.filter((e) => e.targetUid === focus.uid);
  const downstream = graph.edges.filter((e) => e.sourceUid === focus.uid);
  const connected = new Set([...upstream.map((e) => e.sourceUid), ...downstream.map((e) => e.targetUid)]);
  return {
    kind: 'topologyNeighborhood',
    focus,
    upstream,
    downstream,
    neighborSummaries: graph.nodes
      .filter((n) => connected.has(n.uid))
      .map((n) => `${n.kind}/${n.name} (${n.statusLabel}, health=${n.health})`),
  };
}

const messageOf = (err: unknown) =>
  typeof err === 'object' && err && 'message' in err ? String(err.message) : String(err);

async function readLogs(target: ResourceRef, { container, previous }: LogSource): Promise<AiAttachmentSpec | string> {
  const name = `${previous ? 'previous ' : ''}logs of container '${container}'`;
  try {
    const lines = await getApi().fetchPodLogs(
      target.contextId,
      target.namespace ?? '',
      target.name,
      container,
      previous,
      true,
      LOG_TAIL_LINES,
    );
    if (lines.length === 0) return `The ${name} are empty.`;
    return { kind: 'podLogs', namespace: target.namespace ?? '', podName: target.name, container, previous, lines };
  } catch (err) {
    return `The ${name} could not be read: ${messageOf(err)}`;
  }
}

async function readNeighbors(target: ResourceRef, generation: Generation): Promise<AiAttachmentSpec | string> {
  const unread = 'The connected resources could not be read';
  try {
    const { data, error } = await getApi().getDependencyGraph(
      target.contextId,
      generation,
      target.namespace ? { kind: 'single', namespace: target.namespace } : { kind: 'clusterScoped' },
    );
    if (!data) return `${unread}: ${error?.message ?? 'no data'}`;
    if (!data.nodes.some((n) => n.uid === target.uid)) return 'The dependency map does not include this resource.';
    return neighborhood(data, target);
  } catch (err) {
    return `${unread}: ${messageOf(err)}`;
  }
}

interface ResourceQuestion {
  target: ResourceRef;
  detail: ResourceDetail | null;
  generation: Generation;
  question: Pick<AiPlaybook, 'taskKind' | 'prompt' | 'logs' | 'neighbors'>;
  extraAttachments?: AiAttachmentSpec[];
  includeYaml?: boolean;
}

/**
 * Adds to a question what the state of the resource calls for, such as the logs of the run that
 * crashed. The question says what could not be read, so that the answer does not pass over it.
 */
export async function buildResourceQuestion({
  target,
  detail,
  generation,
  question,
  extraAttachments = [],
  includeYaml = true,
}: ResourceQuestion): Promise<PrepareAiPromptRequest> {
  const known =
    detail ??
    (await getApi()
      .getResourceDetail(target, generation)
      .then((res) => res.data)
      .catch(() => null));
  const state = known ? evidenceFor(known) : {};
  const has = (kind: AiAttachmentSpec['kind']) => extraAttachments.some((a) => a.kind === kind);
  const logs = has('podLogs') ? undefined : (question.logs ?? state.logs);
  const neighbors = !has('topologyNeighborhood') && (question.neighbors ?? state.neighbors);

  const read = await Promise.all([
    ...(logs ? [readLogs(target, logs)] : []),
    ...(neighbors ? [readNeighbors(target, generation)] : []),
  ]);
  const notes = read.filter((r) => typeof r === 'string');
  return {
    contextId: target.contextId,
    generation,
    taskKind: question.taskKind,
    userPrompt: notes.length > 0 ? `${question.prompt}\n\nNote: ${notes.join(' ')}` : question.prompt,
    attachments: [
      { kind: 'resourceSummary', target },
      { kind: 'resourceEvents', target },
      ...(includeYaml && target.kind !== 'Secret' ? [{ kind: 'resourceYaml' as const, target }] : []),
      ...read.filter((r) => typeof r !== 'string'),
      ...extraAttachments,
    ],
  };
}
