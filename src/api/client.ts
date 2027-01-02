import { Channel, invoke } from '@tauri-apps/api/core';
import type {
  ActionExecutionResult,
  ActionPreview,
  ActivityEntry,
  BlastRadius,
  AiConnectionTestResult,
  AiContextEgressPolicy,
  AiContextPolicyEntry,
  AiModelsResult,
  AiProviderProfile,
  AiProviderProfileInput,
  AiSettings,
  AiStreamEnvelope,
  ApiResourceDescriptor,
  ContextId,
  ContextInfo,
  DependencyGraph,
  DiagnosticsReport,
  EventSummary,
  Generation,
  GpuDetails,
  GpuLive,
  GpuOverview,
  HelmListResult,
  HelmReleaseSummary,
  HelmRevisionDiff,
  HomeOverview,
  IncidentReport,
  LogBatch,
  LogLine,
  MutationRequest,
  NamespaceScope,
  PortForwardInfo,
  PrepareAiPromptRequest,
  PreparedPromptManifest,
  ProjectDefinition,
  RbacCheckRequest,
  RbacCheckResult,
  ResourceDetail,
  ResourceRef,
  ResourceSummary,
  ScopedResponse,
  SearchResultItem,
  SimulatedChange,
  StorageProblem,
  UserPreferences,
  WriteModeState,
} from '@/types/ipc';

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export interface WackOpsApi {
  setZoomLevel(zoomPercent: number): Promise<number>;
  getStartupMetrics(): Promise<number>;
  getStorageProblem(): Promise<StorageProblem | null>;
  listContexts(): Promise<ContextInfo[]>;
  enableDemoMode(): Promise<ContextInfo[]>;
  setDemoOffline(contextId: ContextId, offline: boolean): Promise<ContextInfo>;
  selectContext(contextId: ContextId): Promise<[Generation, ContextInfo | null, WriteModeState]>;
  setNamespaceScope(scope: NamespaceScope): Promise<Generation>;
  syncContext(contextId: ContextId): Promise<ScopedResponse<ContextInfo>>;
  listNamespaces(contextId: ContextId, generation: Generation): Promise<ScopedResponse<string[]>>;
  listApiResources(
    contextId: ContextId,
    generation: Generation,
  ): Promise<ScopedResponse<ApiResourceDescriptor[]>>;
  listResources(
    contextId: ContextId,
    generation: Generation,
    plural: string,
    apiVersion: string | null,
    scope: NamespaceScope,
  ): Promise<ScopedResponse<ResourceSummary[]>>;
  getResourceDetail(target: ResourceRef, generation: Generation): Promise<ScopedResponse<ResourceDetail>>;
  revealSecret(
    contextId: ContextId,
    namespace: string,
    secretName: string,
    key: string,
  ): Promise<string>;
  listEvents(
    contextId: ContextId,
    generation: Generation,
    scope: NamespaceScope,
  ): Promise<ScopedResponse<EventSummary[]>>;
  listHelmReleases(
    contextId: ContextId,
    generation: Generation,
    scope: NamespaceScope,
  ): Promise<ScopedResponse<HelmListResult>>;
  listHelmRevisions(
    contextId: ContextId,
    namespace: string,
    releaseName: string,
  ): Promise<HelmReleaseSummary[]>;
  diffHelmRevisions(
    contextId: ContextId,
    namespace: string,
    releaseName: string,
    fromRevision: number,
    toRevision: number,
  ): Promise<HelmRevisionDiff>;
  getHomeOverview(
    contextId: ContextId,
    generation: Generation,
    scope: NamespaceScope,
  ): Promise<HomeOverview>;
  getDependencyGraph(
    contextId: ContextId,
    generation: Generation,
    scope: NamespaceScope,
  ): Promise<ScopedResponse<DependencyGraph>>;
  getIncidents(
    contextId: ContextId,
    generation: Generation,
    scope: NamespaceScope,
  ): Promise<ScopedResponse<IncidentReport>>;
  getGpuOverview(
    contextId: ContextId,
    generation: Generation,
    scope: NamespaceScope,
  ): Promise<ScopedResponse<GpuOverview>>;
  getGpuDetails(target: ResourceRef, generation: Generation): Promise<ScopedResponse<GpuDetails>>;
  /** Live data of all nodes, or only of `node`. */
  getGpuLive(
    contextId: ContextId,
    generation: Generation,
    node: string | null,
  ): Promise<ScopedResponse<GpuLive>>;
  setGpuLive(contextId: ContextId, enabled: boolean): Promise<void>;
  checkRbac(request: RbacCheckRequest): Promise<RbacCheckResult>;
  setWriteMode(
    contextId: ContextId,
    enabled: boolean,
    reason: string | null,
  ): Promise<WriteModeState>;
  getWriteMode(contextId: ContextId): Promise<WriteModeState>;
  previewMutation(request: MutationRequest): Promise<ActionPreview>;
  /** Null if the change only affects the object itself. */
  getBlastRadius(previewId: string): Promise<BlastRadius | null>;
  /** `null` if the object is already like this. */
  simulateChange(target: ResourceRef, change: SimulatedChange): Promise<BlastRadius | null>;
  executeMutation(
    request: MutationRequest,
    confirmationText: string | null,
  ): Promise<ActionExecutionResult>;
  fetchPodLogs(
    contextId: ContextId,
    namespace: string,
    podName: string,
    container: string | null,
    previous: boolean,
    timestamps: boolean,
    tailLines: number,
  ): Promise<LogLine[]>;
  startLogStream(
    contextId: ContextId,
    generation: Generation,
    namespace: string,
    podName: string,
    container: string | null,
    previous: boolean,
    timestamps: boolean,
    tailLines: number,
    onBatch: (batch: LogBatch) => void,
  ): Promise<string>;
  stopLogStream(streamId: string): Promise<void>;
  execPodCommand(
    contextId: ContextId,
    namespace: string,
    podName: string,
    container: string | null,
    command: string[],
  ): Promise<string>;
  startPortForward(
    contextId: ContextId,
    namespace: string,
    podName: string,
    remotePort: number,
    localPort: number,
  ): Promise<PortForwardInfo>;
  stopPortForward(id: string): Promise<void>;
  listPortForwards(): Promise<PortForwardInfo[]>;
  searchPalette(
    contextId: ContextId | null,
    scope: NamespaceScope,
    query: string,
    limit: number,
  ): Promise<SearchResultItem[]>;
  listActivity(contextId: string | null, limit: number): Promise<ActivityEntry[]>;
  listProjects(): Promise<ProjectDefinition[]>;
  saveProject(project: ProjectDefinition): Promise<ProjectDefinition>;
  deleteProject(projectId: string): Promise<void>;
  loadPreferences(): Promise<UserPreferences>;
  savePreferences(preferences: UserPreferences): Promise<UserPreferences>;
  getDiagnosticsReport(): Promise<DiagnosticsReport>;
  exportDiagnosticsBundle(): Promise<string>;
  // Optional AI Assistant (ADR 0003)
  getAiSettings(): Promise<AiSettings>;
  saveAiSettings(settings: AiSettings): Promise<AiSettings>;
  listAiProfiles(): Promise<AiProviderProfile[]>;
  saveAiProfile(profile: AiProviderProfileInput): Promise<AiProviderProfile>;
  deleteAiProfile(profileId: string): Promise<void>;
  setAiProfileSecret(profileId: string, apiKey: string): Promise<AiProviderProfile>;
  clearAiProfileSecret(profileId: string): Promise<AiProviderProfile>;
  listAiContextPolicies(): Promise<AiContextPolicyEntry[]>;
  setAiContextPolicy(
    contextId: ContextId,
    policy: AiContextEgressPolicy,
    scrubNetworkAndPiiOverride: boolean | null,
  ): Promise<AiContextPolicyEntry>;
  testAiConnection(profileId: string): Promise<AiConnectionTestResult>;
  listAiModels(profileId: string): Promise<AiModelsResult>;
  prepareAiPrompt(request: PrepareAiPromptRequest): Promise<PreparedPromptManifest>;
  sendAiPrompt(
    manifestId: string,
    onEvent: (envelope: AiStreamEnvelope) => void,
  ): Promise<string>;
  cancelAiAnalysis(streamId: string): Promise<void>;
}

const tauriApi: WackOpsApi = {
  setZoomLevel: (zoomPercent) => invoke<number>('set_zoom_level', { zoomPercent }),
  getStartupMetrics: () => invoke<number>('get_startup_metrics'),
  getStorageProblem: () => invoke<StorageProblem | null>('get_storage_problem'),
  listContexts: () => invoke<ContextInfo[]>('list_contexts'),
  enableDemoMode: () => invoke<ContextInfo[]>('enable_demo_mode'),
  setDemoOffline: (contextId, offline) => invoke<ContextInfo>('set_demo_offline', { contextId, offline }),
  selectContext: (contextId) =>
    invoke<[Generation, ContextInfo | null, WriteModeState]>('select_context', { contextId }),
  setNamespaceScope: (scope) => invoke<Generation>('set_namespace_scope', { scope }),
  syncContext: (contextId) => invoke<ScopedResponse<ContextInfo>>('sync_context', { contextId }),
  listNamespaces: (contextId, generation) =>
    invoke<ScopedResponse<string[]>>('list_namespaces', { contextId, generation }),
  listApiResources: (contextId, generation) =>
    invoke<ScopedResponse<ApiResourceDescriptor[]>>('list_api_resources', { contextId, generation }),
  listResources: (contextId, generation, plural, apiVersion, scope) =>
    invoke<ScopedResponse<ResourceSummary[]>>('list_resources', {
      contextId,
      generation,
      plural,
      apiVersion,
      scope,
    }),
  getResourceDetail: (target, generation) =>
    invoke<ScopedResponse<ResourceDetail>>('get_resource_detail', { target, generation }),
  revealSecret: (contextId, namespace, secretName, key) =>
    invoke<string>('reveal_secret', { contextId, namespace, secretName, key }),
  listEvents: (contextId, generation, scope) =>
    invoke<ScopedResponse<EventSummary[]>>('list_events', { contextId, generation, scope }),
  listHelmReleases: (contextId, generation, scope) =>
    invoke<ScopedResponse<HelmListResult>>('list_helm_releases', { contextId, generation, scope }),
  listHelmRevisions: (contextId, namespace, releaseName) =>
    invoke<HelmReleaseSummary[]>('list_helm_revisions', { contextId, namespace, releaseName }),
  diffHelmRevisions: (contextId, namespace, releaseName, fromRevision, toRevision) =>
    invoke<HelmRevisionDiff>('diff_helm_revisions', {
      contextId,
      namespace,
      releaseName,
      fromRevision,
      toRevision,
    }),
  getHomeOverview: (contextId, generation, scope) =>
    invoke<HomeOverview>('get_home_overview', { contextId, generation, scope }),
  getDependencyGraph: (contextId, generation, scope) =>
    invoke<ScopedResponse<DependencyGraph>>('get_dependency_graph', { contextId, generation, scope }),
  getIncidents: (contextId, generation, scope) =>
    invoke<ScopedResponse<IncidentReport>>('get_incidents', { contextId, generation, scope }),
  getGpuOverview: (contextId, generation, scope) =>
    invoke<ScopedResponse<GpuOverview>>('get_gpu_overview', { contextId, generation, scope }),
  getGpuDetails: (target, generation) =>
    invoke<ScopedResponse<GpuDetails>>('get_gpu_details', { target, generation }),
  getGpuLive: (contextId, generation, node) =>
    invoke<ScopedResponse<GpuLive>>('get_gpu_live', { contextId, generation, node }),
  setGpuLive: (contextId, enabled) => invoke<void>('set_gpu_live', { contextId, enabled }),
  checkRbac: (request) => invoke<RbacCheckResult>('check_rbac', { request }),
  setWriteMode: (contextId, enabled, reason) =>
    invoke<WriteModeState>('set_write_mode', { contextId, enabled, reason }),
  getWriteMode: (contextId) => invoke<WriteModeState>('get_write_mode', { contextId }),
  previewMutation: (request) => invoke<ActionPreview>('preview_mutation', { request }),
  getBlastRadius: (previewId) => invoke<BlastRadius | null>('get_blast_radius', { previewId }),
  simulateChange: (target, change) => invoke<BlastRadius | null>('simulate_change', { target, change }),
  executeMutation: (request, confirmationText) =>
    invoke<ActionExecutionResult>('execute_mutation', { request, confirmationText }),
  fetchPodLogs: (contextId, namespace, podName, container, previous, timestamps, tailLines) =>
    invoke<LogLine[]>('fetch_pod_logs', {
      contextId,
      namespace,
      podName,
      container,
      previous,
      timestamps,
      tailLines,
    }),
  startLogStream: (
    contextId,
    generation,
    namespace,
    podName,
    container,
    previous,
    timestamps,
    tailLines,
    onBatch,
  ) => {
    const channel = new Channel<LogBatch>();
    channel.onmessage = onBatch;
    return invoke<string>('start_log_stream', {
      contextId,
      generation,
      namespace,
      podName,
      container,
      previous,
      timestamps,
      tailLines,
      onBatch: channel,
    });
  },
  stopLogStream: (streamId) => invoke<void>('stop_log_stream', { streamId }),
  execPodCommand: (contextId, namespace, podName, container, command) =>
    invoke<string>('exec_pod_command', { contextId, namespace, podName, container, command }),
  startPortForward: (contextId, namespace, podName, remotePort, localPort) =>
    invoke<PortForwardInfo>('start_port_forward', {
      contextId,
      namespace,
      podName,
      remotePort,
      localPort,
    }),
  stopPortForward: (id) => invoke<void>('stop_port_forward', { id }),
  listPortForwards: () => invoke<PortForwardInfo[]>('list_port_forwards'),
  searchPalette: (contextId, scope, query, limit) =>
    invoke<SearchResultItem[]>('search_palette', { contextId, scope, query, limit }),
  listActivity: (contextId, limit) => invoke<ActivityEntry[]>('list_activity', { contextId, limit }),
  listProjects: () => invoke<ProjectDefinition[]>('list_projects'),
  saveProject: (project) => invoke<ProjectDefinition>('save_project', { project }),
  deleteProject: (projectId) => invoke<void>('delete_project', { projectId }),
  loadPreferences: () => invoke<UserPreferences>('load_preferences'),
  savePreferences: (preferences) => invoke<UserPreferences>('save_preferences', { preferences }),
  getDiagnosticsReport: () => invoke<DiagnosticsReport>('get_diagnostics_report'),
  exportDiagnosticsBundle: () => invoke<string>('export_diagnostics_bundle'),
  getAiSettings: () => invoke<AiSettings>('get_ai_settings'),
  saveAiSettings: (settings) => invoke<AiSettings>('save_ai_settings', { settings }),
  listAiProfiles: () => invoke<AiProviderProfile[]>('list_ai_profiles'),
  saveAiProfile: (profile) => invoke<AiProviderProfile>('save_ai_profile', { profile }),
  deleteAiProfile: (profileId) => invoke<void>('delete_ai_profile', { profileId }),
  setAiProfileSecret: (profileId, apiKey) =>
    invoke<AiProviderProfile>('set_ai_profile_secret', { profileId, apiKey }),
  clearAiProfileSecret: (profileId) =>
    invoke<AiProviderProfile>('clear_ai_profile_secret', { profileId }),
  listAiContextPolicies: () => invoke<AiContextPolicyEntry[]>('list_ai_context_policies'),
  setAiContextPolicy: (contextId, policy, scrubNetworkAndPiiOverride) =>
    invoke<AiContextPolicyEntry>('set_ai_context_policy', {
      contextId,
      policy,
      scrubNetworkAndPiiOverride,
    }),
  testAiConnection: (profileId) => invoke<AiConnectionTestResult>('test_ai_connection', { profileId }),
  listAiModels: (profileId) => invoke<AiModelsResult>('list_ai_models', { profileId }),
  prepareAiPrompt: (request) => invoke<PreparedPromptManifest>('prepare_ai_prompt', { request }),
  sendAiPrompt: (manifestId, onEvent) => {
    const channel = new Channel<AiStreamEnvelope>();
    channel.onmessage = onEvent;
    return invoke<string>('send_ai_prompt', { manifestId, onEvent: channel });
  },
  cancelAiAnalysis: (streamId) => invoke<void>('cancel_ai_analysis', { streamId }),
};

let activeClient: WackOpsApi = tauriApi;

export function setApiClientForTesting(mock: WackOpsApi): void {
  activeClient = mock;
}

export function resetApiClient(): void {
  activeClient = tauriApi;
}

export function getApi(): WackOpsApi {
  return activeClient;
}
