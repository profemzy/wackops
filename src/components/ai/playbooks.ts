import type { AiTaskKind, ContainerSummary, ResourceDetail } from '@/types/ipc';

export interface LogSource {
  container: string;
  previous: boolean;
}

/** A ready-made question and what the answer needs besides the state and events of the resource. */
export interface AiPlaybook {
  id: string;
  label: string;
  /** What in the state of the resource calls for this question. */
  reason?: string;
  taskKind: AiTaskKind;
  /** Never contains free text from the cluster, because the AI follows it. */
  prompt: string;
  /** Include the connected resources. */
  neighbors?: boolean;
  /** The logs of a Pod would not help. */
  withoutLogs?: boolean;
}

export const whoCanDoWhat = (namespace: string) =>
  `Who can do what in the namespace '${namespace}'? Group the answer by user, group and ServiceAccount, the most powerful first. Name the binding and role behind each right, which rights are wider than they look or than their name suggests, and what to tighten first. Say what this evidence does not show.`;

const WORKLOADS = ['Deployment', 'StatefulSet', 'DaemonSet', 'ReplicaSet'];
const IMAGE_REASONS = ['ImagePullBackOff', 'ErrImagePull', 'InvalidImageName'];
const START_REASONS = ['CreateContainerConfigError', 'CreateContainerError', 'RunContainerError', 'StartError'];
/** What the dependency map knows. */
const MAPPED = [
  ...WORKLOADS,
  'Pod',
  'Job',
  'CronJob',
  'Service',
  'Ingress',
  'ConfigMap',
  'PersistentVolumeClaim',
  'ServiceAccount',
  'Node',
];
const LOST = 'ContainerStatusUnknown';
const DAY_MS = 24 * 60 * 60 * 1000;

/** An old crash of a container that works again is no reason to ask about it. */
function restartedLately(c: ContainerSummary): boolean {
  const end = Date.parse(c.lastTermination?.finishedAt ?? '');
  return c.state === 'Running' && c.restarts > 0 && Date.now() - end < DAY_MS;
}

/** It is being stopped, or Kubernetes stopped it, so it no longer stands for its workload. */
export function wasStopped(detail: ResourceDetail): boolean {
  const { containers, statusLabel } = detail.summary;
  return (
    statusLabel === 'Terminating' ||
    detail.conditions.some((c) => c.conditionType === 'DisruptionTarget' && c.status === 'True') ||
    containers.some((c) => c.reason === LOST)
  );
}

/** The work is done. Kubernetes then stops the sidecars, which may end with an error. */
function isDone({ summary: { containers } }: ResourceDetail): boolean {
  const main = containers.filter((c) => !c.isInit);
  return main.length > 0 && main.every((c) => c.state === 'Terminated' && c.reason === 'Completed');
}

/** A container that did not end well although the work is done. */
function failedSidecar({ summary: { containers } }: ResourceDetail): ContainerSummary | undefined {
  return containers.find((c) => c.state === 'Terminated' && c.reason !== 'Completed');
}

function crashedContainer(detail: ResourceDetail): ContainerSummary | undefined {
  const { containers, statusLabel } = detail.summary;
  if (statusLabel === 'Terminating' || isDone(detail)) return undefined;
  const failed = containers.filter((c) => c.state === 'Terminated' && c.reason !== 'Completed' && c.reason !== LOST);
  return (
    containers.find((c) => c.reason === 'CrashLoopBackOff') ??
    failed.find((c) => !c.isInit) ??
    failed[0] ??
    containers.find(restartedLately)
  );
}

/** The logs of the run that crashed, if there is one. */
export function crashLogs(detail: ResourceDetail): LogSource | undefined {
  return crashedContainer(detail) && podLogs(detail);
}

/** The logs that say most about the current state of a Pod: those of the run that failed, if there is one. */
export function podLogs(detail: ResourceDetail): LogSource | undefined {
  const { containers } = detail.summary;
  const crashed = crashedContainer(detail);
  if (crashed) {
    // A container that has ended and not started again still is the run that failed
    return { container: crashed.name, previous: crashed.state !== 'Terminated' && Boolean(crashed.lastTermination) };
  }
  const sidecar = isDone(detail) ? failedSidecar(detail) : undefined;
  if (sidecar) return { container: sidecar.name, previous: false };
  const running = containers.filter((c) => c.state === 'Running');
  const source =
    running.find((c) => !c.isInit && !c.ready) ??
    running.find((c) => c.isInit && !c.ready) ??
    running.find((c) => !c.isInit) ??
    containers.find((c) => !c.isInit && c.state === 'Terminated' && c.reason !== LOST);
  return source && { container: source.name, previous: false };
}

function podPlaybook(detail: ResourceDetail): AiPlaybook | null {
  const { containers, statusLabel } = detail.summary;
  const taskKind = 'diagnoseIncident';
  const condition = (type: string, status: string) =>
    detail.conditions.find((c) => c.conditionType === type && c.status === status);

  const disrupted = condition('DisruptionTarget', 'True');
  const lost = containers.find((c) => c.reason === LOST);
  if (disrupted || lost) {
    return {
      id: 'evicted',
      label: 'Why was it stopped?',
      reason: disrupted?.message ?? disrupted?.reason ?? `${lost?.name}: ${LOST}`,
      taskKind,
      prompt:
        'Kubernetes stopped this Pod, or lost contact with it. Find out whether an eviction for lack of memory or disk, a preemption, a drained node or a lost node is the cause, and how to prevent it.',
      neighbors: true,
      withoutLogs: true,
    };
  }

  if (statusLabel === 'Terminating') {
    return {
      id: 'terminating',
      label: 'Why is it still there?',
      reason: 'Status: Terminating',
      taskKind,
      prompt:
        'This Pod is being stopped but still exists. Say whether that is normal for its grace period, or what holds it, such as a finalizer, a volume, a slow shutdown or a node that does not answer. Give the safe way forward.',
    };
  }

  if (isDone(detail)) {
    const failed = failedSidecar(detail);
    return (
      failed && {
        id: 'sidecar',
        label: 'Is this a problem?',
        reason: `The work is done, but ${failed.name} ended with ${failed.reason ?? 'an error'}`,
        taskKind,
        prompt: `The main containers finished without an error, but the sidecar '${failed.name}' did not. Say whether that only comes from stopping it at the end, or needs a fix.`,
      }
    ) ?? null;
  }

  const waitsFor = (reasons: string[]) => containers.find((c) => c.reason && reasons.includes(c.reason));
  const image = waitsFor(IMAGE_REASONS);
  if (image) {
    return {
      id: 'image',
      label: 'Why can the image not be pulled?',
      reason: `${image.name}: ${image.reason}`,
      taskKind,
      prompt: `Container '${image.name}' cannot pull its image. Find out whether the name or tag, the registry login or the network is the cause, and give the fix.`,
    };
  }

  const start = waitsFor(START_REASONS);
  if (start) {
    return {
      id: 'start',
      label: 'Why does the container not start?',
      reason: `${start.name}: ${start.reason}`,
      taskKind,
      prompt: `Container '${start.name}' does not start. Find the missing or wrong setting, such as a ConfigMap, Secret, key, command or mount, and give the fix.`,
      neighbors: true,
    };
  }

  const crashed = crashedContainer(detail);
  if (crashed) {
    const end =
      crashed.state === 'Terminated' || !crashed.lastTermination
        ? { reason: crashed.reason, exitCode: null }
        : crashed.lastTermination;
    const how = [end.reason, end.exitCode !== null ? `exit code ${end.exitCode}` : null].filter(Boolean).join(', ');
    const times = crashed.restarts === 1 ? '1 restart' : `${crashed.restarts} restarts`;
    const reason = `${crashed.name}: ${times}${how ? `, last run ended with ${how}` : ''}`;
    if (end.reason === 'OOMKilled') {
      return {
        id: 'memory',
        label: 'Why does it run out of memory?',
        reason,
        taskKind,
        prompt: `Container '${crashed.name}' was killed because it ran out of memory (${times}). Use its memory limit and its logs to tell a limit that is too low from a leak or a wrong setting, and give the fix.`,
      };
    }
    return {
      id: 'crash',
      label: crashed.state === 'Running' ? 'Why did it restart?' : 'Why does it crash?',
      reason,
      taskKind,
      prompt: `Container '${crashed.name}' ended unexpectedly (${times}). Find the cause from how its last run ended and from the logs, and give the fix.`,
    };
  }

  const unscheduled = condition('PodScheduled', 'False');
  if (unscheduled?.reason === 'SchedulingGated') {
    return {
      id: 'gated',
      label: 'What holds it back?',
      reason: 'Scheduling gates are set',
      taskKind,
      prompt: 'Scheduling gates keep this Pod from being scheduled. Name them, say what normally removes them and whether waiting is normal.',
    };
  }
  if (unscheduled) {
    return {
      id: 'schedule',
      label: 'Why is it not scheduled?',
      reason: unscheduled.message ?? unscheduled.reason ?? 'No node accepts it',
      taskKind,
      prompt:
        'No node accepts this Pod. Explain which requirement rules out the nodes, such as CPU, memory, GPU, taints, affinity or volumes, and give the smallest change that lets it start.',
    };
  }

  const notReady = containers.find((c) => !c.isInit && c.state === 'Running' && !c.ready);
  if (notReady) {
    return {
      id: 'ready',
      label: 'Why is it not ready?',
      reason: `${notReady.name} runs but is not ready`,
      taskKind,
      prompt: `Container '${notReady.name}' runs but is not ready. Find out from its probes, events and logs whether the app, the probe or a dependency is the cause, and give the fix.`,
      neighbors: true,
    };
  }

  if (statusLabel === 'Pending') {
    return {
      id: 'pending',
      label: 'What is it waiting for?',
      reason: 'Status: Pending',
      taskKind,
      prompt: 'This Pod is still pending. Find out what it is waiting for, such as an init container, a volume or an image, and whether that is normal.',
    };
  }

  const finished = containers.find((c) => !c.isInit && c.state === 'Terminated');
  if (finished && statusLabel === 'Running') {
    return {
      id: 'finished',
      label: 'Is this a problem?',
      reason: `${finished.name} has finished while others still run`,
      taskKind,
      prompt: `Container '${finished.name}' has finished while the Pod still runs. Say whether that is intended, and give the fix if it is not.`,
    };
  }
  return null;
}

function suggestedPlaybook(detail: ResourceDetail): AiPlaybook | null {
  const { resourceRef, health, statusLabel, replicasReady, replicasDesired, replicasUpdated } = detail.summary;
  const { kind } = resourceRef;
  const pod = kind === 'Pod' ? podPlaybook(detail) : null;
  if (pod) return pod;
  if (health !== 'danger' && health !== 'warning') return null;

  if (WORKLOADS.includes(kind)) {
    // A ReplicaSet only keeps a number of Pods
    const rolling =
      kind !== 'ReplicaSet' && (replicasUpdated !== replicasDesired || replicasReady === replicasDesired);
    const rollout = health === 'danger' ? 'Why is the rollout stuck?' : 'Why is the rollout not done?';
    const counts = [
      replicasReady !== null && replicasDesired !== null ? `${replicasReady} of ${replicasDesired} ready` : null,
      replicasUpdated !== null && replicasUpdated !== replicasDesired ? `${replicasUpdated} updated` : null,
    ].filter(Boolean);
    return {
      id: 'rollout',
      label: replicasReady === 0 ? 'Why is it down?' : rolling ? rollout : 'Why are replicas not ready?',
      reason: [`Status: ${statusLabel}`, ...counts].join(', '),
      taskKind: 'diagnoseIncident',
      prompt: `This ${kind} does not run as it should, or its rollout is not done. Use its conditions, its counts and the state of its Pods to say whether it only needs more time or what holds it up. Say whether users notice, give the fix, and say whether rolling back is the safer choice.`,
      neighbors: true,
    };
  }
  return {
    id: 'unhealthy',
    label: health === 'danger' ? 'What is wrong here?' : 'Is this a problem?',
    reason: `Status: ${statusLabel}`,
    taskKind: 'diagnoseIncident',
    prompt:
      'Say whether the status of this resource is intended or normal, for example suspended, cordoned or waiting for its first use, or a fault. If it is a fault, give its cause, what it affects and the fix.',
    neighbors: true,
  };
}

const DEPENDENTS: AiPlaybook = {
  id: 'dependents',
  label: 'What depends on this?',
  taskKind: 'analyzeBlastRadius',
  prompt: 'What depends on this resource, and what does it need itself? Say what users would notice if it failed or were changed, and what to check before changing it.',
  neighbors: true,
  withoutLogs: true,
};

const SECURITY: AiPlaybook = {
  id: 'security',
  label: 'Security review',
  taskKind: 'askQuestion',
  prompt: 'Review the security of this resource: permissions, security context, exposure, and how it uses Secrets. List only real gaps that its YAML shows, most serious first, each with the fix.',
  withoutLogs: true,
};

const ACCESS: AiPlaybook = {
  id: 'access',
  label: 'Who can do what?',
  taskKind: 'askQuestion',
  prompt: 'Who gets which rights through this resource? Name the bindings and roles behind them, other bindings that give the same subjects more, which rights are wider than they look, and what to tighten first. Say what this evidence does not show.',
};

const TRAFFIC: AiPlaybook = {
  id: 'traffic',
  label: 'Does traffic arrive?',
  taskKind: 'askQuestion',
  prompt: 'Follow the traffic through this resource to its Pods: selectors, ports, backends and ready endpoints. Name the first broken link and its fix, or confirm that the path is complete.',
  neighbors: true,
};

const PRODUCTION: AiPlaybook = {
  id: 'production',
  label: 'Ready for production?',
  taskKind: 'askQuestion',
  prompt: 'Is this ready for production? Check probes, requests and limits, replicas and how they are spread, updates, shutdown and image tags. List only the gaps that its YAML shows, most serious first, and give the YAML for the first one.',
  withoutLogs: true,
};

const SCHEDULE: AiPlaybook = {
  id: 'cron',
  label: 'Check the schedule',
  taskKind: 'askQuestion',
  prompt: 'Explain in plain words when this runs, in which time zone, what happens if a run is late, fails or overlaps the next one, and whether old runs are cleaned up. Name settings that can cause trouble.',
};

const HANDOVER: AiPlaybook = {
  id: 'handover',
  label: 'Write a handover note',
  taskKind: 'askQuestion',
  prompt: 'Write a short handover note about this resource for the next engineer on call: current state, impact, what is known, what is still open, and the next step.',
  neighbors: true,
};

const EXPLAIN: AiPlaybook = {
  id: 'explain',
  label: 'Explain the YAML',
  taskKind: 'explainResource',
  prompt: 'Explain in plain words what this resource does and which of its settings matter in operation.',
  withoutLogs: true,
};

const GPU: AiPlaybook = {
  id: 'gpu',
  label: 'Check the GPU use',
  taskKind: 'askQuestion',
  prompt: 'Check how this uses GPUs: memory, load, sharing, placement and driver. For an AI server, also check how it started and whether its settings fit the GPU. Say what is at risk, what is wasted and the best change. Name conclusions that need live readings if there are none.',
};

/** Questions that fit every resource of this kind. */
function templatesFor(kind: string): AiPlaybook[] {
  switch (kind) {
    case 'Pod':
    case 'ReplicaSet':
    case 'Job':
      return [EXPLAIN, DEPENDENTS, SECURITY, HANDOVER];
    case 'Deployment':
    case 'StatefulSet':
    case 'DaemonSet':
      return [PRODUCTION, DEPENDENTS, SECURITY, EXPLAIN, HANDOVER];
    case 'CronJob':
      return [SCHEDULE, SECURITY, EXPLAIN, HANDOVER];
    case 'Service':
    case 'Ingress':
      return [TRAFFIC, DEPENDENTS, SECURITY, EXPLAIN, HANDOVER];
    // The YAML of a Secret is never sent, and the dependency map does not include Secrets
    case 'Secret':
      return [];
    case 'ConfigMap':
    case 'PersistentVolumeClaim':
      return [DEPENDENTS, EXPLAIN, HANDOVER];
    case 'Role':
    case 'RoleBinding':
    case 'ServiceAccount':
      return [ACCESS, SECURITY, EXPLAIN];
    case 'ClusterRole':
    case 'ClusterRoleBinding':
    case 'NetworkPolicy':
      return [SECURITY, EXPLAIN];
    default:
      return [EXPLAIN, HANDOVER];
  }
}

export interface PlaybookChoice {
  /** The question that the current state calls for, if any. */
  suggested: AiPlaybook | null;
  templates: AiPlaybook[];
}

export function playbooksFor(kind: string, detail: ResourceDetail | null): PlaybookChoice {
  return { suggested: detail && suggestedPlaybook(detail), templates: [...(detail?.usesGpu ? [GPU] : []), ...templatesFor(kind)] };
}

/** What an answer about this resource needs in its current state, whatever the question is. */
export function evidenceFor(
  detail: ResourceDetail,
  question: Pick<AiPlaybook, 'neighbors' | 'withoutLogs'> = {},
): { logs: LogSource | undefined; podLogs: boolean; neighbors: boolean } {
  const suggested = suggestedPlaybook(detail);
  const { kind } = detail.summary.resourceRef;
  const withLogs = !question.withoutLogs && !suggested?.withoutLogs;
  return {
    logs: kind === 'Pod' && withLogs ? podLogs(detail) : undefined,
    podLogs: [...WORKLOADS, 'Job'].includes(kind) && withLogs,
    neighbors: MAPPED.includes(kind) && (question.neighbors ?? suggested?.neighbors ?? false),
  };
}
