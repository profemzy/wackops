import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { resetApiClient, setApiClientForTesting, type WackOpsApi } from '@/api/client';
import { ResourceInspector } from '@/components/inspector/ResourceInspector';
import { evidenceFor, playbooksFor } from '@/components/ai/playbooks';
import type {
  ContainerSummary,
  PrepareAiPromptRequest,
  PreparedPromptManifest,
  ResourceDetail,
  ResourceSummary,
} from '@/types/ipc';

const container = (over: Partial<ContainerSummary> = {}): ContainerSummary => ({
  name: 'api',
  image: 'registry.example/api:1',
  ready: true,
  state: 'Running',
  reason: null,
  restarts: 0,
  isInit: false,
  hasMemoryLimit: true,
  hasCpuRequest: true,
  memoryLimit: '256Mi',
  ...over,
});

const detailOf = (
  kind: string,
  summary: Partial<ResourceSummary> = {},
  over: Partial<ResourceDetail> = {},
): ResourceDetail => ({
  summary: {
    resourceRef: {
      contextId: 'ctx-1',
      apiVersion: 'v1',
      kind,
      plural: `${kind.toLowerCase()}s`,
      namespace: 'shop',
      name: 'api-0',
      uid: 'uid-1',
      resourceVersion: '1',
    },
    statusLabel: 'Running',
    health: 'healthy',
    createdAt: null,
    ageSeconds: 60,
    labels: {},
    annotations: {},
    ownerRefs: [],
    summaryFields: {},
    replicasDesired: null,
    replicasReady: null,
    replicasAvailable: null,
    replicasUpdated: null,
    restarts: null,
    nodeName: null,
    podIp: null,
    containers: kind === 'Pod' ? [container()] : [],
    selector: {},
    configRefs: [],
    ingressBackends: [],
    ...summary,
  },
  yaml: 'kind: Pod',
  conditions: [],
  events: [],
  eventsError: null,
  secretKeys: null,
  configData: null,
  metricsNote: '',
  usesGpu: false,
  ...over,
});

const ended = (reason: string, exitCode: number, hoursAgo = 1) => ({
  reason,
  exitCode,
  finishedAt: new Date(Date.now() - hoursAgo * 3_600_000).toISOString(),
});
const pod = (c: Partial<ContainerSummary>, statusLabel = 'Running') =>
  detailOf('Pod', { statusLabel, health: 'danger', containers: [container({ name: 'proxy' }), container(c)] });
const crashing = pod(
  {
    ready: false,
    state: 'Waiting',
    reason: 'CrashLoopBackOff',
    restarts: 14,
    lastTermination: ended('Error', 1),
  },
  'CrashLoopBackOff',
);

describe('questions that fit the state of a resource', () => {
  it.each([
    ['crash', crashing, 'api: 14 restarts, last run ended with Error, exit code 1', true],
    [
      'memory',
      pod({ restarts: 1, lastTermination: ended('OOMKilled', 137) }),
      'api: 1 restart, last run ended with OOMKilled, exit code 137',
      true,
    ],
    ['image', pod({ ready: false, state: 'Waiting', reason: 'ImagePullBackOff' }), 'api: ImagePullBackOff', null],
    [
      'start',
      pod({ ready: false, state: 'Waiting', reason: 'CreateContainerConfigError' }),
      'api: CreateContainerConfigError',
      null,
    ],
    ['ready', pod({ ready: false }), 'api runs but is not ready', false],
    ['unhealthy', pod({}, 'Terminating'), 'Status: Terminating', false],
  ])('suggests "%s"', (id, detail, reason, previous) => {
    const { suggested } = playbooksFor('Pod', detail);
    expect(suggested).toMatchObject({ id, reason, taskKind: 'diagnoseIncident' });
    if (id !== 'unhealthy') {
      expect(evidenceFor(detail).logs).toEqual(previous === null ? undefined : { container: 'api', previous });
    }
  });

  it('names what keeps a Pod from being scheduled', () => {
    const detail = detailOf(
      'Pod',
      { statusLabel: 'Pending', health: 'warning', containers: [container({ ready: false, state: 'Pending' })] },
      {
        conditions: [
          {
            conditionType: 'PodScheduled',
            status: 'False',
            reason: 'Unschedulable',
            message: '0/2 nodes are available: 2 Insufficient cpu.',
            lastTransitionTime: null,
          },
        ],
      },
    );
    expect(playbooksFor('Pod', detail).suggested).toMatchObject({
      id: 'schedule',
      reason: '0/2 nodes are available: 2 Insufficient cpu.',
    });
    expect(evidenceFor(detail).logs).toBeUndefined();
  });

  it('suggests nothing for a healthy resource or an old crash', () => {
    const recovered = detailOf('Pod', {
      containers: [container({ restarts: 2, lastTermination: ended('Error', 1, 72) })],
    });
    for (const detail of [detailOf('Pod'), recovered, detailOf('Deployment'), detailOf('Service')]) {
      expect(playbooksFor(detail.summary.resourceRef.kind, detail).suggested).toBeNull();
    }
    expect(evidenceFor(recovered).logs).toEqual({ container: 'api', previous: false });
    const finished = detailOf('Pod', {
      statusLabel: 'Succeeded',
      health: 'info',
      containers: [container({ ready: false, state: 'Terminated', reason: 'Completed' })],
    });
    expect(playbooksFor('Pod', finished).suggested).toBeNull();
  });

  it('asks about missing replicas and never offers to explain the YAML of a Secret', () => {
    const detail = detailOf('Deployment', {
      health: 'warning',
      statusLabel: 'Progressing',
      replicasReady: 1,
      replicasDesired: 3,
    });
    expect(playbooksFor('Deployment', detail).suggested).toMatchObject({ id: 'rollout', reason: '1 of 3 ready' });
    expect(playbooksFor('Secret', null).templates.map((t) => t.id)).toEqual(['dependents']);
  });
});

describe('ready-made questions in the details panel', () => {
  afterEach(() => {
    cleanup();
    resetApiClient();
  });

  const setup = async (detail: ResourceDetail, api: Partial<WackOpsApi> = {}) => {
    const prepare = vi.fn(
      async (_req: PrepareAiPromptRequest) =>
        ({ manifestId: 'm', contextId: 'ctx-1', generation: 1, egressPolicy: 'ask' }) as PreparedPromptManifest,
    );
    setApiClientForTesting({
      getResourceDetail: async () => ({
        contextId: 'ctx-1',
        generation: 1,
        scope: { kind: 'single', namespace: 'shop' },
        state: 'live',
        data: detail,
        lastSuccessAt: null,
        error: null,
        durationMs: 1,
      }),
      prepareAiPrompt: async (req: PrepareAiPromptRequest) => {
        await prepare(req);
        throw new Error('stop here');
      },
      fetchPodLogs: async () => [{ seq: 1, timestamp: null, text: 'panic: no database' }],
      ...api,
    } as unknown as WackOpsApi);
    const noop = () => {};
    render(
      <ResourceInspector
        target={detail.summary.resourceRef}
        generation={1}
        writeModeActive={false}
        aiAvailability="ready"
        dock="right"
        maximized={false}
        width={540}
        height={380}
        pinned={false}
        onToggleDock={noop}
        onToggleMaximize={noop}
        onTogglePin={noop}
        onResizeWidth={noop}
        onResizeHeight={noop}
        onClose={noop}
        onPreviewMutation={noop}
      />,
    );
    fireEvent.click(screen.getByRole('tab', { name: 'AI' }));
    const questions = await screen.findByRole('group', { name: 'Ready-made questions' });
    return { prepare, questions };
  };
  const kinds = (req: PrepareAiPromptRequest) => req.attachments.map((a) => a.kind);

  it('sends the logs of the run that crashed, also for an edited or typed question', async () => {
    const fetchPodLogs = vi.fn(async () => [{ seq: 1, timestamp: null, text: 'panic: no database' }]);
    const { prepare, questions } = await setup(crashing, { fetchPodLogs });
    fireEvent.click(await within(questions).findByRole('button', { name: /Why did it crash\?.*14 restarts/ }));
    await waitFor(() => expect(prepare).toHaveBeenCalledTimes(1));
    expect(fetchPodLogs).toHaveBeenCalledWith('ctx-1', 'shop', 'api-0', 'api', true, true, 200);
    const asked = prepare.mock.lastCall![0];
    expect(asked.taskKind).toBe('diagnoseIncident');
    expect(asked.attachments).toContainEqual(
      expect.objectContaining({ kind: 'podLogs', container: 'api', previous: true }),
    );

    const box = screen.getByLabelText('Ask AI about this resource');
    expect(box).toHaveValue(asked.userPrompt);
    const send = screen.getByRole('button', { name: 'Prepare' });
    await waitFor(() => expect(send).toBeEnabled());
    fireEvent.change(box, { target: { value: 'Is the database the cause?' } });
    fireEvent.click(send);
    await waitFor(() => expect(prepare).toHaveBeenCalledTimes(2));
    expect(prepare.mock.lastCall![0]).toMatchObject({ taskKind: 'askQuestion', userPrompt: 'Is the database the cause?' });
    expect(kinds(prepare.mock.lastCall![0])).toEqual(['resourceSummary', 'resourceEvents', 'resourceYaml', 'podLogs']);
  });

  it('tells the AI when the logs could not be read', async () => {
    const { prepare } = await setup(crashing, {
      fetchPodLogs: async () => {
        throw { code: 'FORBIDDEN', message: 'pods/log is forbidden' };
      },
    });
    await screen.findByRole('button', { name: /Why did it crash/ });
    fireEvent.click(screen.getByRole('button', { name: 'Diagnose Pod' }));
    await waitFor(() => expect(prepare).toHaveBeenCalledTimes(1));
    const asked = prepare.mock.lastCall![0];
    expect(kinds(asked)).not.toContain('podLogs');
    expect(asked.userPrompt).toContain(
      "Note: The previous logs of container 'api' could not be read: pods/log is forbidden",
    );
  });

  it('sends what is connected to a Service', async () => {
    const service = detailOf('Service');
    const focus = service.summary.resourceRef;
    const edge = { id: 'e', sourceUid: focus.uid, targetUid: 'p', sourceLabel: 'Service/api-0', targetLabel: 'Pod/a' };
    const getDependencyGraph = vi.fn(async () => ({
      data: {
        nodes: [
          { uid: focus.uid, kind: 'Service', name: 'api-0', health: 'healthy', statusLabel: 'Active' },
          { uid: 'p', kind: 'Pod', name: 'a', health: 'danger', statusLabel: 'Error' },
          { uid: 'x', kind: 'Pod', name: 'other', health: 'healthy', statusLabel: 'Running' },
        ],
        edges: [edge],
      },
    }));
    const { prepare, questions } = await setup(service, { getDependencyGraph } as unknown as Partial<WackOpsApi>);
    fireEvent.click(within(questions).getByRole('button', { name: 'Does traffic arrive?' }));
    await waitFor(() => expect(prepare).toHaveBeenCalledTimes(1));
    expect(getDependencyGraph).toHaveBeenCalledWith('ctx-1', 1, { kind: 'single', namespace: 'shop' });
    expect(prepare.mock.lastCall![0].attachments).toContainEqual({
      kind: 'topologyNeighborhood',
      focus,
      upstream: [],
      downstream: [edge],
      neighborSummaries: ['Pod/a (Error, health=danger)'],
    });
  });

  it('does not ask for a resource that was left while its logs were read', async () => {
    let answer: (lines: never[]) => void = () => {};
    const { prepare } = await setup(crashing, { fetchPodLogs: () => new Promise((resolve) => (answer = resolve)) });
    fireEvent.click(await screen.findByRole('button', { name: /Why did it crash/ }));
    expect(await screen.findByRole('button', { name: 'Preparing...' })).toBeDisabled();
    cleanup();
    await act(async () => answer([]));
    expect(prepare).not.toHaveBeenCalled();
  });
});
