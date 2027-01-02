import { describe, expect, it, afterEach, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { App } from '@/App';
import { resetApiClient, setApiClientForTesting, type WackOpsApi } from '@/api/client';
import { HomeView } from '@/views/HomeView';
import { RbacView, type ExternalRbacDenialTrigger } from '@/views/RbacView';
import type {
  AiProviderProfile,
  AiStreamEnvelope,
  ContextInfo,
  GraphNode,
  HomeOverview,
  IncidentFinding,
  LogLine,
  NamespaceScope,
  PrepareAiPromptRequest,
  PreparedPromptManifest,
  ResourceDetail,
  ResourceSummary,
  ScopedResponse,
  UserPreferences,
  WriteModeState,
} from '@/types/ipc';
import { formatOutcomeLabel, formatRelativeTime, formatUtcTimestamp } from '@/types/ipc';

function buildMockApi(options?: { offline?: boolean }): WackOpsApi {
  const offline = Boolean(options?.offline);
  let generation = 1;
  let writeEnabled = false;

  const ctx: ContextInfo = {
    id: 'test-ctx-a',
    name: 'Test Cluster A',
    clusterName: 'cluster-a',
    server: 'https://127.0.0.1:6443',
    defaultNamespace: 'payments',
    authMode: 'client-cert',
    insecureTls: false,
    sourcePath: '~/.kube/config',
    isCurrent: true,
    isDemo: false,
    kubernetesVersion: 'v1.34.2',
    connectionState: offline ? 'offline' : 'live',
    lastContactAt: new Date().toISOString(),
    lastError: offline
      ? {
          code: 'CLUSTER_OFFLINE',
          message: 'API server unreachable',
          httpStatus: null,
          retryable: true,
          nextStep: 'Check network.',
          correlationId: 'corr-offline',
        }
      : null,
  };

  const pods: ResourceSummary[] = [
    {
      resourceRef: {
        contextId: ctx.id,
        apiVersion: 'v1',
        kind: 'Pod',
        plural: 'pods',
        namespace: 'payments',
        name: 'checkout-api-0',
        uid: 'uid-pod-payments',
        resourceVersion: '10',
      },
      statusLabel: 'Running',
      health: 'healthy',
      createdAt: new Date().toISOString(),
      ageSeconds: 120,
      labels: { app: 'checkout' },
      annotations: {},
      ownerRefs: [],
      summaryFields: { Ready: '1/1', Restarts: '0', Node: 'wk-1' },
      replicasDesired: 1,
      replicasReady: 1,
      replicasAvailable: 1,
      replicasUpdated: 1,
      restarts: 0,
      nodeName: 'wk-1',
      podIp: '10.42.0.2',
      containers: [
        {
          name: 'api',
          image: 'checkout:1.0.0',
          ready: true,
          state: 'Running',
          reason: null,
          restarts: 0,
          isInit: false,
          hasMemoryLimit: true,
          hasCpuRequest: true,
        },
      ],
      selector: {},
      configRefs: [],
      ingressBackends: [],
    },
    {
      resourceRef: {
        contextId: ctx.id,
        apiVersion: 'v1',
        kind: 'Pod',
        plural: 'pods',
        namespace: 'monitoring',
        name: 'prom-0',
        uid: 'uid-pod-mon',
        resourceVersion: '11',
      },
      statusLabel: 'Running',
      health: 'healthy',
      createdAt: new Date().toISOString(),
      ageSeconds: 300,
      labels: { app: 'prom' },
      annotations: {},
      ownerRefs: [],
      summaryFields: { Ready: '1/1', Restarts: '0', Node: 'wk-1' },
      replicasDesired: 1,
      replicasReady: 1,
      replicasAvailable: 1,
      replicasUpdated: 1,
      restarts: 0,
      nodeName: 'wk-1',
      podIp: '10.42.0.3',
      containers: [],
      selector: {},
      configRefs: [],
      ingressBackends: [],
    },
  ];

  const prefs: UserPreferences = {
    theme: 'light',
    density: 'comfortable',
    writeModeTimeoutMinutes: 15,
    reducedMotion: false,
    autoRefreshSeconds: 30,
    zoomPercent: 100,
    extraKubeconfigPaths: [],
  };

  let currentZoom = 100;

  return {
    setZoomLevel: async (z) => {
      currentZoom = Math.max(80, Math.min(200, z));
      return currentZoom;
    },
    getStartupMetrics: async () => 120,
    getStorageProblem: async () => null,
    listContexts: async () => [ctx],
    enableDemoMode: async () => [ctx],
    setDemoOffline: async () => ctx,
    selectContext: async (id) => {
      generation += 1;
      writeEnabled = false;
      const wm: WriteModeState = {
        contextId: id,
        enabled: false,
        enabledAt: null,
        expiresAt: null,
        reason: null,
      };
      return [generation, ctx, wm];
    },
    setNamespaceScope: async () => {
      generation += 1;
      return generation;
    },
    syncContext: async (id): Promise<ScopedResponse<ContextInfo>> => ({
      contextId: id,
      generation,
      scope: { kind: 'clusterScoped' },
      state: offline ? 'offline' : 'live',
      data: offline ? null : ctx,
      lastSuccessAt: ctx.lastContactAt,
      error: ctx.lastError,
      durationMs: 12,
    }),
    listNamespaces: async (id, g) => ({
      contextId: id,
      generation: g,
      scope: { kind: 'clusterScoped' },
      state: offline ? 'offline' : 'live',
      data: offline ? null : ['payments', 'monitoring', 'empty-ns'],
      lastSuccessAt: ctx.lastContactAt,
      error: ctx.lastError,
      durationMs: 5,
    }),
    listApiResources: async (id, g) => ({
      contextId: id,
      generation: g,
      scope: { kind: 'clusterScoped' },
      state: offline ? 'offline' : 'live',
      data: offline ? null : [],
      lastSuccessAt: ctx.lastContactAt,
      error: ctx.lastError,
      durationMs: 5,
    }),
    listResources: async (id, g, plural, _av, scope: NamespaceScope) => {
      if (offline) {
        return {
          contextId: id,
          generation: g,
          scope,
          state: 'offline',
          data: null,
          lastSuccessAt: ctx.lastContactAt,
          error: ctx.lastError,
          durationMs: 5,
        };
      }
      const list =
        plural === 'pods'
          ? pods.filter(
              (p) => scope.kind !== 'single' || p.resourceRef.namespace === scope.namespace,
            )
          : [];
      return {
        contextId: id,
        generation: g,
        scope,
        state: 'live',
        data: list,
        lastSuccessAt: ctx.lastContactAt,
        error: null,
        durationMs: 6,
      };
    },
    getResourceDetail: async (target, g): Promise<ScopedResponse<ResourceDetail>> => {
      const found = pods.find((p) => p.resourceRef.uid === target.uid) ?? pods[0]!;
      return {
        contextId: target.contextId,
        generation: g,
        scope: { kind: 'single', namespace: target.namespace ?? 'default' },
        state: 'live',
        data: {
          summary: found,
          yaml: `kind: Pod\nmetadata:\n  name: ${found.resourceRef.name}\n`,
          conditions: [],
          events: [],
          eventsError: null,
          secretKeys: null,
          configData: null,
          metricsNote: 'Metrics unavailable',
          usesGpu: false,
        },
        lastSuccessAt: ctx.lastContactAt,
        error: null,
        durationMs: 4,
      };
    },
    revealSecret: async () => 'demo',
    listEvents: async (id, g, scope) => ({
      contextId: id,
      generation: g,
      scope,
      state: offline ? 'offline' : 'live',
      data: offline ? null : [],
      lastSuccessAt: ctx.lastContactAt,
      error: ctx.lastError,
      durationMs: 3,
    }),
    listHelmReleases: async (id, g, scope) => ({
      contextId: id,
      generation: g,
      scope,
      state: 'unauthorized',
      data: null,
      lastSuccessAt: ctx.lastContactAt,
      error: {
        code: 'FORBIDDEN',
        message: '403 Forbidden listing Helm Secrets',
        httpStatus: 403,
        retryable: false,
        nextStep: 'Inspect Access/RBAC',
        correlationId: 'c1',
      },
      durationMs: 3,
    }),
    listHelmRevisions: async () => [],
    diffHelmRevisions: async () => ({
      releaseName: 'demo',
      namespace: 'default',
      fromRevision: 1,
      toRevision: 2,
      fromChartVersion: '1.0.0',
      toChartVersion: '1.1.0',
      fromAppVersion: '1.0.0',
      toAppVersion: '1.1.0',
      valuesDiff: [],
      resourceDiffs: [],
      secretsRedactedCount: 0,
    }),
    getHomeOverview: async (id): Promise<HomeOverview> => ({
      contextId: id,
      contextName: ctx.name,
      isDemo: false,
      kubernetesVersion: ctx.kubernetesVersion,
      connectionState: offline ? 'offline' : 'live',
      lastContactAt: ctx.lastContactAt,
      nodesState: offline ? 'offline' : 'live',
      nodesTotal: offline ? null : 2,
      nodesReady: offline ? null : 2,
      podsState: offline ? 'offline' : 'live',
      podsTotal: offline ? null : 2,
      podsRunning: offline ? null : 2,
      podsFailing: offline ? null : 0,
      podsPending: offline ? null : 0,
      workloadsState: offline ? 'offline' : 'live',
      workloadsTotal: offline ? null : 1,
      workloadsDegraded: offline ? null : 0,
      eventsState: offline ? 'offline' : 'live',
      warningEvents: [],
      recentActivity: [],
      incidentCount: offline ? null : 0,
      hygieneCount: offline ? null : 0,
      topIncidents: [],
      incidentsUnread: [],
      gpus: null,
    }),
    getDependencyGraph: async (id, g, scope) => ({
      contextId: id,
      generation: g,
      scope,
      state: 'live',
      data: { contextId: id, scope, nodes: [], edges: [], unread: [], layoutMs: 1 },
      lastSuccessAt: ctx.lastContactAt,
      error: null,
      durationMs: 2,
    }),
    getGpuDetails: async (target, generation) => ({
      contextId: target.contextId,
      generation,
      scope: { kind: 'allNamespaces' },
      state: 'live',
      data: { node: null, pod: null, unread: [] },
      lastSuccessAt: null,
      error: null,
      durationMs: 1,
    }),
    getGpuLive: async (contextId, generation) => ({
      contextId,
      generation,
      scope: { kind: 'allNamespaces' },
      state: 'live',
      data: { enabled: false, nodes: [] },
      lastSuccessAt: null,
      error: null,
      durationMs: 1,
    }),
    setGpuLive: async () => {},
    getGpuOverview: async (id, g, scope) => ({
      contextId: id,
      generation: g,
      scope,
      state: 'live',
      data: {
        totals: null,
        nodes: [],
        waiting: [],
        workloads: [],
        queues: [],
        queued: [],
        podsComplete: true,
        servicesComplete: true,
        unread: [],
      },
      lastSuccessAt: null,
      error: null,
      durationMs: 2,
    }),
    getIncidents: async (id, g, scope) => ({
      contextId: id,
      generation: g,
      scope,
      state: 'live',
      data: { findings: [], unread: [] },
      lastSuccessAt: ctx.lastContactAt,
      error: null,
      durationMs: 2,
    }),
    checkRbac: async (request) => ({
      request,
      verdict: { status: 'allowed' },
      checkedAt: new Date().toISOString(),
    }),
    setWriteMode: async (contextId, enabled, reason) => {
      writeEnabled = enabled;
      return {
        contextId,
        enabled: writeEnabled,
        enabledAt: enabled ? new Date().toISOString() : null,
        expiresAt: null,
        reason,
      };
    },
    getWriteMode: async (contextId) => ({
      contextId,
      enabled: writeEnabled,
      enabledAt: null,
      expiresAt: null,
      reason: null,
    }),
    getBlastRadius: async () => null,
    simulateChange: async () => ({ facts: [], warnings: [], affected: [], unread: [], namespace: null }),
    previewMutation: async (req) => ({
      previewId: 'p1',
      contextId: req.contextId,
      target: req.target,
      mutationKind: req.mutationKind,
      summary: 'Preview',
      impactLines: ['Impact'],
      diffLines: [],
      dryRunPassed: true,
      dryRunMessage: 'Passed',
      rbacVerdict: { status: 'allowed' },
      writeModeActive: writeEnabled,
      isNoop: false,
      requiresTypedConfirmation: false,
      blockedReason: writeEnabled ? null : 'Read-Only mode is active.',
      canExecute: writeEnabled,
    }),
    executeMutation: async () => ({
      activityId: 'a1',
      succeeded: true,
      message: 'Applied',
      error: null,
      updatedResourceVersion: '12',
    }),
    fetchPodLogs: async () => [],
    startLogStream: async () => 'stream-1',
    stopLogStream: async () => {},
    execPodCommand: async () => 'ok',
    startPortForward: async () => ({
      id: 'pf1',
      contextId: ctx.id,
      namespace: 'payments',
      podName: 'checkout-api-0',
      remotePort: 8080,
      localPort: 18080,
      bindAddress: '127.0.0.1:18080',
      active: true,
      startedAt: new Date().toISOString(),
    }),
    stopPortForward: async () => {},
    listPortForwards: async () => [],
    searchPalette: async () => [],
    listActivity: async () => [],
    listProjects: async () => [],
    saveProject: async (p) => p,
    deleteProject: async () => {},
    loadPreferences: async () => prefs,
    savePreferences: async (p) => p,
    getDiagnosticsReport: async () => ({
      appName: 'WackOps',
      appVersion: '0.1.0',
      osInfo: 'windows x86_64',
      kubectlDependencyRequired: false,
      kubeconfigSources: ['~/.kube/config'],
      activeContexts: 1,
      logDir: 'C:\\Users\\test\\AppData\\Local\\WackOps\\logs',
      dataDir: 'C:\\Users\\test\\AppData\\Roaming\\WackOps',
      recentLogs: [],
    }),
    exportDiagnosticsBundle: async () => 'C:\\temp\\diag.zip',
    getAiSettings: async () => ({
      enabled: false,
      defaultProfileId: null,
      includeEventsByDefault: true,
      includeLogsByDefault: true,
      includeYamlByDefault: true,
      includeTopologyByDefault: true,
      maxContextTokens: 8192,
      defaultLogTailLines: 80,
      defaultMaxEvents: 20,
      defaultContextPolicy: 'ask',
      scrubNetworkAndPii: false,
      extraRedactedPrefixes: [],
    }),
    saveAiSettings: async (s) => s,
    listAiProfiles: async () => [],
    saveAiProfile: async (p) => ({
      id: p.id ?? 'p-1',
      name: p.name,
      preset: p.preset,
      baseUrl: p.baseUrl,
      endpointClass: 'loopback',
      model: p.model,
      authMode: p.authMode,
      proxyMode: p.proxyMode,
      structuredOutputMode: p.structuredOutputMode,
      caCertPath: p.caCertPath,
      allowInsecureLanHttp: p.allowInsecureLanHttp,
      firstByteTimeoutSecs: p.firstByteTimeoutSecs,
      maxOutputTokens: p.maxOutputTokens,
      temperature: p.temperature,
      isDefault: p.isDefault,
      hasApiKey: false,
      keyLast4: null,
      keyUpdatedAt: null,
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    }),
    deleteAiProfile: async () => {},
    setAiProfileSecret: async () => {
      throw new Error('not mocked');
    },
    clearAiProfileSecret: async () => {
      throw new Error('not mocked');
    },
    listAiContextPolicies: async () => [],
    setAiContextPolicy: async (contextId, policy, scrubNetworkAndPiiOverride) => ({
      contextId,
      policy,
      scrubNetworkAndPiiOverride,
      updatedAt: new Date().toISOString(),
    }),
    testAiConnection: async () => ({
      state: 'live',
      endpointClass: 'loopback',
      normalizedBaseUrl: 'http://127.0.0.1:11434/v1',
      resolvedHost: '127.0.0.1',
      modelChecked: 'qwen2.5',
      modelsEndpointSupported: true,
      chatProbeOk: true,
      latencyMs: 12,
      message: 'Connected',
      error: null,
    }),
    listAiModels: async () => ({
      state: 'live',
      models: [],
      manualOverrideRecommended: true,
      note: null,
      error: null,
      durationMs: 5,
    }),
    prepareAiPrompt: async () => {
      throw new Error('AI disabled in mock');
    },
    sendAiPrompt: async () => 'ai-stream-1',
    cancelAiAnalysis: async () => {},
  };
}

afterEach(() => {
  window.localStorage?.clear();
  resetApiClient();
});

const ALL_NAMESPACES: NamespaceScope = { kind: 'allNamespaces' };
const DENIAL: ExternalRbacDenialTrigger = { seq: 1, verb: 'get', group: '', resource: 'pods', namespace: null, reason: '' };

describe('WackOps UI truthfulness and safety invariants', () => {
  it('renders the product name, defaults to Read-Only, and never shows 0 when offline', async () => {
    setApiClientForTesting(buildMockApi({ offline: true }));
    render(<App />);

    expect(screen.getAllByText('WackOps').length).toBeGreaterThanOrEqual(1);
    expect(screen.getByRole('button', { name: /Minimize window/i })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Maximize window/i })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Close window/i })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Read-Only/i })).toBeInTheDocument();

    await waitFor(() => {
      expect(screen.getByText(/Cluster unreachable \(Offline\)/i)).toBeInTheDocument();
    });
    // Offline Home KPIs must show -- instead of misleading 0
    expect(screen.getAllByText('--').length).toBeGreaterThanOrEqual(2);
  });

  it('keeps the window layout that was saved before the product was renamed', async () => {
    window.localStorage.setItem('isakoso.railCollapsed', 'true');
    setApiClientForTesting(buildMockApi({ offline: false }));
    const { unmount } = render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /Expand sidebar/i }));
    unmount();

    // A later choice wins over the old one
    render(<App />);
    expect(await screen.findByRole('button', { name: /Fold sidebar/i })).toBeInTheDocument();
  });

  it('says in every view that nothing is saved if the database cannot be opened', async () => {
    const api = buildMockApi({ offline: false });
    api.getStorageProblem = async () => ({ reason: 'file is not a database', databasePath: 'C:\\data\\wackops.db' });
    setApiClientForTesting(api);
    render(<App />);
    expect(await screen.findByText('Nothing is saved in this session.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /^Settings/ }));
    fireEvent.change(await screen.findByLabelText(/Additional kubeconfig file paths/i), {
      target: { value: '/other/kubeconfig' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Save preferences/i }));
    expect(await screen.findByText('Preferences changed for this session only')).toBeInTheDocument();
    expect(screen.queryByText('Preferences saved')).not.toBeInTheDocument();
    expect(screen.getByText('C:\\data\\wackops.db')).toBeInTheDocument();
    expect(screen.getByText('file is not a database')).toBeInTheDocument();
    expect(screen.getByText(/Do not delete or move the database/)).toBeInTheDocument();
  });

  it('reads the numbers of the sidebar again after a sync on another page', async () => {
    const api = buildMockApi({ offline: false });
    const { getHomeOverview } = api;
    let podsTotal = 4;
    let fails = false;
    const overview = vi.fn(async (...args: Parameters<WackOpsApi['getHomeOverview']>) => {
      const found = podsTotal;
      if (fails) throw new Error('timeout');
      return { ...(await getHomeOverview(...args)), podsTotal: found };
    });
    api.getHomeOverview = overview;
    setApiClientForTesting(api);
    render(<App />);
    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    const sync = () => fireEvent.click(screen.getByRole('button', { name: /^Sync/ }));
    await nav.findByRole('button', { name: 'Pods, 4' });

    podsTotal = 9;
    const reads = overview.mock.calls.length;
    fireEvent.click(nav.getByRole('button', { name: /^Events/ }));
    fireEvent.click(nav.getByRole('button', { name: /^Helm/ }));
    expect(overview).toHaveBeenCalledTimes(reads);
    sync();
    expect(await nav.findByRole('button', { name: 'Pods, 9' })).toBeInTheDocument();
    expect(overview).toHaveBeenCalledTimes(reads + 1);

    // An old number would look like a current one
    fails = true;
    sync();
    expect(await nav.findByRole('button', { name: 'Pods' })).toBeInTheDocument();
    fails = false;
    fireEvent.click(nav.getByRole('button', { name: /^Events/ }));
    expect(await nav.findByRole('button', { name: 'Pods, 9' })).toBeInTheDocument();
  });

  it('shows the numbers of the chosen namespace in the sidebar, also if an older answer comes later', async () => {
    const api = buildMockApi({ offline: false });
    const { getHomeOverview } = api;
    const late: Array<() => void> = [];
    let waits = false;
    let fails = false;
    const overview = vi.fn(async (...args: Parameters<WackOpsApi['getHomeOverview']>) => {
      const podsTotal = args[2].kind === 'single' ? 2 : 7;
      if (waits && podsTotal === 2) {
        await new Promise<void>((resolve) => late.push(resolve));
        if (fails) throw new Error('timeout');
      }
      return { ...(await getHomeOverview(...args)), podsTotal };
    });
    api.getHomeOverview = overview;
    setApiClientForTesting(api);
    render(<App />);
    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    const choose = async (name: RegExp) => {
      fireEvent.click(screen.getByRole('button', { name: /^Namespace scope|^ns:/ }));
      fireEvent.click((await screen.findAllByRole('option', { name }))[0]!);
    };
    await nav.findByRole('button', { name: 'Pods, 7' });
    const reads = overview.mock.calls.length;
    fireEvent.click(screen.getByRole('button', { name: /^Sync/ }));
    await waitFor(() => expect(overview).toHaveBeenCalledTimes(reads + 1));

    fireEvent.click(nav.getByRole('button', { name: /^Events/ }));
    await choose(/payments/);
    expect(await nav.findByRole('button', { name: 'Pods, 2' })).toBeInTheDocument();
    waits = true;
    fireEvent.click(screen.getByRole('button', { name: /^Sync/ }));
    await waitFor(() => expect(late).toHaveLength(1));
    await choose(/All namespaces/);
    await nav.findByRole('button', { name: 'Pods, 7' });
    await act(async () => late.forEach((answer) => answer()));
    expect(nav.getByRole('button', { name: 'Pods, 7' })).toBeInTheDocument();

    // The namespace that is chosen already
    await choose(/All namespaces/);
    expect(nav.getByRole('button', { name: 'Pods, 7' })).toBeInTheDocument();

    // The same with an older read that fails
    late.length = 0;
    fails = true;
    await choose(/payments/);
    await waitFor(() => expect(late.length).toBeGreaterThan(0));
    await choose(/All namespaces/);
    await nav.findByRole('button', { name: 'Pods, 7' });
    // All newer reads are done, so none of them can repair the numbers later
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    await act(async () => late.forEach((answer) => answer()));
    expect(nav.getByRole('button', { name: 'Pods, 7' })).toBeInTheDocument();
  });

  it('does not read the numbers of the cluster that is left behind', async () => {
    const api = buildMockApi({ offline: false });
    const [first] = await api.listContexts();
    const second = { ...first!, id: 'second', name: 'second' };
    api.listContexts = async () => [first!, second];
    const { getHomeOverview, syncContext } = api;
    api.selectContext = async (id) => [
      id === 'second' ? 20 : 2,
      id === 'second' ? second : first!,
      { contextId: id, enabled: false, enabledAt: null, expiresAt: null, reason: null },
    ];
    api.syncContext = async (id) => ({ ...(await syncContext(id)), data: id === 'second' ? second : first! });
    const overview = vi.fn(getHomeOverview);
    api.getHomeOverview = overview;
    api.listProjects = async () => [
      {
        id: 'shop',
        name: 'Shop',
        description: '',
        contextIds: [first!.id],
        namespaces: ['payments'],
        labelSelector: null,
        createdAt: '2026-01-01T00:00:00Z',
      },
    ];
    setApiClientForTesting(api);
    render(<App />);
    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    await nav.findByRole('button', { name: /^Pods, / });
    fireEvent.click(nav.getByRole('button', { name: /^Events/ }));
    fireEvent.click(screen.getByRole('button', { name: /^ns:/ }));
    fireEvent.click(await screen.findByRole('option', { name: /payments/ }));
    await nav.findByRole('button', { name: /^Pods, / });

    overview.mockClear();
    fireEvent.click(screen.getByTitle(`Context: ${first!.name}`));
    fireEvent.click(await screen.findByRole('option', { name: /second/ }));
    await nav.findByRole('button', { name: /^Pods, / });
    expect(overview.mock.calls.map(([id]) => id)).not.toContain(first!.id);

    // A project of another cluster opens its namespace, also if that is the one from before
    fireEvent.click(screen.getByRole('button', { name: /^ns:/ }));
    fireEvent.click((await screen.findAllByRole('option', { name: /payments/ }))[0]!);
    fireEvent.click(nav.getByRole('button', { name: /^Projects/ }));
    fireEvent.click(await screen.findByRole('button', { name: 'Open ns: payments' }));
    await screen.findByTitle(`Context: ${first!.name}`);
    await waitFor(() => expect(nav.getByRole('button', { name: /^Pods, / })).toHaveAttribute('aria-current', 'page'));
    expect(screen.getByTitle(/^Namespace scope: /)).toHaveTextContent('payments');
  });

  it('says on the map which kinds could not be read', async () => {
    const api = buildMockApi({ offline: false });
    const liveGraph = api.getDependencyGraph;
    let kinds = ['secrets', 'nodes'];
    let nodes: GraphNode[] = [];
    Object.assign(api, {
      getDependencyGraph: async (...args: Parameters<WackOpsApi['getDependencyGraph']>) => {
        const answer = await liveGraph(...args);
        const unread = kinds.map((resource) => ({
          resource,
          error: { code: 'FORBIDDEN', message: `No right to list ${resource}`, retryable: false },
        }));
        return { ...answer, data: { ...answer.data!, unread, nodes } };
      },
    });
    setApiClientForTesting(api);
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /^Dependency Map/ }));
    const note = await screen.findByText(/Objects and connections may be missing or out of date/);
    const banner = note.closest<HTMLElement>('[role="status"]')!;
    expect(banner).toHaveTextContent('secrets: No right to list secrets');
    expect(banner).toHaveTextContent('nodes: No right to list nodes');
    expect(banner.querySelector('details')).toBeNull();
    expect(screen.getByText(/found no resources in this scope, but it could not read everything/)).toBeInTheDocument();

    // Many kinds take one line until somebody wants the reasons
    kinds = ['nodes', 'pods', 'services', 'jobs'];
    fireEvent.click(screen.getByRole('button', { name: /Refresh|Reload/ }));
    await screen.findByText(/Could not read: nodes, pods, services, jobs\./);
    const summary = screen.getByText('Show the reasons');
    expect(summary.closest('details')).not.toHaveAttribute('open');
    expect(summary.closest('details')).toHaveTextContent('jobs: No right to list jobs');

    kinds = [];
    fireEvent.click(screen.getByRole('button', { name: /Refresh|Reload/ }));
    expect(await screen.findByText('Zero resources found in this scope.')).toBeInTheDocument();
    expect(screen.queryByText(/may be missing or out of date/)).not.toBeInTheDocument();

    // Nothing found is not the same as nothing there
    nodes = [
      { uid: 's', kind: 'Service', name: 'web', namespace: 'shop', health: 'healthy', statusLabel: 'Active', x: 0, y: 0 },
    ];
    fireEvent.click(screen.getByRole('button', { name: /Refresh|Reload/ }));
    await screen.findByRole('button', { name: /^Service web in shop/ });
    fireEvent.change(screen.getByLabelText('Filter graph nodes'), { target: { value: 'nothing' } });
    expect(screen.getByText('Try another search, kind or namespace.')).toBeInTheDocument();
  });

  it('asks about the blast radius of a mapped resource together with its connections', async () => {
    const api = buildMockApi({ offline: false });
    const settings = await api.getAiSettings();
    const profile = await api.saveAiProfile({ name: 'Local', model: 'm' } as Parameters<WackOpsApi['saveAiProfile']>[0]);
    const emptyGraph = api.getDependencyGraph;
    const node = { namespace: 'payments', health: 'danger' as const, statusLabel: 'Down', x: 0, y: 0 };
    const prepareAiPrompt = vi.fn(async (_req: PrepareAiPromptRequest) => new Promise<never>(() => {}));
    Object.assign(api, {
      getAiSettings: async () => ({ ...settings, enabled: true }),
      listAiProfiles: async () => [profile],
      prepareAiPrompt,
      getDependencyGraph: async (...args: Parameters<WackOpsApi['getDependencyGraph']>) => {
        const answer = await emptyGraph(...args);
        const nodes = [
          { ...node, uid: 'svc', kind: 'Service', name: 'checkout' },
          { ...node, uid: 'ing', kind: 'Ingress', name: 'shop' },
        ];
        const edges = [
          {
            id: 'e',
            sourceUid: 'ing',
            targetUid: 'svc',
            sourceLabel: 'Ingress/shop',
            targetLabel: 'Service/checkout',
            sourceKind: 'Ingress',
            targetKind: 'Service',
            edgeKind: 'ingressBackend' as const,
            provenanceField: 'spec.rules',
            provenanceDetail: 'checkout:80',
          },
        ];
        return { ...answer, data: { ...answer.data!, nodes, edges } };
      },
    });
    setApiClientForTesting(api);
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /^Dependency Map/ }));
    fireEvent.click(await screen.findByRole('button', { name: /^Service checkout in payments/ }));
    fireEvent.click(await screen.findByRole('button', { name: 'Analyze Blast Radius' }));
    await waitFor(() => expect(prepareAiPrompt).toHaveBeenCalledTimes(1));
    const asked = prepareAiPrompt.mock.calls[0]![0];
    expect(asked.taskKind).toBe('analyzeBlastRadius');
    expect(asked.attachments).toContainEqual(
      expect.objectContaining({ kind: 'topologyNeighborhood', upstream: [expect.objectContaining({ id: 'e' })] }),
    );
  });

  it('checks the cluster from Home with one click, and not again when Incident Lens is opened later', async () => {
    const api = buildMockApi({ offline: false });
    const settings = await api.getAiSettings();
    const profile = await api.saveAiProfile({ name: 'Local', model: 'm' } as Parameters<WackOpsApi['saveAiProfile']>[0]);
    const { getIncidents } = api;
    let loaded = () => {};
    const prepareAiPrompt = vi.fn(async (_req: PrepareAiPromptRequest) => new Promise<never>(() => {}));
    Object.assign(api, {
      getAiSettings: async () => ({ ...settings, enabled: true }),
      listAiProfiles: async () => [profile],
      prepareAiPrompt,
      getIncidents: async (...args: Parameters<WackOpsApi['getIncidents']>) => {
        await new Promise<void>((resolve) => (loaded = resolve));
        return getIncidents(...args);
      },
    });
    setApiClientForTesting(api);
    render(<App />);
    const go = (name: string | RegExp) => fireEvent.click(screen.getByRole('button', { name }));
    await screen.findByRole('button', { name: 'Check Cluster' });
    go('Check Cluster');
    await screen.findByRole('button', { name: /Re-analyze/ });
    expect(prepareAiPrompt).not.toHaveBeenCalled();
    await act(async () => loaded());
    await waitFor(() => expect(prepareAiPrompt).toHaveBeenCalledTimes(1));
    expect(prepareAiPrompt.mock.calls[0]![0]).toMatchObject({ taskKind: 'checkCluster' });

    for (const leaveEarly of [false, true]) {
      go(/^Home/);
      if (leaveEarly) {
        await screen.findByRole('button', { name: 'Check Cluster' });
        go('Check Cluster');
        go(/^Home/);
      }
      fireEvent.click(screen.getAllByRole('button', { name: /^Incident Lens/ })[0]!);
      await act(async () => loaded());
      await screen.findByRole('button', { name: 'Check Cluster' });
      expect(prepareAiPrompt).toHaveBeenCalledTimes(1);
    }
  });

  it('offers the check-up on Home only with contact to the cluster, and names its scope', async () => {
    const show = async (api: WackOpsApi, scope: NamespaceScope) => {
      cleanup();
      setApiClientForTesting(api);
      const noop = () => {};
      const context = (await api.listContexts())[0]!;
      const onFreshness = vi.fn();
      render(
        <HomeView
          context={context}
          generation={1}
          scope={scope}
          syncing={false}
          onNavigate={noop}
          onSync={noop}
          onEnableDemo={noop}
          onSelectResource={noop}
          onCheckCluster={noop}
          onFreshness={onFreshness}
        />,
      );
      await waitFor(() => expect(onFreshness).toHaveBeenCalled());
    };
    await show(buildMockApi(), { kind: 'allNamespaces' });
    await screen.findByRole('button', { name: 'Check Cluster' });
    await show(buildMockApi(), { kind: 'single', namespace: 'payments' });
    await screen.findByRole('button', { name: 'Check Namespace' });
    await show(buildMockApi({ offline: true }), { kind: 'allNamespaces' });
    expect(screen.queryByRole('button', { name: /^Check / })).not.toBeInTheDocument();
  });

  it('asks about a denied request once, and not again when the RBAC view is opened later', async () => {
    const api = buildMockApi({ offline: false });
    const settings = await api.getAiSettings();
    const profile = await api.saveAiProfile({ name: 'Local', model: 'm' } as Parameters<WackOpsApi['saveAiProfile']>[0]);
    const { listResources } = api;
    const prepareAiPrompt = vi.fn(async (_req: PrepareAiPromptRequest) => new Promise<never>(() => {}));
    Object.assign(api, {
      getAiSettings: async () => ({ ...settings, enabled: true }),
      listAiProfiles: async () => [profile],
      prepareAiPrompt,
      listResources: async (...args: Parameters<WackOpsApi['listResources']>) => ({
        ...(await listResources(...args)),
        state: 'unauthorized',
        data: null,
        error: {
          code: 'FORBIDDEN',
          message: 'pods is forbidden',
          httpStatus: 403,
          retryable: false,
          nextStep: null,
          correlationId: 'c',
        },
      }),
    });
    setApiClientForTesting(api);
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /^Pods/ }));
    fireEvent.click(await screen.findByRole('button', { name: /Explain/ }));
    await waitFor(() => expect(prepareAiPrompt).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByRole('button', { name: /^Help/ }));
    fireEvent.click(screen.getByRole('button', { name: /^Access \/ RBAC/ }));
    await act(async () => {});
    expect(prepareAiPrompt).toHaveBeenCalledTimes(1);
  });

  it('asks who can do what in the namespace that is named', async () => {
    const api = buildMockApi({ offline: false });
    const prepareAiPrompt = vi.fn(async (_req: PrepareAiPromptRequest) => {
      throw new Error('no provider');
    });
    setApiClientForTesting({ ...api, prepareAiPrompt });
    const noop = () => {};
    const view = (aiAvailability: 'ready' | 'unconfigured', externalDenial: ExternalRbacDenialTrigger | null = null) => (
      <RbacView
        context={{ id: 'ctx-1' } as ContextInfo}
        generation={1}
        scope={{ kind: 'allNamespaces' }}
        writeModeActive={false}
        selectedUid={null}
        density="comfortable"
        aiAvailability={aiAvailability}
        externalDenial={externalDenial}
        onSelectResource={noop}
        onPreviewMutation={noop}
        onOpenDiagnostics={noop}
      />
    );
    const { rerender } = render(view('unconfigured'));
    expect(screen.queryByRole('button', { name: /^Who can do what/ })).not.toBeInTheDocument();
    rerender(view('ready'));
    expect(screen.getByRole('button', { name: 'Who can do what in a namespace?' })).toBeDisabled();
    fireEvent.change(screen.getByLabelText('Namespace'), { target: { value: ' argocd ' } });
    fireEvent.click(screen.getByRole('button', { name: 'Who can do what in argocd?' }));
    await waitFor(() => expect(prepareAiPrompt).toHaveBeenCalledTimes(1));
    expect(prepareAiPrompt.mock.lastCall![0]).toMatchObject({
      taskKind: 'askQuestion',
      userPrompt: expect.stringContaining("in the namespace 'argocd'"),
      attachments: [{ kind: 'namespaceAccess', namespace: 'argocd' }],
    });
    expect(await screen.findByText('Access in namespace argocd')).toBeInTheDocument();
    rerender(view('ready', { seq: 1, verb: 'get', group: '', resource: 'pods', namespace: null, reason: '' }));
    expect(await screen.findByText('RBAC Least-Privilege Diagnosis: get pods in the whole cluster')).toBeInTheDocument();
    rerender(view('ready', { seq: 2, verb: 'list', group: '', resource: 'secrets', namespace: 'payments', reason: '' }));
    const title = 'RBAC Least-Privilege Diagnosis: list secrets in namespace payments';
    expect(await screen.findByText(title)).toBeInTheDocument();
  });

  it('keeps the title with its answer when another question is dropped', async () => {
    const api = buildMockApi({ offline: false });
    let release = (_: PreparedPromptManifest) => {};
    const manifest = { manifestId: 'm', generation: 1, egressPolicy: 'allow', attachments: [] } as unknown as PreparedPromptManifest;
    const prepareAiPrompt = vi
      .fn<WackOpsApi['prepareAiPrompt']>()
      .mockResolvedValueOnce(manifest)
      .mockImplementationOnce(() => new Promise((resolve) => (release = resolve)));
    const sendAiPrompt: WackOpsApi['sendAiPrompt'] = async (_id, onEvent) => {
      onEvent({ contextId: 'ctx-1', generation: 1, payload: { type: 'delta', text: 'You lack a Role.' } } as AiStreamEnvelope);
      onEvent({ contextId: 'ctx-1', generation: 1, payload: { type: 'cancelled', partialText: '' } } as AiStreamEnvelope);
      return 's';
    };
    setApiClientForTesting({ ...api, prepareAiPrompt, sendAiPrompt });
    const noop = () => {};
    render(
      <RbacView
        context={{ id: 'ctx-1' } as ContextInfo}
        generation={1}
        scope={ALL_NAMESPACES}
        writeModeActive={false}
        selectedUid={null}
        density="comfortable"
        aiAvailability="ready"
        externalDenial={DENIAL}
        onSelectResource={noop}
        onPreviewMutation={noop}
        onOpenDiagnostics={noop}
      />,
    );
    expect(await screen.findByText('You lack a Role.')).toBeInTheDocument();
    expect(screen.getByText('RBAC Least-Privilege Diagnosis: get pods in the whole cluster')).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText('Namespace'), { target: { value: 'shop' } });
    const ask = screen.getByRole('button', { name: 'Who can do what in shop?' });
    fireEvent.click(ask);
    expect(await screen.findByText('Reading what the answer needs...')).toBeInTheDocument();
    expect(ask).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(await screen.findByText('You lack a Role.')).toBeInTheDocument();
    expect(screen.getByText('RBAC Least-Privilege Diagnosis: get pods in the whole cluster')).toBeInTheDocument();
    expect(screen.queryByText('Reading what the answer needs...')).not.toBeInTheDocument();
    release(manifest);
    prepareAiPrompt.mockImplementationOnce(() => new Promise(() => {}));
    fireEvent.click(screen.getByRole('button', { name: 'Ask again' }));
    expect(await screen.findByText('Reading what the answer needs...')).toBeInTheDocument();
  });

  it('shows Access denied on Helm 403 instead of a misleading 0 releases', async () => {
    setApiClientForTesting(buildMockApi({ offline: false }));
    render(<App />);

    await waitFor(() => {
      expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0);
    });

    fireEvent.click(screen.getByRole('button', { name: /^Helm$/i }));
    await waitFor(() => {
      expect(screen.getByText(/Access denied \(401\/403\)/i)).toBeInTheDocument();
    });
    expect(screen.getByRole('heading', { name: /Helm Releases \(--\)/i })).toBeInTheDocument();
  });

  it('opens Write Mode confirmation modal before unlocking writes', async () => {
    setApiClientForTesting(buildMockApi({ offline: false }));
    render(<App />);

    await waitFor(() => {
      expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0);
    });

    fireEvent.click(screen.getByRole('button', { name: /Read-Only/i }));
    expect(screen.getByText(/Enable Write Mode for this context/i)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /^Enable Write Mode$/i }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /^Write Mode$/i })).toBeInTheDocument();
    });
  });

  it('blocks Pod Exec in Read-Only mode and enables it only after arming Write Mode', async () => {
    setApiClientForTesting(buildMockApi({ offline: false }));
    render(<App />);

    await waitFor(() => {
      expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0);
    });

    const nav = within(screen.getByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    await waitFor(() => {
      expect(screen.getByText('checkout-api-0')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText('checkout-api-0'));
    await waitFor(() => {
      expect(screen.getByRole('tab', { name: /Exec & Ports/i })).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('tab', { name: /Exec & Ports/i }));
    expect(screen.getByText(/Blocked in Read-Only mode/i)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /^Run$/i })).toBeDisabled();

    // Enable Write Mode -> Exec confirmation & Run become available
    fireEvent.click(screen.getByRole('button', { name: /Read-Only/i }));
    fireEvent.click(screen.getByRole('button', { name: /^Enable Write Mode$/i }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /^Write Mode/i })).toBeInTheDocument();
    });

    const checkbox = screen.getByRole('checkbox', { name: /Confirm running/i });
    expect(checkbox).not.toBeDisabled();
    fireEvent.click(checkbox);
    expect(screen.getByRole('button', { name: /^Run$/i })).not.toBeDisabled();
  });

  it('shows how the previous run of a running container ended', async () => {
    const base = buildMockApi({ offline: false });
    const { getResourceDetail } = base;
    base.getResourceDetail = async (target, generation) => {
      const response = await getResourceDetail(target, generation);
      const summary = response.data!.summary;
      const lastTermination = { reason: 'OOMKilled', exitCode: 137, finishedAt: '2026-01-02T00:00:00Z' };
      const containers = summary.containers.map((c) => ({ ...c, lastTermination }));
      return { ...response, data: { ...response.data!, summary: { ...summary, containers } } };
    };
    setApiClientForTesting(base);
    render(<App />);

    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    fireEvent.click(await screen.findByText('checkout-api-0'));
    expect(
      await screen.findByText('Previous run ended: OOMKilled (exit code 137), 2026-01-02 00:00:00 UTC'),
    ).toBeInTheDocument();
  });

  it('reads GPU details only for objects that have some', async () => {
    const base = buildMockApi({ offline: false });
    const { getResourceDetail, getGpuDetails } = base;
    let usesGpu = false;
    const loadGpus = vi.fn(async (...args: Parameters<typeof getGpuDetails>) => ({
      ...(await getGpuDetails(...args)),
      data: { node: null, pod: null, unread: [] },
    }));
    base.getGpuDetails = loadGpus;
    base.getResourceDetail = async (...args) => {
      const response = await getResourceDetail(...args);
      return { ...response, data: { ...response.data!, usesGpu } };
    };
    setApiClientForTesting(base);
    render(<App />);

    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    fireEvent.click(await screen.findByText('checkout-api-0'));
    await screen.findByText('Containers');
    expect(loadGpus).not.toHaveBeenCalled();
    usesGpu = true;
    fireEvent.click(screen.getByRole('button', { name: 'Refresh resource' }));
    await waitFor(() => expect(loadGpus).toHaveBeenCalledTimes(1));
  });

  it('offers a fresh preview after a change fails, and applies only that one', async () => {
    const api = buildMockApi({ offline: false });
    const mockPreview = api.previewMutation;
    let previews = 0;
    let refreshFails = false;
    let blocked = false;
    const executed: Array<string | null | undefined> = [];
    api.previewMutation = async (req) => {
      if (refreshFails) throw { message: 'Cluster unreachable' };
      previews += 1;
      return {
        ...(await mockPreview(req)),
        previewId: `p${previews}`,
        requiresTypedConfirmation: true,
        ...(blocked && { canExecute: false, blockedReason: 'Dry-run failed' }),
      };
    };
    api.executeMutation = async (req) => {
      executed.push(req.previewId);
      const succeeded = req.previewId === 'p3';
      return {
        activityId: 'a1',
        correlationId: 'c1',
        succeeded,
        message: succeeded ? 'Pod deleted' : 'Gateway timeout',
        error: succeeded
          ? null
          : { code: 'OUTCOME_UNKNOWN', message: 'Gateway timeout', httpStatus: 504, retryable: true, nextStep: null, correlationId: 'c1' },
        updatedResourceVersion: null,
      };
    };
    setApiClientForTesting(api);
    render(<App />);
    await waitFor(() => {
      expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0);
    });
    fireEvent.click(screen.getByRole('button', { name: /Read-Only/i }));
    fireEvent.click(screen.getByRole('button', { name: /^Enable Write Mode$/i }));
    await screen.findByRole('button', { name: /^Write Mode/i });

    const nav = within(screen.getByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    fireEvent.click(await screen.findByText('checkout-api-0'));
    fireEvent.click(await screen.findByRole('tab', { name: /^Actions/i }));
    fireEvent.click(await screen.findByRole('button', { name: /Preview delete/i }));

    const typeName = async () =>
      fireEvent.change(await screen.findByLabelText(/to confirm this change/i), {
        target: { value: 'checkout-api-0' },
      });
    const applyButton = () => screen.getByRole('button', { name: 'Delete resource' });
    const refresh = async () => fireEvent.click(await screen.findByRole('button', { name: 'Refresh preview' }));

    await typeName();
    fireEvent.click(applyButton());
    expect(await screen.findByText(/The change may have run/)).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus());
    expect(applyButton()).toBeDisabled();

    // A failed refresh must not bring the old preview back to life
    refreshFails = true;
    await refresh();
    expect(await screen.findByText(/Cluster unreachable/)).toBeInTheDocument();
    expect(applyButton()).toBeDisabled();

    // A refreshed preview can itself be blocked, and can be refreshed again
    refreshFails = false;
    blocked = true;
    await refresh();
    expect(await screen.findByText('Dry-run failed')).toBeInTheDocument();
    expect(applyButton()).toBeDisabled();
    await waitFor(() => expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus());

    blocked = false;
    await refresh();
    await waitFor(() => expect(screen.queryByText('Dry-run failed')).not.toBeInTheDocument());
    expect(applyButton()).toBeDisabled();
    await typeName();
    fireEvent.click(applyButton());
    expect(await screen.findByText('Pod deleted')).toBeInTheDocument();
    expect(executed).toEqual(['p1', 'p3']);
  });

  it('does not say that there are no log lines before it has read them', async () => {
    const api = buildMockApi({ offline: false });
    api.fetchPodLogs = () => new Promise(() => {});
    setApiClientForTesting(api);
    render(<App />);
    const seen: string[] = [];
    const observer = new MutationObserver(() => seen.push(document.body.textContent ?? ''));
    observer.observe(document.body, { childList: true, subtree: true, characterData: true });
    const nav = within(screen.getByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    fireEvent.click(await screen.findByRole('button', { name: /Open logs for checkout-api-0/i }));
    await screen.findByText(/Loading container logs/);
    observer.disconnect();
    expect(seen.filter((text) => /No log lines/.test(text))).toEqual([]);
  });

  it('shows why a log stream could not open instead of pretending to follow it', async () => {
    const api = buildMockApi({ offline: false });
    api.startLogStream = async (contextId, generation, _ns, podName, _c, _p, _t, _tail, onBatch) => {
      onBatch({
        streamId: 's1',
        contextId,
        generation,
        podName,
        containerName: 'api',
        lines: [],
        droppedCount: 0,
        ended: true,
        error: { code: 'FORBIDDEN', message: 'pods/log is forbidden', httpStatus: 403, retryable: false, nextStep: null, correlationId: 'c1' },
      });
      return 's1';
    };
    setApiClientForTesting(api);
    render(<App />);
    await waitFor(() => {
      expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0);
    });
    const nav = within(screen.getByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    fireEvent.click(await screen.findByRole('button', { name: /Open logs for checkout-api-0/i }));
    await screen.findByText(/No log lines/i);
    fireEvent.click(screen.getByRole('button', { name: /^Follow$/ }));

    expect(await screen.findByText('pods/log is forbidden')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /^Follow$/ })).toBeInTheDocument();
    expect(screen.queryByText(/Log stream ended/i)).not.toBeInTheDocument();
  });

  it('keeps the followed log lines when the first logs arrive late', async () => {
    const api = buildMockApi({ offline: false });
    const line = (seq: number, text: string) => ({ seq, timestamp: null, text });
    let answerFirstLoad: (lines: LogLine[]) => void = () => {};
    api.fetchPodLogs = () => new Promise((resolve) => (answerFirstLoad = resolve));
    api.startLogStream = async (contextId, generation, _ns, podName, _c, _p, _t, _tail, onBatch) => {
      onBatch({
        streamId: 's1',
        contextId,
        generation,
        podName,
        containerName: 'api',
        lines: [line(1, 'followed line')],
        droppedCount: 0,
        ended: false,
        error: null,
      });
      return 's1';
    };
    setApiClientForTesting(api);
    render(<App />);
    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    fireEvent.click(await screen.findByRole('button', { name: /Open logs for checkout-api-0/i }));
    await screen.findByText(/Loading container logs/i);
    fireEvent.click(screen.getByRole('button', { name: /^Follow$/ }));
    await screen.findByRole('button', { name: 'Pause' });

    await act(async () => answerFirstLoad([line(1, 'late line')]));
    expect(screen.getByText('followed line')).toBeInTheDocument();
    expect(screen.queryByText('late line')).not.toBeInTheDocument();
    expect(screen.queryByText(/Loading container logs/i)).not.toBeInTheDocument();
  });

  it('keeps the reason why following failed when the first logs arrive late', async () => {
    const api = buildMockApi({ offline: false });
    let answerFirstLoad: (lines: LogLine[]) => void = () => {};
    let failStart: (error: Error) => void = () => {};
    api.fetchPodLogs = () => new Promise((resolve) => (answerFirstLoad = resolve));
    api.startLogStream = () => new Promise((_, reject) => (failStart = reject));
    setApiClientForTesting(api);
    render(<App />);
    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    fireEvent.click(await screen.findByRole('button', { name: /Open logs for checkout-api-0/i }));
    await screen.findByText(/Loading container logs/i);
    await act(async () => fireEvent.click(screen.getByRole('button', { name: /^Follow$/ })));
    expect(screen.getByText(/Loading container logs/i)).toBeInTheDocument();

    await act(async () => failStart(new Error('pods/log is forbidden')));
    await act(async () => answerFirstLoad([{ seq: 1, timestamp: null, text: 'late line' }]));
    expect(screen.getByText(/pods\/log is forbidden/)).toBeInTheDocument();
    expect(screen.queryByText('late line')).not.toBeInTheDocument();
    expect(screen.queryByText(/Loading container logs/i)).not.toBeInTheDocument();
  });

  it('follows the logs also if Follow is clicked in the moment it appears', async () => {
    const api = buildMockApi({ offline: false });
    api.startLogStream = async () => 's1';
    const stopLogStream = vi.fn(async () => {});
    api.stopLogStream = stopLogStream;
    const { getResourceDetail } = api;
    api.getResourceDetail = async (...args) => {
      await new Promise((resolve) => setTimeout(resolve, 20));
      return getResourceDetail(...args);
    };
    setApiClientForTesting(api);
    render(<App />);
    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    const openLogs = await screen.findByRole('button', { name: /Open logs for checkout-api-0/i });
    const observer = new MutationObserver(() => {
      const follow = [...document.querySelectorAll('button')].find((b) => b.textContent === 'Follow');
      if (!follow) return;
      observer.disconnect();
      follow.click();
    });
    observer.observe(document.body, { childList: true, subtree: true });
    fireEvent.click(openLogs);
    await screen.findByRole('button', { name: 'Pause' });
    await act(async () => {});
    expect(screen.getByRole('button', { name: 'Pause' })).toBeInTheDocument();
    expect(stopLogStream).not.toHaveBeenCalled();
  });

  it('starts one stream when Follow is clicked twice', async () => {
    const api = buildMockApi({ offline: false });
    const open = new Set<string>();
    let started = 0;
    api.startLogStream = async () => {
      const id = `s${++started}`;
      open.add(id);
      return id;
    };
    api.stopLogStream = async (id) => {
      open.delete(id);
    };
    setApiClientForTesting(api);
    render(<App />);
    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    fireEvent.click(await screen.findByRole('button', { name: /Open logs for checkout-api-0/i }));
    const follow = await screen.findByRole('button', { name: /^Follow$/ });
    await act(async () => {
      fireEvent.click(follow);
      fireEvent.click(follow);
    });
    expect(await screen.findByRole('button', { name: 'Pause' })).toBeInTheDocument();
    expect([started, open.size]).toEqual([1, 1]);
  });

  it('closes a pinned inspector when saving settings removes its context', async () => {
    const api = buildMockApi({ offline: false });
    const contexts = await api.listContexts();
    setApiClientForTesting(api);
    render(<App />);
    await waitFor(() => {
      expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0);
    });
    const nav = within(screen.getByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    fireEvent.click(await screen.findByRole('button', { name: /Open logs for checkout-api-0/i }));
    fireEvent.click(await screen.findByRole('button', { name: 'Pin inspector' }));
    fireEvent.click(nav.getByRole('button', { name: /^Settings\b/i }));

    fireEvent.change(await screen.findByLabelText(/Additional kubeconfig file paths/i), {
      target: { value: '/other/kubeconfig' },
    });
    expect(screen.getByRole('button', { name: 'Unpin inspector' })).toBeInTheDocument();

    api.listContexts = async () => contexts.filter((c) => c.id !== 'test-ctx-a');
    fireEvent.click(screen.getByRole('button', { name: /Save preferences/i }));
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Unpin inspector' })).not.toBeInTheDocument();
    });
  });

  it('excludes Succeeded pods from Running filter and updates accessible table name across routes', async () => {
    const base = buildMockApi({ offline: false });
    const succeededPod: ResourceSummary = {
      resourceRef: {
        contextId: 'test-ctx-a',
        apiVersion: 'v1',
        kind: 'Pod',
        plural: 'pods',
        namespace: 'payments',
        name: 'sync-job-done-0',
        uid: 'uid-pod-succeeded',
        resourceVersion: '12',
      },
      statusLabel: 'Succeeded',
      health: 'info',
      createdAt: new Date().toISOString(),
      ageSeconds: 400,
      labels: {},
      annotations: {},
      ownerRefs: [],
      summaryFields: { Ready: '0/1', Restarts: '0' },
      replicasDesired: 1,
      replicasReady: 0,
      replicasAvailable: 0,
      replicasUpdated: 0,
      restarts: 0,
      nodeName: 'wk-1',
      podIp: '10.42.0.9',
      containers: [],
      selector: {},
      configRefs: [],
      ingressBackends: [],
    };
    const origList = base.listResources;
    base.listActivity = async () => [
      {
        id: 'act-older',
        timestamp: '2026-12-31T02:29:38.123456Z',
        contextId: 'test-ctx-a',
        namespace: 'payments',
        kind: 'Pod',
        name: 'checkout-api-0',
        action: 'Exec',
        summary: 'Exec id',
        outcome: 'succeeded',
        errorMessage: null,
        correlationId: '99387f1c-0000',
      },
      {
        id: 'act-newer',
        timestamp: '2026-12-31T02:29:38.200Z',
        contextId: 'test-ctx-a',
        namespace: 'payments',
        kind: 'Pod',
        name: 'prom-0',
        action: 'Delete',
        summary: 'Delete pod',
        outcome: 'blocked',
        errorMessage: null,
        correlationId: 'f2536127-0000',
      },
    ];
    base.listResources = async (id, g, plural, av, scope) => {
      const res = await origList(id, g, plural, av, scope);
      if (plural === 'pods' && res.data) {
        return { ...res, data: [...res.data, succeededPod] };
      }
      if (plural === 'deployments') {
        return {
          ...res,
          data: [
            {
              ...succeededPod,
              resourceRef: {
                contextId: 'test-ctx-a',
                apiVersion: 'apps/v1',
                kind: 'Deployment',
                plural: 'deployments',
                namespace: 'payments',
                name: 'litellm',
                uid: 'uid-dep-litellm',
                resourceVersion: '15',
              },
              statusLabel: 'Healthy',
              health: 'healthy',
              replicasDesired: 1,
              replicasReady: 1,
            },
          ],
        };
      }
      return res;
    };

    setApiClientForTesting(base);
    render(<App />);

    await waitFor(() => {
      expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0);
    });

    const nav = within(screen.getByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    await waitFor(() => {
      expect(screen.getByText('sync-job-done-0')).toBeInTheDocument();
    });
    expect(screen.getByRole('table', { name: 'Pods in All namespaces' })).toBeInTheDocument();

    // Filter to Running -> Succeeded job pod must be excluded
    fireEvent.click(screen.getByRole('button', { name: /^Running\b/i }));
    expect(screen.queryByText('sync-job-done-0')).not.toBeInTheDocument();
    expect(screen.getByText('checkout-api-0')).toBeInTheDocument();

    // Navigate to Workloads -> accessible table name MUST update to Deployments
    fireEvent.click(screen.getByRole('button', { name: /^Workloads\b/i }));
    await waitFor(() => {
      expect(screen.getByText('litellm')).toBeInTheDocument();
    });
    expect(screen.getByRole('table', { name: 'Deployments in All namespaces' })).toBeInTheDocument();
    expect(screen.queryByRole('table', { name: 'Pods in All namespaces' })).not.toBeInTheDocument();
  });

  const switchNamespace = async (name: string) => {
    fireEvent.click(document.querySelector('.command-ns-label')!.closest('button')!);
    fireEvent.click(await screen.findByRole('option', { name }));
  };
  const openPods = async () => {
    await waitFor(() => expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0));
    const nav = within(screen.getByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    await screen.findByText('checkout-api-0');
  };

  it('does not call a namespace empty if the filter hides its Pods', async () => {
    setApiClientForTesting(buildMockApi({ offline: false }));
    render(<App />);
    await openPods();
    fireEvent.change(screen.getByRole('searchbox', { name: 'Filter Pods' }), { target: { value: 'checkout' } });
    await switchNamespace('monitoring');
    expect(await screen.findByRole('heading', { name: 'No Pods match the filter' })).toBeInTheDocument();
    expect(screen.getByText('The filter hides all Pods in monitoring (1).')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Clear filters' }));
    expect(await screen.findByText('prom-0')).toBeInTheDocument();

    await switchNamespace('empty-ns');
    expect(await screen.findByRole('heading', { name: 'No Pods in empty-ns' })).toBeInTheDocument();
  });

  it.each(['no', 'a running', 'a finished'])('keeps the details on a change of the namespace for %s AI answer', async (answer) => {
    const asks = answer !== 'no';
    const base = buildMockApi({ offline: false });
    const { getAiSettings } = base;
    const now = new Date().toISOString();
    base.getAiSettings = async () => ({ ...(await getAiSettings()), enabled: true });
    base.listAiProfiles = async () => [
      {
        id: 'p-1',
        name: 'Local',
        preset: 'custom',
        baseUrl: 'http://127.0.0.1:1/v1',
        endpointClass: 'loopback',
        model: 'm',
        authMode: { mode: 'none' },
        proxyMode: { mode: 'direct' },
        structuredOutputMode: 'auto',
        caCertPath: null,
        allowInsecureLanHttp: false,
        firstByteTimeoutSecs: 30,
        maxOutputTokens: 1000,
        temperature: 0,
        isDefault: true,
        hasApiKey: false,
        keyLast4: null,
        keyUpdatedAt: null,
        createdAt: now,
        updatedAt: now,
      } as AiProviderProfile,
    ];
    base.prepareAiPrompt = async (req) =>
      ({
        manifestId: 'man',
        contextId: req.contextId,
        generation: req.generation,
        egressPolicy: 'allow',
        hiddenNames: [],
      }) as unknown as PreparedPromptManifest;
    let emit: (payload: unknown) => void = () => {};
    base.sendAiPrompt = async (_id, onEvent) => {
      emit = (payload) => onEvent({ streamId: 's', contextId: 'test-ctx-a', generation: sentWith, payload } as AiStreamEnvelope);
      return 's';
    };
    let sentWith = 0;
    const { prepareAiPrompt } = base;
    base.prepareAiPrompt = (req) => {
      sentWith = req.generation;
      return prepareAiPrompt(req);
    };
    setApiClientForTesting(base);
    render(<App />);
    await openPods();
    fireEvent.click(screen.getByText('checkout-api-0'));
    fireEvent.click(await screen.findByRole('tab', { name: 'AI' }));
    if (asks) {
      fireEvent.change(await screen.findByLabelText('Ask AI about this resource'), { target: { value: 'Healthy?' } });
      fireEvent.click(screen.getByRole('button', { name: 'Prepare' }));
      await screen.findByRole('button', { name: 'Stop generating' });
      act(() => emit({ type: 'delta', text: 'The Pod is heal' }));
      await screen.findByText('The Pod is heal');
    }
    if (answer === 'a finished') {
      const result = { rawMarkdown: 'The Pod is healthy.', citations: [], followUps: [], drafts: [] };
      act(() => emit({ type: 'completed', result, usage: null, durationMs: 1, end: 'finished' }));
      await screen.findByText('The Pod is healthy.');
    }

    await switchNamespace('monitoring');
    await screen.findByText('prom-0');
    if (!asks) {
      await waitFor(() => expect(screen.queryByRole('tab', { name: 'AI' })).not.toBeInTheDocument());
      return;
    }
    if (answer === 'a finished') {
      expect(await screen.findByText(/stay open to keep the AI answer/)).toBeInTheDocument();
      expect(screen.getByText('The Pod is healthy.')).toBeInTheDocument();
      expect(screen.queryByText('This answer is incomplete.')).not.toBeInTheDocument();
      return;
    }
    expect(screen.queryByText('This answer is incomplete.')).not.toBeInTheDocument();
    act(() => emit({ type: 'delta', text: 'thy, all good.' }));
    expect(await screen.findByText('The Pod is healthy, all good.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Stop generating' })).toBeInTheDocument();
    expect(screen.getByText(/stay open to keep the AI answer, but the resource is outside namespace monitoring/)).toBeInTheDocument();
  });

  it('clears previous context counts and shows Offline when switching to an unreachable context', async () => {
    const base = buildMockApi({ offline: false });
    const ctxB: ContextInfo = {
      id: 'ctx-unreachable',
      name: 'Unreachable Breakglass',
      clusterName: 'breakglass',
      server: 'https://192.0.2.10:6443',
      defaultNamespace: null,
      authMode: 'client-cert',
      insecureTls: false,
      sourcePath: '~/.kube/config',
      isCurrent: false,
      isDemo: false,
      kubernetesVersion: null,
      connectionState: 'idle',
      lastContactAt: null,
      lastError: null,
    };
    const origContexts = await base.listContexts();
    const ctxA = origContexts[0]!;
    base.listContexts = async () => [ctxA, ctxB];
    base.selectContext = async (id) => [
      id === ctxB.id ? 2 : 1,
      id === ctxB.id ? ctxB : ctxA,
      { contextId: id, enabled: false, enabledAt: null, expiresAt: null, reason: null },
    ];
    base.syncContext = async (id) => {
      if (id === ctxB.id) {
        return {
          contextId: id,
          generation: 2,
          scope: { kind: 'clusterScoped' },
          state: 'offline',
          data: null,
          lastSuccessAt: null,
          error: {
            code: 'CLUSTER_OFFLINE',
            message: 'Cannot reach breakglass endpoint',
            httpStatus: null,
            retryable: true,
            nextStep: 'Verify LAN route.',
            correlationId: 'bg-1',
          },
          durationMs: 10,
        };
      }
      return {
        contextId: id,
        generation: 1,
        scope: { kind: 'clusterScoped' },
        state: 'live',
        data: ctxA,
        lastSuccessAt: ctxA.lastContactAt,
        error: null,
        durationMs: 5,
      };
    };
    const origHome = base.getHomeOverview;
    base.getHomeOverview = async (id, g, s) => {
      if (id === ctxB.id) {
        return {
          contextId: ctxB.id,
          contextName: ctxB.name,
          generation: g,
          isDemo: false,
          kubernetesVersion: null,
          connectionState: 'offline',
          lastContactAt: null,
          error: {
            code: 'CLUSTER_OFFLINE',
            message: 'Cannot reach breakglass endpoint',
            httpStatus: null,
            retryable: true,
            nextStep: 'Verify LAN route.',
            correlationId: 'bg-2',
          },
          nodesState: 'offline',
          nodesTotal: null,
          nodesReady: null,
          podsState: 'offline',
          podsTotal: null,
          podsRunning: null,
          podsSucceeded: null,
          podsFailing: null,
          podsPending: null,
          workloadsState: 'offline',
          workloadsTotal: null,
          workloadsDegraded: null,
          eventsState: 'offline',
          warningEvents: [],
          recentActivity: [],
          incidentCount: null,
          hygieneCount: null,
          topIncidents: [],
          incidentsUnread: [],
          gpus: null,
        };
      }
      return origHome(id, g, s);
    };

    setApiClientForTesting(base);
    render(<App />);

    await waitFor(() => {
      expect(screen.getByText('2 / 2')).toBeInTheDocument();
    });

    // Switch to unreachable context B
    fireEvent.click(screen.getByRole('button', { name: /Test Cluster A/i }));
    fireEvent.click(screen.getByRole('option', { name: /Unreachable Breakglass/i }));

    await waitFor(() => {
      expect(screen.getByText(/Cluster unreachable \(Offline\)/i)).toBeInTheDocument();
    });
    // Previous context's "2 / 2" must NOT remain under the unreachable context
    expect(screen.queryByText('2 / 2')).not.toBeInTheDocument();
    expect(screen.getAllByText('--').length).toBeGreaterThanOrEqual(3);
  });

  it('syncs Settings theme dropdown immediately with rail theme controls and defaults to system', async () => {
    setApiClientForTesting(buildMockApi({ offline: false }));
    render(<App />);

    await waitFor(() => {
      expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0);
    });

    fireEvent.click(screen.getByRole('button', { name: /^Settings$/i }));
    const themeSelect = screen.getByLabelText(/^Theme$/i) as HTMLSelectElement;
    expect(themeSelect.value).toBe('light');

    fireEvent.click(screen.getByRole('button', { name: /Switch theme to Dark/i }));
    await waitFor(() => {
      expect(themeSelect.value).toBe('dark');
      expect(document.documentElement.dataset.theme).toBe('dark');
    });

    fireEvent.click(screen.getByRole('button', { name: /Follow system theme/i }));
    await waitFor(() => {
      expect(themeSelect.value).toBe('system');
    });
  });

  it('folds/expands the left sidebar, docks/resizes/focuses the inspector, and jumps straight to Pod logs', async () => {
    const base = buildMockApi({ offline: false });
    base.fetchPodLogs = async () => [
      { seq: 1, timestamp: null, text: '2026-12-31T08:00:00Z INFO server started on :8080' },
      { seq: 2, timestamp: null, text: '2026-12-31T08:00:02Z ERROR database timeout connecting to pg' },
      { seq: 3, timestamp: null, text: '2026-12-31T08:00:03Z WARN retrying connection' },
    ];
    setApiClientForTesting(base);
    render(<App />);

    await waitFor(() => {
      expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0);
    });

    // Fold and expand left sidebar via TitleBar button and Ctrl+B
    const foldBtn = screen.getByRole('button', { name: /Fold sidebar/i });
    fireEvent.click(foldBtn);
    expect(screen.getByRole('button', { name: /Expand sidebar/i })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: 'b', ctrlKey: true });
    expect(screen.getByRole('button', { name: /Fold sidebar/i })).toBeInTheDocument();

    // Open Pods and verify NAME cell is clean (P0-1) with quick-actions in trailing ACTIONS column
    const nav = within(screen.getByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Pods\b/i }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /Open logs for checkout-api-0/i })).toBeInTheDocument();
    });
    const nameCell = screen.getByText('checkout-api-0').closest('td');
    expect(nameCell?.textContent).toBe('checkout-api-0');
    expect(nameCell?.querySelectorAll('button').length).toBe(0);

    // Quick-action jumps straight to Logs tab and switches table to compact split-pane (no ACTIONS column)
    fireEvent.click(screen.getByRole('button', { name: /Open logs for checkout-api-0/i }));

    await waitFor(() => {
      expect(screen.getByText(/database timeout connecting to pg/i)).toBeInTheDocument();
    });
    expect(screen.queryByRole('button', { name: /Open YAML for checkout-api-0/i })).not.toBeInTheDocument();

    // Filter logs to Errors only and verify original line number (seq = 2) is preserved
    fireEvent.click(screen.getByRole('button', { name: /^Errors\b/i }));
    expect(screen.getByText(/database timeout connecting to pg/i)).toBeInTheDocument();
    expect(screen.queryByText(/server started on :8080/i)).not.toBeInTheDocument();
    expect(document.querySelector('.log-lineno')?.textContent).toBe('2');

    // Switch to Actions tab, then step to next Pod -> MUST reset to Overview (P0-2)
    fireEvent.click(screen.getByRole('tab', { name: /^Actions$/i }));
    expect(screen.getByRole('tab', { name: /^Actions$/i })).toHaveAttribute('aria-selected', 'true');

    // Resize inspector wider via splitter keyboard navigation
    const splitter = screen.getByRole('separator', { name: /Resize inspector width/i });
    const initialWidth = Number(splitter.getAttribute('aria-valuenow'));
    fireEvent.keyDown(splitter, { key: 'ArrowLeft' });
    expect(Number(splitter.getAttribute('aria-valuenow'))).toBeGreaterThan(initialWidth);

    // Toggle Dock Bottom (Ctrl+J) and Full Focus Mode (Ctrl+Shift+M)
    fireEvent.keyDown(window, { key: 'j', ctrlKey: true });
    expect(screen.getByRole('separator', { name: /Resize inspector height/i })).toBeInTheDocument();

    fireEvent.keyDown(window, { key: 'M', ctrlKey: true, shiftKey: true });
    expect(screen.getByText('Focus Mode')).toBeInTheDocument();

    // Escape exits Focus Mode first without closing the inspector
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByText('Focus Mode')).not.toBeInTheDocument();
    expect(screen.getByRole('complementary', { name: /Resource inspector/i })).toBeInTheDocument();

    // Step to next Pod right from the inspector header -> resets tab back to Overview
    fireEvent.click(screen.getByRole('button', { name: /Next resource/i }));
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: 'prom-0' })).toBeInTheDocument();
      expect(screen.getByRole('tab', { name: /^Overview$/i })).toHaveAttribute('aria-selected', 'true');
    });
  });

  it('responds to rapid Ctrl++ / Ctrl+= / Ctrl+- / Ctrl+0 and ignores AltGr', async () => {
    setApiClientForTesting(buildMockApi({ offline: false }));
    render(<App />);

    await waitFor(() => {
      expect(screen.getByText('100%')).toBeInTheDocument();
    });

    // Rapid consecutive presses should not drop steps
    fireEvent.keyDown(window, { key: '+', ctrlKey: true });
    fireEvent.keyDown(window, { key: '=', ctrlKey: true });
    await waitFor(() => {
      expect(screen.getByText('120%')).toBeInTheDocument();
    });

    // AltGr (ctrlKey + altKey) must NOT hijack international keyboard input
    fireEvent.keyDown(window, { key: '0', code: 'Digit0', ctrlKey: true, altKey: true });
    expect(screen.getByText('120%')).toBeInTheDocument();

    fireEvent.keyDown(window, { key: '-', ctrlKey: true });
    await waitFor(() => {
      expect(screen.getByText('110%')).toBeInTheDocument();
    });

    fireEvent.keyDown(window, { key: '0', ctrlKey: true });
    await waitFor(() => {
      expect(screen.getByText('100%')).toBeInTheDocument();
    });
  });

  it('opens ResourceInspector when clicking a Top Active Incident on Home', async () => {
    const base = buildMockApi({ offline: false });
    const origHome = base.getHomeOverview;
    base.getHomeOverview = async (id, g, s) => {
      const ov = await origHome(id, g, s);
      return {
        ...ov,
        incidentCount: 1,
        topIncidents: [
          {
            id: 'inc-checkout-crash',
            category: 'incident',
            severity: 'critical',
            title: 'Pod CrashLoopBackOff',
            summary: 'Container api exited with code 137',
            target: {
              contextId: 'test-ctx-a',
              apiVersion: 'v1',
              kind: 'Pod',
              plural: 'pods',
              namespace: 'payments',
              name: 'checkout-api-0',
              uid: 'uid-pod-payments',
              resourceVersion: '10',
            },
            evidence: [],
            guidance: 'Inspect logs.',
            isHeuristicAdvice: false,
            firstSeen: null,
            lastSeen: null,
            occurrenceCount: 1,
          },
        ],
      };
    };

    setApiClientForTesting(base);
    render(<App />);

    await waitFor(() => {
      expect(screen.getByText('Pod CrashLoopBackOff')).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole('button', { name: /Pod CrashLoopBackOff/i }));

    await waitFor(() => {
      expect(screen.getByRole('complementary', { name: /Resource inspector/i })).toBeInTheDocument();
      expect(screen.getByRole('heading', { name: 'checkout-api-0' })).toBeInTheDocument();
    });
  });

  it('never calls workloads ready on Home if some are not, or could not be read', async () => {
    const show = async (changes: Partial<HomeOverview>) => {
      const base = buildMockApi({ offline: false });
      const { getHomeOverview } = base;
      base.getHomeOverview = async (...args) => ({
        ...(await getHomeOverview(...args)),
        primaryWorkloadsTotal: 6,
        statefulsetsTotal: 3,
        statefulsetsDegraded: 0,
        daemonsetsTotal: 2,
        daemonsetsDegraded: 0,
        cronjobsTotal: 0,
        ...changes,
      });
      setApiClientForTesting(base);
      const { unmount } = render(<App />);
      const deployments = await screen.findByText(/^Deploy: (1|--)$/);
      await waitFor(() => expect(screen.queryByText('2 / 2')).toBeInTheDocument());
      const card = deployments.closest('button')!.textContent;
      unmount();
      return card;
    };

    expect(await show({})).toContain('None Degraded');
    const broken = await show({ statefulsetsDegraded: 1, daemonsetsDegraded: 2 });
    expect(broken).toContain('3 Degraded');
    expect(broken).not.toContain('None Degraded');
    const unread = await show({
      statefulsetsTotal: null,
      statefulsetsDegraded: null,
      workloadsUnread: ['StatefulSets'],
    });
    expect(unread).toContain('Could not read: StatefulSets');
    expect(unread).not.toContain('None Degraded');
    const old = await show({ workloadsState: 'stale', workloadsUnread: ['Deployments'] });
    expect(old).toContain('Could not read: Deployments');
    expect(old).not.toContain('None Degraded');
    // The health of CronJobs is never checked, so it does not matter here
    const cron = await show({ cronjobsTotal: null, workloadsUnread: ['CronJobs'] });
    expect(cron).toContain('None Degraded');
    expect(cron).toContain('Could not read: CronJobs');
    const both = await show({ daemonsetsDegraded: 1, workloadsUnread: ['StatefulSets'] });
    expect(both).toContain('1 Degraded');
    expect(both).toContain('Could not read: StatefulSets');
    const denied = await show({ workloadsState: 'unauthorized', workloadsTotal: null, statefulsetsDegraded: 1 });
    expect(denied).toContain('--');
    expect(denied).not.toMatch(/Degraded/);
  });

  it('shows found incidents on Home next to what could not be read', async () => {
    const base = buildMockApi({ offline: false });
    const { getHomeOverview } = base;
    base.getHomeOverview = async (...args) => ({
      ...(await getHomeOverview(...args)),
      connectionState: 'unauthorized',
      nodesState: 'unauthorized',
      workloadsState: 'unauthorized',
      incidentCount: 1,
      incidentsUnread: ['Nodes', 'Deployments', 'Jobs'],
      topIncidents: [
        {
          id: 'inc',
          category: 'incident',
          severity: 'critical',
          title: 'Pod CrashLoopBackOff',
          summary: 'Container api exited with code 137',
          target: {
            contextId: 'test-ctx-a',
            apiVersion: 'v1',
            kind: 'Pod',
            plural: 'pods',
            namespace: 'payments',
            name: 'checkout-api-0',
            uid: 'uid-pod-payments',
            resourceVersion: '10',
          },
          evidence: [],
          guidance: 'Inspect logs.',
          isHeuristicAdvice: false,
          firstSeen: null,
          lastSeen: null,
          occurrenceCount: 1,
        },
      ],
    });
    setApiClientForTesting(base);
    render(<App />);

    expect(await screen.findByText('Pod CrashLoopBackOff')).toBeInTheDocument();
    expect(
      screen.getByText(
        'Some incidents may be missing or out of date. Could not read: Nodes, Deployments, Jobs.',
      ),
    ).toBeInTheDocument();
    expect(screen.getByText('Active')).toBeInTheDocument();
    const nav = within(screen.getByRole('navigation', { name: 'Primary' }));
    expect(nav.getByRole('button', { name: /^Incident Lens/i })).toHaveTextContent('1');
  });

  it('never shows events it could not read as an all-clear', async () => {
    const base = buildMockApi({ offline: false });
    const { getHomeOverview, getResourceDetail } = base;
    base.getHomeOverview = async (id, g, s) => ({
      ...(await getHomeOverview(id, g, s)),
      eventsState: 'unauthorized',
      incidentsUnread: ['Events'],
    });
    const loadDetail = vi.fn(async (...args: Parameters<typeof getResourceDetail>) => {
      const response = await getResourceDetail(...args);
      const eventsError = {
        code: 'FORBIDDEN',
        message: 'events is forbidden',
        httpStatus: 403,
        retryable: false,
        nextStep: null,
        correlationId: 'c',
      };
      return { ...response, data: response.data && { ...response.data, eventsError } };
    });
    base.getResourceDetail = loadDetail;
    setApiClientForTesting(base);
    render(<App />);

    expect(await screen.findByText(/there may be Warning events you cannot see/i)).toBeInTheDocument();
    expect(screen.getByText(/Some incidents may be missing or out of date\. Could not read: Events\./)).toBeInTheDocument();
    expect(screen.queryByText(/No Warning events in/i)).not.toBeInTheDocument();
    expect(screen.queryByText(/No active runtime incidents/i)).not.toBeInTheDocument();
    expect(screen.queryByText('Clear')).not.toBeInTheDocument();

    fireEvent.click(screen.getAllByRole('button', { name: /^Pods/i })[0]!);
    fireEvent.click(await screen.findByText('checkout-api-0'));
    fireEvent.click(await screen.findByRole('tab', { name: 'Events' }));
    expect(await screen.findByText(/events is forbidden/i)).toBeInTheDocument();
    expect(screen.queryByText(/No Kubernetes events recorded/i)).not.toBeInTheDocument();
    const loads = loadDetail.mock.calls.length;
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(loadDetail.mock.calls.length).toBe(loads + 1));
  });

  it('shows incident findings next to what could not be read', async () => {
    const base = buildMockApi({ offline: false });
    const { getIncidents } = base;
    base.getIncidents = async (...args) => ({
      ...(await getIncidents(...args)),
      data: {
        findings: [],
        unread: [
          {
            resource: 'Nodes',
            error: {
              code: 'FORBIDDEN',
              message: 'nodes is forbidden',
              httpStatus: 403,
              retryable: false,
              nextStep: null,
              correlationId: 'c',
            },
          },
        ],
      },
    });
    setApiClientForTesting(base);
    render(<App />);

    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Incident Lens/i }));
    expect(await screen.findByText('Some incidents may be missing or out of date. Could not read: Nodes.')).toBeInTheDocument();
    expect(screen.getByText('Nodes: nodes is forbidden')).toBeInTheDocument();
    expect(screen.getByText('No incidents found in what could be read')).toBeInTheDocument();
    expect(screen.queryByText('No active runtime incidents detected')).not.toBeInTheDocument();
  });

  it('never shows cached-data mode without data as zero incidents', async () => {
    const base = buildMockApi({ offline: false });
    const { getIncidents } = base;
    base.getIncidents = async (...args) => ({ ...(await getIncidents(...args)), state: 'stale', data: null });
    setApiClientForTesting(base);
    render(<App />);

    const nav = within(await screen.findByRole('navigation', { name: 'Primary' }));
    fireEvent.click(nav.getByRole('button', { name: /^Incident Lens/i }));
    expect(await screen.findByText('(--)')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Active Incidents' })).toHaveTextContent('--');
    expect(screen.queryByText(/No active runtime incidents/i)).not.toBeInTheDocument();
  });

  it('lists warnings that are over apart from active incidents', async () => {
    const base = buildMockApi({ offline: false });
    const { getIncidents } = base;
    const past = (namespace: string, name: string, minutesAgo: number, guidance: string): IncidentFinding => ({
      id: `event:Pod:${namespace}:${name}:Unhealthy`,
      category: 'past',
      severity: 'critical',
      title: `Unhealthy: Pod ${name}`,
      summary: 'Readiness probe failed',
      target: {
        contextId: 'test-ctx-a',
        apiVersion: 'v1',
        kind: 'Pod',
        plural: 'pods',
        namespace,
        name,
        uid: `uid-${name}`,
        resourceVersion: null,
      },
      evidence: [],
      guidance,
      isHeuristicAdvice: false,
      firstSeen: null,
      lastSeen: new Date(Date.now() - minutesAgo * 60_000).toISOString(),
      occurrenceCount: 2,
    });
    base.getIncidents = async (...args) => ({
      ...(await getIncidents(...args)),
      data: {
        findings: [
          past('shop', 'web-0', 32, 'The Pod no longer exists.'),
          past('data', 'db-0', 41, 'Not repeated since then.'),
        ],
        unread: [],
      },
    });
    setApiClientForTesting(base);
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /^Incident Lens/i }));
    expect(await screen.findByText('No active runtime incidents detected')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Active Incidents, 0' })).toBeInTheDocument();
    expect(screen.queryByText('The Pod no longer exists.')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /Earlier warnings/ }));
    expect(screen.getByText('The Pod no longer exists.')).toBeInTheDocument();
    expect(screen.getByText('32m ago')).toBeInTheDocument();
    expect(screen.getAllByText('Was critical')).toHaveLength(2);
    expect(screen.queryByRole('button', { name: 'Inspect Pod web-0' })).not.toBeInTheDocument();

    const close = () => {
      fireEvent.click(screen.getByRole('button', { name: /Earlier warnings/ }));
      expect(screen.queryByText('The Pod no longer exists.')).not.toBeInTheDocument();
    };
    close();
    fireEvent.click(screen.getByRole('button', { name: 'Active Incidents, 0' }));
    expect(screen.queryByRole('button', { name: /Earlier warnings/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Earlier, 2' }));
    expect(screen.getByText('The Pod no longer exists.')).toBeInTheDocument();

    close();
    fireEvent.change(screen.getByLabelText('Filter findings by namespace'), { target: { value: 'shop' } });
    expect(screen.getByText('The Pod no longer exists.')).toBeInTheDocument();
    expect(screen.queryByText('Not repeated since then.')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'All, 1' }));
    expect(screen.queryByText('The Pod no longer exists.')).not.toBeInTheDocument();
    fireEvent.change(screen.getByPlaceholderText('Filter by pod, rule, or namespace (/ to filter)...'), { target: { value: 'web' } });
    close();
    fireEvent.change(screen.getByPlaceholderText('Filter by pod, rule, or namespace (/ to filter)...'), { target: { value: 'web-0' } });
    expect(screen.getByText('The Pod no longer exists.')).toBeInTheDocument();
  });

  it('dismisses Keyboard shortcuts dialog on Escape, keeps Projects empty by default, and groups Incident Lens hygiene rules', async () => {
    const base = buildMockApi({ offline: false });
    base.getIncidents = async (id, g, scope) => ({
      contextId: id,
      generation: g,
      scope,
      state: 'live',
      data: { findings: [
        {
          id: 'hygiene:uid-pod-payments:no-mem-limit:api',
          category: 'hygiene',
          severity: 'info',
          title: 'Container api has no memory limit',
          summary: 'Container api has no memory limit.',
          target: {
            contextId: 'test-ctx-a',
            apiVersion: 'v1',
            kind: 'Pod',
            plural: 'pods',
            namespace: 'payments',
            name: 'checkout-api-0',
            uid: 'uid-pod-payments',
            resourceVersion: '10',
          },
          evidence: [],
          guidance: 'Set resources.limits.memory to prevent noisy-neighbor OOM.',
          isHeuristicAdvice: true,
          firstSeen: null,
          lastSeen: null,
          occurrenceCount: 1,
        },
        {
          id: 'hygiene:uid-pod-mon:no-mem-limit:prometheus',
          category: 'hygiene',
          severity: 'info',
          title: 'Container prometheus has no memory limit',
          summary: 'Container prometheus has no memory limit.',
          target: {
            contextId: 'test-ctx-a',
            apiVersion: 'v1',
            kind: 'Pod',
            plural: 'pods',
            namespace: 'monitoring',
            name: 'prom-0',
            uid: 'uid-pod-mon',
            resourceVersion: '11',
          },
          evidence: [],
          guidance: 'Set resources.limits.memory to prevent noisy-neighbor OOM.',
          isHeuristicAdvice: true,
          firstSeen: null,
          lastSeen: null,
          occurrenceCount: 1,
        },
        {
          id: 'hygiene:uid-pod-payments:mutable-tag:proxy',
          category: 'hygiene',
          severity: 'info',
          title: 'Mutable image tag on proxy',
          summary: 'Container proxy uses :latest tag.',
          target: {
            contextId: 'test-ctx-a',
            apiVersion: 'v1',
            kind: 'Pod',
            plural: 'pods',
            namespace: 'payments',
            name: 'checkout-api-0',
            uid: 'uid-pod-payments',
            resourceVersion: '10',
          },
          evidence: [],
          guidance: 'Pin immutable image versions or digests.',
          isHeuristicAdvice: true,
          firstSeen: null,
          lastSeen: null,
          occurrenceCount: 1,
        },
      ], unread: [] },
      lastSuccessAt: new Date().toISOString(),
      error: null,
      durationMs: 2,
    });
    const origList = base.listResources;
    base.listActivity = async () => [
      {
        id: 'act-older',
        timestamp: '2026-12-31T02:29:38.123456Z',
        contextId: 'test-ctx-a',
        namespace: 'payments',
        kind: 'Pod',
        name: 'checkout-api-0',
        action: 'Exec',
        summary: 'Exec id',
        outcome: 'succeeded',
        errorMessage: null,
        correlationId: '99387f1c-0000',
      },
      {
        id: 'act-newer',
        timestamp: '2026-12-31T02:29:38.200Z',
        contextId: 'test-ctx-a',
        namespace: 'payments',
        kind: 'Pod',
        name: 'prom-0',
        action: 'Delete',
        summary: 'Delete pod',
        outcome: 'blocked',
        errorMessage: null,
        correlationId: 'f2536127-0000',
      },
    ];
    base.listResources = async (id, g, plural, av, scope) => {
      if (plural === 'serviceaccounts') {
        return {
          contextId: id,
          generation: g,
          scope,
          state: 'live',
          data: [
            {
              resourceRef: {
                contextId: id,
                apiVersion: 'v1',
                kind: 'ServiceAccount',
                plural: 'serviceaccounts',
                namespace: 'payments',
                name: 'builder-sa',
                uid: 'uid-sa-1',
                resourceVersion: '1',
              },
              statusLabel: 'Configured',
              health: 'info',
              createdAt: new Date().toISOString(),
              ageSeconds: 900,
              labels: {},
              annotations: {},
              ownerRefs: [],
              summaryFields: { Secrets: '2', 'Image Pull Secrets': '3' },
              replicasDesired: null,
              replicasReady: null,
              replicasAvailable: null,
              replicasUpdated: null,
              restarts: null,
              nodeName: null,
              podIp: null,
              containers: [],
              selector: {},
              configRefs: [],
              ingressBackends: [],
            },
          ],
          lastSuccessAt: new Date().toISOString(),
          error: null,
          durationMs: 2,
        };
      }
      return origList(id, g, plural, av, scope);
    };

    setApiClientForTesting(base);
    render(<App />);

    await waitFor(() => {
      expect(screen.getAllByText(/Test Cluster A/).length).toBeGreaterThan(0);
    });

    // P0-4: '?' opens shortcuts dialog and Escape closes it
    fireEvent.keyDown(window, { key: '?' });
    expect(screen.getByRole('heading', { name: /Keyboard shortcuts/i })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: 'Escape' });
    await waitFor(() => {
      expect(screen.queryByRole('heading', { name: /Keyboard shortcuts/i })).not.toBeInTheDocument();
    });

    // P1-6: Projects form has no hardcoded "payments, monitoring" prefill
    fireEvent.click(screen.getByRole('button', { name: /^Projects$/i }));
    await waitFor(() => {
      expect(screen.getByText(/Namespaces \(0 selected\)/i)).toBeInTheDocument();
    });
    expect(screen.queryByDisplayValue(/payments, monitoring/i)).not.toBeInTheDocument();

    // P1-8: Incident Lens groups real backend hygiene titles (missing memory limit + mutable tag)
    fireEvent.click(screen.getByRole('button', { name: /^Incident Lens$/i }));
    await waitFor(() => {
      expect(screen.getByText('Container missing memory limit')).toBeInTheDocument();
      expect(screen.getByText('2 findings')).toBeInTheDocument();
      expect(screen.getByText('Mutable container image tag')).toBeInTheDocument();
      expect(screen.getByText('1 finding')).toBeInTheDocument();
    });
    expect(
      screen.getByRole('button', { name: /Inspect Pod checkout-api-0\/api/i }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole('button', { name: /Inspect Pod prom-0\/prometheus/i }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole('button', { name: /Inspect Pod checkout-api-0\/proxy/i }),
    ).toBeInTheDocument();

    // Verify ServiceAccount Image Pull Secrets column reads 'Image Pull Secrets' accurately
    fireEvent.click(screen.getByRole('button', { name: /^Access \/ RBAC$/i }));
    await waitFor(() => {
      expect(screen.getByText('builder-sa')).toBeInTheDocument();
    });
    const saRow = screen.getByText('builder-sa').closest('tr');
    expect(saRow?.textContent).toContain('2');
    expect(saRow?.textContent).toContain('3');

    // Time & outcome formatting helpers
    expect(formatUtcTimestamp('2026-12-31T08:05:09Z')).toBe('2026-12-31 08:05:09 UTC');
    expect(formatRelativeTime(null)).toBe('-');
    expect(formatOutcomeLabel('succeeded')).toBe('Succeeded');
    expect(formatOutcomeLabel('blocked')).toBe('Blocked');
    expect(formatOutcomeLabel('   ')).toBe('Unknown');
    expect(formatOutcomeLabel('---')).toBe('Unknown');

    // Default sort chevron & epoch sorting on Session Activity + Title Case outcome pills
    fireEvent.click(screen.getByRole('button', { name: /^Session Activity$/i }));
    await waitFor(() => {
      expect(screen.getByRole('columnheader', { name: /Timestamp \(UTC\)/i })).toHaveAttribute(
        'aria-sort',
        'descending',
      );
    });
    expect(screen.getByText('Succeeded')).toBeInTheDocument();
    expect(screen.getByText('Blocked')).toBeInTheDocument();
    // Fractional timestamp .200Z MUST sort newer (before) .123456Z
    const activityRows = screen.getAllByRole('row');
    const firstDataRow = activityRows[1];
    expect(firstDataRow?.textContent).toContain('prom-0');

    // Workloads sub-tab accessible name includes space before '(' and default ascending Name sort
    const primaryNav = within(screen.getByRole('navigation', { name: 'Primary' }));
    fireEvent.click(primaryNav.getByRole('button', { name: /^Workloads\b/i }));
    await waitFor(() => {
      expect(screen.getByRole('tab', { name: 'Deployments (1)' })).toBeInTheDocument();
    });
  });

  it('opens the GPU view from a navigation item that shows GPU use', async () => {
    const api = buildMockApi();
    const { getHomeOverview } = api;
    api.getHomeOverview = async (...args) => ({
      ...(await getHomeOverview(...args)),
      gpus: {
        totals: { allocatable: 4, requested: 3, largestFree: 1, freeShares: 0 },
        gpuNodes: 1,
        units: ['gpu'],
        waiting: { pods: 0, gpus: 0 },
        services: { total: 0, ready: 0 },
      },
    });
    setApiClientForTesting(api);
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: 'GPU & AI, 3/4' }));
    expect(await screen.findByRole('heading', { name: 'GPU & AI' })).toBeInTheDocument();
  });

  it('shows GPUs on Home only if the cluster has some, and opens the GPU view', async () => {
    const api = buildMockApi();
    const { getHomeOverview } = api;
    setApiClientForTesting(api);
    const { unmount } = render(<App />);
    expect(await screen.findByText('Cluster Nodes')).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByText(/Waiting for a GPU/)).not.toBeInTheDocument());
    unmount();

    api.getHomeOverview = async (...args) => ({
      ...(await getHomeOverview(...args)),
      gpus: {
        totals: { allocatable: 4, requested: 3, largestFree: 1, freeShares: 0 },
        gpuNodes: 1,
        units: ['gpu'],
        waiting: { pods: 1, gpus: 4 },
        services: { total: 3, ready: 2 },
      },
    });
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /GPUs in use 3 \/ 4/ }));
    expect(await screen.findByRole('heading', { name: 'GPU & AI' })).toBeInTheDocument();
  });
});
