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
  prompt: string;
  logs?: LogSource;
  neighbors?: boolean;
}

const WORKLOADS = ['Deployment', 'StatefulSet', 'DaemonSet', 'ReplicaSet'];
const IMAGE_REASONS = ['ImagePullBackOff', 'ErrImagePull', 'InvalidImageName'];
const START_REASONS = ['CreateContainerConfigError', 'CreateContainerError', 'RunContainerError', 'StartError'];
const DAY_MS = 24 * 60 * 60 * 1000;

function hasRun(c: ContainerSummary): boolean {
  return c.state === 'Running' || c.state === 'Terminated' || Boolean(c.lastTermination);
}

/** The logs that say most about a container: those of the run that failed, if there is one. */
function logsOf(c: ContainerSummary | undefined, previous = false): LogSource | undefined {
  return c && hasRun(c) ? { container: c.name, previous: previous && Boolean(c.lastTermination) } : undefined;
}

/** An old crash of a container that works again is no reason to ask about it. */
function crashedLately(c: ContainerSummary): boolean {
  const end = Date.parse(c.lastTermination?.finishedAt ?? '');
  return c.restarts > 0 && Date.now() - end < DAY_MS;
}

function podPlaybook(detail: ResourceDetail): AiPlaybook | null {
  const { containers, statusLabel } = detail.summary;
  const waitsFor = (reasons: string[]) => containers.find((c) => c.reason && reasons.includes(c.reason));

  const image = waitsFor(IMAGE_REASONS);
  if (image) {
    return {
      id: 'image',
      label: 'Why can the image not be pulled?',
      reason: `${image.name}: ${image.reason}`,
      taskKind: 'diagnoseIncident',
      prompt: `Container '${image.name}' cannot pull its image '${image.image}' (${image.reason}). Find out whether the name or tag, the registry login or the network is the cause, and give the fix.`,
    };
  }

  const start = waitsFor(START_REASONS);
  if (start) {
    return {
      id: 'start',
      label: 'Why does the container not start?',
      reason: `${start.name}: ${start.reason}`,
      taskKind: 'diagnoseIncident',
      prompt: `Container '${start.name}' does not start (${start.reason}). Find the missing or wrong setting, such as a ConfigMap, Secret, key, command or mount, and give the fix.`,
      neighbors: true,
    };
  }

  const crashed =
    containers.find((c) => c.reason === 'CrashLoopBackOff') ??
    containers.find((c) => c.state === 'Terminated' && c.reason !== 'Completed') ??
    containers.find((c) => c.lastTermination && !c.isInit && (crashedLately(c) || (c.restarts > 0 && !c.ready)));
  if (crashed) {
    const last = crashed.lastTermination;
    const end = last ?? { reason: crashed.reason, exitCode: null };
    const how = [end.reason, end.exitCode != null ? `exit code ${end.exitCode}` : null].filter(Boolean).join(', ');
    const times = crashed.restarts === 1 ? '1 restart' : `${crashed.restarts} restarts`;
    const outOfMemory = end.reason === 'OOMKilled';
    return {
      id: outOfMemory ? 'memory' : 'crash',
      label: outOfMemory ? 'Why does it run out of memory?' : 'Why did it crash?',
      reason: `${crashed.name}: ${times}${how ? `, last run ended with ${how}` : ''}`,
      taskKind: 'diagnoseIncident',
      prompt: outOfMemory
        ? `Container '${crashed.name}' was killed because it ran out of memory (${times}). Use its limit${crashed.memoryLimit ? ` of ${crashed.memoryLimit}` : ''} and its logs to tell a limit that is too low from a leak or a wrong setting, and give the fix.`
        : `Container '${crashed.name}' ended unexpectedly (${times}${how ? `, last run: ${how}` : ''}). Find the cause in the logs of the run that failed, and give the fix.`,
      logs: logsOf(crashed, true),
    };
  }

  const unscheduled = detail.conditions.find((c) => c.conditionType === 'PodScheduled' && c.status === 'False');
  if (unscheduled) {
    return {
      id: 'schedule',
      label: 'Why is it not scheduled?',
      reason: unscheduled.message ?? unscheduled.reason ?? undefined,
      taskKind: 'diagnoseIncident',
      prompt: `No node accepts this Pod. Explain which requirement rules out the nodes, such as CPU, memory, GPU, taints, affinity or volumes, and give the smallest change that lets it start.`,
    };
  }

  const notReady = containers.find((c) => !c.isInit && c.state === 'Running' && !c.ready);
  if (notReady) {
    return {
      id: 'ready',
      label: 'Why is it not ready?',
      reason: `${notReady.name} runs but is not ready`,
      taskKind: 'diagnoseIncident',
      prompt: `Container '${notReady.name}' runs but is not ready. Find out from its probes, events and logs whether the app, the probe or a dependency is the cause, and give the fix.`,
      logs: logsOf(notReady),
      neighbors: true,
    };
  }

  if (statusLabel === 'Pending') {
    return {
      id: 'pending',
      label: 'What is it waiting for?',
      reason: 'Status: Pending',
      taskKind: 'diagnoseIncident',
      prompt: 'This Pod is still pending. Find out what it is waiting for, such as an init container, a volume or an image, and whether that is normal.',
    };
  }
  return null;
}

function suggestedPlaybook(detail: ResourceDetail): AiPlaybook | null {
  const { resourceRef, health, statusLabel, replicasReady, replicasDesired } = detail.summary;
  const { kind } = resourceRef;
  const pod = kind === 'Pod' ? podPlaybook(detail) : null;
  if (pod) return pod;
  if (health !== 'danger' && health !== 'warning') return null;

  if (WORKLOADS.includes(kind)) {
    const counted = replicasReady !== null && replicasDesired !== null;
    return {
      id: 'rollout',
      label: 'Why are replicas missing?',
      reason: counted ? `${replicasReady} of ${replicasDesired} ready` : `Status: ${statusLabel}`,
      taskKind: 'diagnoseIncident',
      prompt: `This ${kind} does not have all its replicas ready. Use its conditions and the state of its Pods to find out what holds it up, say whether users notice, and give the fix. Say whether rolling back is the safer choice.`,
      neighbors: true,
    };
  }
  return {
    id: 'unhealthy',
    label: 'What is wrong here?',
    reason: `Status: ${statusLabel}`,
    taskKind: 'diagnoseIncident',
    prompt: `This ${kind} has the status '${statusLabel}'. Find the cause, say what it affects, and give the fix.`,
    neighbors: resourceRef.namespace !== null,
  };
}

const DEPENDENTS: AiPlaybook = {
  id: 'dependents',
  label: 'What depends on this?',
  taskKind: 'analyzeBlastRadius',
  prompt: 'What depends on this resource, and what does it need itself? Say what users would notice if it failed or were changed, and what to check before changing it.',
  neighbors: true,
};

const SECURITY: AiPlaybook = {
  id: 'security',
  label: 'Security review',
  taskKind: 'askQuestion',
  prompt: 'Review the security of this resource: permissions, security context, exposure, and how it uses Secrets. List only real gaps that its YAML shows, most serious first, each with the fix.',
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
    case 'Secret':
      return [DEPENDENTS];
    case 'ConfigMap':
    case 'PersistentVolumeClaim':
      return [DEPENDENTS, EXPLAIN, HANDOVER];
    case 'Role':
    case 'ClusterRole':
    case 'RoleBinding':
    case 'ClusterRoleBinding':
    case 'ServiceAccount':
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
  return { suggested: detail && suggestedPlaybook(detail), templates: templatesFor(kind) };
}

/** What an answer about this resource needs in its current state, whatever the question is. */
export function evidenceFor(detail: ResourceDetail): Pick<AiPlaybook, 'logs' | 'neighbors'> {
  const suggested = suggestedPlaybook(detail);
  if (suggested) return { logs: suggested.logs, neighbors: suggested.neighbors };
  if (detail.summary.resourceRef.kind !== 'Pod') return {};
  return { logs: logsOf(detail.summary.containers.find((c) => !c.isInit)) };
}
