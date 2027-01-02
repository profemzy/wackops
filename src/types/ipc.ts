export type ContextId = string;
export type Generation = number;

export type NamespaceScope =
  | { kind: 'allNamespaces' }
  | { kind: 'single'; namespace: string }
  | { kind: 'clusterScoped' };

export type RequestState =
  | 'idle'
  | 'loading'
  | 'live'
  | 'refreshing'
  | 'stale'
  | 'offline'
  | 'unauthorized'
  | 'not_found'
  | 'error';

export type HealthStatus = 'healthy' | 'warning' | 'danger' | 'info' | 'unknown';

export interface ErrorDetail {
  code: string;
  message: string;
  httpStatus: number | null;
  retryable: boolean;
  nextStep: string | null;
  correlationId: string;
}

export interface ScopedResponse<T> {
  contextId: ContextId;
  generation: Generation;
  scope: NamespaceScope;
  state: RequestState;
  data: T | null;
  lastSuccessAt: string | null;
  error: ErrorDetail | null;
  durationMs: number;
}

export type AuthMode =
  | 'client-cert'
  | 'bearer-token'
  | 'exec-plugin'
  | 'oidc'
  | 'basic'
  | 'unknown';

export interface ContextInfo {
  id: ContextId;
  name: string;
  clusterName: string;
  server: string;
  defaultNamespace: string | null;
  authMode: AuthMode;
  insecureTls: boolean;
  sourcePath: string;
  isCurrent: boolean;
  isDemo: boolean;
  kubernetesVersion: string | null;
  connectionState: RequestState;
  lastContactAt: string | null;
  lastError: ErrorDetail | null;
}

export interface PrinterColumnSpec {
  name: string;
  jsonPath: string;
  colType?: string;
  priority?: number;
}

export interface ApiResourceDescriptor {
  group: string;
  version: string;
  apiVersion: string;
  kind: string;
  plural: string;
  namespaced: boolean;
  verbs: string[];
  isCrd: boolean;
  category: string;
  printerColumns?: PrinterColumnSpec[];
}

export interface ResourceRef {
  contextId: ContextId;
  apiVersion: string;
  kind: string;
  plural: string;
  namespace: string | null;
  name: string;
  uid: string;
  resourceVersion: string | null;
}

export interface OwnerRefSummary {
  apiVersion: string;
  kind: string;
  name: string;
  uid: string;
}

/** How a container's previous run ended. */
export interface ContainerTermination {
  reason: string | null;
  exitCode: number | null;
  finishedAt: string | null;
}

export interface ContainerSummary {
  name: string;
  image: string;
  ready: boolean;
  state: string;
  reason: string | null;
  lastTermination?: ContainerTermination | null;
  restarts: number;
  isInit: boolean;
  hasMemoryLimit: boolean;
  hasCpuRequest: boolean;
  cpuRequest?: string | null;
  cpuLimit?: string | null;
  memoryRequest?: string | null;
  memoryLimit?: string | null;
}

export interface ConfigRefTarget {
  kind: string;
  name: string;
  provenanceField: string;
}

export interface ResourceSummary {
  resourceRef: ResourceRef;
  statusLabel: string;
  health: HealthStatus;
  createdAt: string | null;
  ageSeconds: number | null;
  labels: Record<string, string>;
  annotations: Record<string, string>;
  ownerRefs: OwnerRefSummary[];
  summaryFields: Record<string, string>;
  replicasDesired: number | null;
  replicasReady: number | null;
  replicasAvailable: number | null;
  replicasUpdated: number | null;
  restarts: number | null;
  nodeName: string | null;
  podIp: string | null;
  containers: ContainerSummary[];
  selector: Record<string, string>;
  configRefs: ConfigRefTarget[];
  ingressBackends: string[];
}

export interface ConditionSummary {
  conditionType: string;
  status: string;
  reason: string | null;
  message: string | null;
  lastTransitionTime: string | null;
}

export interface MaskedSecretKey {
  key: string;
  byteLength: number;
  masked: boolean;
}

export interface EventSummary {
  uid: string;
  eventType: string;
  reason: string;
  message: string;
  count: number;
  firstSeen: string | null;
  lastSeen: string | null;
  involvedKind: string;
  involvedName: string;
  involvedNamespace: string | null;
  sourceComponent: string | null;
}

export interface ResourceDetail {
  summary: ResourceSummary;
  yaml: string;
  conditions: ConditionSummary[];
  events: EventSummary[];
  /** Why `events` is empty when they could not be read. */
  eventsError: ErrorDetail | null;
  secretKeys: MaskedSecretKey[] | null;
  configData: Record<string, string> | null;
  metricsNote: string;
  gitopsOwner?: GitOpsOwner | null;
  /** Whether `GpuDetails` has more about this object. */
  usesGpu: boolean;
}

export interface HelmReleaseSummary {
  name: string;
  namespace: string;
  revision: number;
  status: string;
  chartName: string;
  chartVersion: string;
  appVersion: string;
  updatedAt: string | null;
  description: string;
  notes: string | null;
  valuesJson: string | null;
  manifestYaml: string | null;
}

export interface HelmListResult {
  releases: HelmReleaseSummary[];
  decodeWarnings: string[];
  modeLabel: string;
}

export interface HelmResourceDiff {
  kind: string;
  namespace: string | null;
  name: string;
  changeType: 'added' | 'removed' | 'modified' | string;
  diffLines: SemanticDiffLine[];
}

export interface HelmRevisionDiff {
  releaseName: string;
  namespace: string;
  fromRevision: number;
  toRevision: number;
  fromChartVersion: string;
  toChartVersion: string;
  fromAppVersion: string;
  toAppVersion: string;
  valuesDiff: SemanticDiffLine[];
  resourceDiffs: HelmResourceDiff[];
  secretsRedactedCount: number;
}

export type RbacVerdict =
  | { status: 'allowed' }
  | { status: 'denied'; reason: string }
  | { status: 'unknown'; error: string };

export interface RbacCheckRequest {
  contextId: ContextId;
  namespace: string | null;
  verb: string;
  group: string;
  resource: string;
  subresource: string | null;
  name: string | null;
}

export interface RbacCheckResult {
  request: RbacCheckRequest;
  verdict: RbacVerdict;
  checkedAt: string;
}

export interface WriteModeState {
  contextId: ContextId;
  enabled: boolean;
  enabledAt: string | null;
  expiresAt: string | null;
  reason: string | null;
}

export type MutationKind =
  | 'scale'
  | 'restart'
  | 'delete'
  | 'applyYaml'
  /** Changes only the fields in the YAML. Creates the object if there is none. */
  | 'patchYaml'
  | 'createYaml'
  | 'patchConfigMap'
  | 'rolloutUndo'
  | 'suspendCronJob'
  | 'resumeCronJob';

export interface SemanticDiffLine {
  kind: 'context' | 'added' | 'removed' | 'modified';
  path: string;
  oldValue: string | null;
  newValue: string | null;
  display: string;
}

export interface MutationRequest {
  contextId: ContextId;
  target: ResourceRef;
  mutationKind: MutationKind;
  desiredReplicas: number | null;
  yamlContent: string | null;
  configMapData: Record<string, string> | null;
  targetRevision: number | null;
  previewId?: string | null;
  aiAttribution?: string | null;
}

export interface ActionPreview {
  previewId: string;
  contextId: ContextId;
  target: ResourceRef;
  mutationKind: MutationKind;
  summary: string;
  impactLines: string[];
  diffLines: SemanticDiffLine[];
  securityWarnings?: string[];
  dryRunPassed: boolean;
  dryRunMessage: string;
  rbacVerdict: RbacVerdict;
  writeModeActive: boolean;
  isNoop: boolean;
  requiresTypedConfirmation: boolean;
  blockedReason: string | null;
  canExecute: boolean;
  gitopsOwner?: GitOpsOwner | null;
  /** This change for Git, if a patch can make it there. */
  gitPatch?: GitPatch | null;
}

export interface ActionExecutionResult {
  activityId: string;
  correlationId?: string;
  succeeded: boolean;
  message: string;
  error: ErrorDetail | null;
  updatedResourceVersion: string | null;
}

export interface ActivityEntry {
  id: string;
  timestamp: string;
  contextId: string;
  namespace: string | null;
  kind: string;
  name: string;
  action: string;
  summary: string;
  outcome: string;
  errorMessage: string | null;
  correlationId: string;
  /** Only for AI requests, and missing for those recorded by older versions. */
  ai?: AiRequestDetails | null;
}

export type EdgeKind =
  | 'ownerRef'
  | 'scheduledOn'
  | 'serviceSelector'
  | 'ingressBackend'
  | 'configRef';

export interface GraphNode {
  uid: string;
  apiVersion?: string;
  kind: string;
  plural?: string;
  name: string;
  namespace: string | null;
  health: HealthStatus;
  statusLabel: string;
  x: number;
  y: number;
}

export interface TypedEdge {
  id: string;
  sourceUid: string;
  targetUid: string;
  sourceLabel: string;
  targetLabel: string;
  sourceKind: string;
  targetKind: string;
  edgeKind: EdgeKind;
  provenanceField: string;
  provenanceDetail: string;
}

export interface DependencyGraph {
  contextId: ContextId;
  scope: NamespaceScope;
  nodes: GraphNode[];
  edges: TypedEdge[];
  /** Kinds that could not be read, so their connections are missing. */
  unread: UnreadSource[];
  layoutMs: number;
}

export interface FindingEvidence {
  source: string;
  field: string;
  message: string;
  observedAt: string | null;
}

export interface IncidentFinding {
  id: string;
  /** `past` is a Warning event about a problem that is over. */
  category: 'incident' | 'past' | 'hygiene';
  severity: 'critical' | 'warning' | 'info';
  title: string;
  summary: string;
  target: ResourceRef;
  evidence: FindingEvidence[];
  guidance: string;
  isHeuristicAdvice: boolean;
  firstSeen: string | null;
  lastSeen: string | null;
  occurrenceCount: number;
}

/** Findings from the resources that could be read, and the ones that could not. */
export interface IncidentReport {
  findings: IncidentFinding[];
  unread: UnreadSource[];
}

export interface UnreadSource {
  resource: string;
  error: ErrorDetail;
}

export interface ProjectDefinition {
  id: string;
  name: string;
  description: string;
  contextIds: string[];
  namespaces: string[];
  labelSelector: string | null;
  createdAt: string;
}

export interface LogLine {
  seq: number;
  timestamp: string | null;
  text: string;
}

export interface LogBatch {
  streamId: string;
  contextId: ContextId;
  generation: Generation;
  podName: string;
  containerName: string;
  lines: LogLine[];
  droppedCount: number;
  ended: boolean;
  error: ErrorDetail | null;
}

export interface PortForwardInfo {
  id: string;
  contextId: ContextId;
  namespace: string;
  podName: string;
  remotePort: number;
  localPort: number;
  bindAddress: string;
  active: boolean;
  startedAt: string;
}

export interface SearchResultItem {
  id: string;
  category: string;
  kind: string;
  title: string;
  subtitle: string;
  contextId: ContextId | null;
  namespace: string | null;
  resourceRef: ResourceRef | null;
  route: string | null;
  requiresWrite: boolean;
  score: number;
}

export interface UserPreferences {
  theme: 'system' | 'light' | 'dark';
  density: 'comfortable' | 'compact';
  writeModeTimeoutMinutes: number;
  reducedMotion: boolean;
  autoRefreshSeconds: number;
  zoomPercent: number;
  extraKubeconfigPaths: string[];
}

export interface HygieneRuleSummary {
  ruleKey: string;
  title: string;
  count: number;
}

export interface HomeOverview {
  contextId: ContextId;
  contextName: string;
  generation?: Generation;
  isDemo: boolean;
  kubernetesVersion: string | null;
  connectionState: RequestState;
  lastContactAt: string | null;
  error?: ErrorDetail | null;
  nodesState: RequestState;
  nodesTotal: number | null;
  nodesReady: number | null;
  podsState: RequestState;
  podsTotal: number | null;
  podsRunning: number | null;
  podsSucceeded?: number | null;
  podsFailing: number | null;
  podsPending: number | null;
  workloadsState: RequestState;
  workloadsTotal: number | null;
  workloadsDegraded: number | null;
  primaryWorkloadsTotal?: number | null;
  statefulsetsTotal?: number | null;
  statefulsetsDegraded?: number | null;
  daemonsetsTotal?: number | null;
  daemonsetsDegraded?: number | null;
  cronjobsTotal?: number | null;
  /** Kinds of workloads whose latest read failed. */
  workloadsUnread?: string[];
  eventsState: RequestState;
  warningEvents: EventSummary[];
  recentActivity: ActivityEntry[];
  incidentCount: number | null;
  hygieneCount: number | null;
  topIncidents?: IncidentFinding[];
  /** Resources that the incident check needs but could not read. */
  incidentsUnread: string[];
  topHygieneRules?: HygieneRuleSummary[];
  /** `null` if nothing that WackOps could read uses or offers GPUs, and it found no AI services. */
  gpus: GpuSummary | null;
}

/** What Home shows about GPUs and AI services. */
export interface GpuSummary {
  /** `null` if the nodes could not be read. */
  totals: GpuTotals | null;
  gpuNodes: number;
  /** What Pods get on these nodes, each kind once. */
  units: GpuUnit[];
  /** GPU Pods in scope that have no node. `null` if the Pods could not be read. */
  waiting: { pods: number; gpus: number } | null;
  /** AI services in scope. `null` if not every kind of them could be read. */
  services: { total: number; ready: number } | null;
}

export interface GpuTotals {
  allocatable: number;
  /** `null` if not all Pods could be read. */
  requested: number | null;
  /** The most whole GPUs that are free on one node, because a Pod cannot use GPUs of two nodes. */
  largestFree: number | null;
  /** Free shares and partitions. More than one rarely helps a Pod, and is often refused. */
  freeShares: number | null;
}

/** What a Pod gets when it asks for one of a resource. */
export type GpuUnit = 'gpu' | 'share' | 'partition';

export interface GpuSlots {
  resource: string;
  unit: GpuUnit;
  capacity: number;
  allocatable: number;
  requested: number | null;
  /** A DRA driver offers them, and not a device plugin. */
  isDevice: boolean;
}

/** A device that a Pod got through a ResourceClaim. */
export interface HeldDevice {
  name: string;
  resource: string;
  claim: string;
  /** Other Pods that use the same claim, and so the same device. */
  otherPods: number;
  /** It has a taint that keeps new Pods away. */
  isTainted: boolean;
}

/** A Pod that holds GPUs or waits for them. */
export interface GpuPod {
  target: ResourceRef;
  service: string | null;
  gpus: number;
  requests: Record<string, number>;
  /** How many of `gpus` come from each ResourceClaim. Pods in a namespace can share a claim. */
  claims: Record<string, number>;
  /** Only known if the Pod got them through Dynamic Resource Allocation (DRA). */
  devices: HeldDevice[];
  ready: boolean;
  health: HealthStatus;
  statusLabel: string;
  unscheduledReason: string | null;
}

export interface GpuPlatformPod {
  role: string;
  target: ResourceRef;
  health: HealthStatus;
  statusLabel: string;
}

export type GpuSharing = 'exclusive' | 'timeSlicing' | 'mps' | 'mig';

export interface GpuNode {
  target: ResourceRef;
  health: HealthStatus;
  statusLabel: string;
  /** Whether the scheduler can place new Pods here. */
  acceptsPods: boolean;
  model: string | null;
  family: string | null;
  memoryMib: number | null;
  driverVersion: string | null;
  cudaVersion: string | null;
  /** Physical GPUs. The slots can be more if Pods share GPUs. */
  gpuCount: number | null;
  sharing: GpuSharing | null;
  /** A DRA driver may offer GPUs here that WackOps does not know. */
  devicesUnknown: boolean;
  slots: GpuSlots[];
  pods: GpuPod[];
  platform: GpuPlatformPod[];
}

export interface StartStep {
  /** `load` runs from the start of the main container until the Pod is ready. */
  kind: 'modelFiles' | 'load';
  container: string;
  state: 'waiting' | 'running' | 'done' | 'failed' | 'lostReady';
  seconds: number | null;
  exitCode: number | null;
}

/** What a Pod that waits for a GPU competes for. */
export interface GpuClusterUse {
  totals: GpuTotals | null;
  /** Pods without a node that ask for GPUs. `null` if not all Pods could be read. */
  waiting: number | null;
}

export interface WorkloadPods {
  total: number;
  ready: number;
  gpus: number;
  nodes: string[];
  runtimeClass: string | null;
  start: StartStep[];
}

export interface WorkloadScaler {
  target: ResourceRef;
  min: number;
  /** The number of Pods while no trigger is active, if it is another one than `min`. */
  idle: number | null;
  max: number;
  state: 'active' | 'idle' | 'paused' | 'fallback' | 'notReady' | 'unknown';
  /** The number of Pods that it keeps while it is paused, if someone set one. */
  pausedAt: number | null;
  /** Paused only for this direction. It still keeps the number of Pods within its limits. */
  pausedDirection: 'in' | 'out' | 'both' | null;
  /** Why it is not ready or only partly works. */
  problem: string | null;
  triggers: string[];
}

/**
 * An AI service, or a Pod without one that uses GPUs or runs an AI server. Also a Deployment or
 * StatefulSet with such Pods that KEDA scaled to 0.
 */
export interface GpuWorkload {
  target: ResourceRef;
  health: HealthStatus;
  statusLabel: string;
  server: string | null;
  loadFailure: string | null;
  gitopsOwner: GitOpsOwner | null;
  /** The KEDA object that sets its number of Pods. */
  scaler: WorkloadScaler | null;
  /** `null` if the Pods could not be read. */
  pods: WorkloadPods | null;
}

export interface QueueQuota {
  resource: string;
  quota: number | null;
  /** `null` until Kueue reports it. */
  used: number | null;
  /** The part of `used` that belongs to other queues of its cohort. */
  borrowed: number | null;
}

export interface GpuQueue {
  target: ResourceRef;
  health: HealthStatus;
  statusLabel: string;
  quotas: QueueQuota[];
  cohort: string | null;
  /** Of all its workloads, also ones without GPUs. */
  waiting: number | null;
  admitted: number | null;
  /** Why it does not admit workloads, as Kueue reports it. */
  problem: string | null;
}

export interface QueuedWorkload {
  target: ResourceRef;
  /** What the workload stands for, such as `Job train`. */
  owner: string | null;
  requests: Record<string, number>;
  /** The LocalQueue. */
  queue: string | null;
  /** The queue that `queue` leads to, if it is known. */
  clusterQueue: string | null;
  reason: string | null;
}

export interface GpuOverview {
  /** `null` if the nodes could not be read. */
  totals: GpuTotals | null;
  nodes: GpuNode[];
  waiting: GpuPod[];
  workloads: GpuWorkload[];
  /** Kueue ClusterQueues with a quota for GPUs. */
  queues: GpuQueue[];
  /** What waits in a queue and asks for GPUs, without Pods that already are in `waiting`. */
  queued: QueuedWorkload[];
  /** Whether the Pods of all namespaces could be read. */
  podsComplete: boolean;
  /** Whether every kind of AI service that the cluster has could be read. */
  servicesComplete: boolean;
  unread: UnreadSource[];
}

/** A Pod that uses GPUs or runs an AI server. */
export interface GpuPodDetails {
  pod: GpuPod;
  server: string | null;
  runtimeClass: string | null;
  start: StartStep[];
}

export interface GpuDetails {
  /** The node itself, or the one that the Pod runs on. For a Pod, who else uses it is not read. */
  node: GpuNode | null;
  pod: GpuPodDetails | null;
  unread: UnreadSource[];
}

/** A part of a GPU with its own memory (MIG). Temperature and power exist only for the whole GPU. */
export interface GpuPartition {
  id: string;
  name: string;
  memoryUsedMib: number | null;
  memoryTotalMib: number | null;
  loadPercent: number | null;
  pods: string[];
}

/** What the exporter reports about one GPU right now. `null` if it does not report it. */
export interface GpuReading {
  id: string;
  name: string;
  memoryUsedMib: number | null;
  memoryTotalMib: number | null;
  loadPercent: number | null;
  temperatureCelsius: number | null;
  powerWatts: number | null;
  /** The GPU could not replace a broken part of its memory with a spare one. */
  repairFailed: boolean;
  /** The last error of the driver (XID). It stays after the problem is over. */
  lastErrorCode: number | null;
  /** Pods on this GPU, as `namespace/name`. */
  pods: string[];
  partitions: GpuPartition[];
}

export interface GpuNodeReadings {
  node: string;
  /** The Pod that reports them, as `namespace/name`. */
  exporter: string;
  gpus: GpuReading[];
  error: ErrorDetail | null;
}

export interface GpuLive {
  /** Whether the user turned this on for the cluster. */
  enabled: boolean;
  nodes: GpuNodeReadings[];
}

/** Set if the app could not open its database: this session keeps everything in memory only. */
export interface StorageProblem {
  reason: string;
  databasePath: string;
}

export interface DiagnosticsReport {
  appName: string;
  appVersion: string;
  osInfo: string;
  kubectlDependencyRequired: boolean;
  kubeconfigSources: string[];
  activeContexts: number;
  logDir: string;
  dataDir: string;
  recentLogs: string[];
  aiSummary?: string | null;
}

export type AppRoute =
  | 'home'
  | 'projects'
  | 'events'
  | 'incidents'
  | 'map'
  | 'gpu'
  | 'nodes'
  | 'pods'
  | 'workloads'
  | 'network'
  | 'configuration'
  | 'storage'
  | 'crds'
  | 'helm'
  | 'rbac'
  | 'activity'
  | 'diagnostics'
  | 'settings'
  | 'help';

export function formatAge(ageSeconds: number | null): string {
  if (ageSeconds === null || ageSeconds < 0) return '-';
  if (ageSeconds < 60) return `${ageSeconds}s`;
  const mins = Math.floor(ageSeconds / 60);
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 48) return `${hours}h`;
  const days = Math.floor(hours / 24);
  return `${days}d`;
}

export function formatRelativeTime(iso: string | null | undefined): string {
  if (!iso) return '-';
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return '-';
  const sec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  return formatAge(sec);
}

export function formatUtcTimestamp(iso: string | null | undefined): string {
  if (!iso) return '-';
  const dt = new Date(iso);
  if (Number.isNaN(dt.getTime())) return iso;
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${dt.getUTCFullYear()}-${pad(dt.getUTCMonth() + 1)}-${pad(dt.getUTCDate())} ${pad(dt.getUTCHours())}:${pad(dt.getUTCMinutes())}:${pad(dt.getUTCSeconds())} UTC`;
}

export function formatOutcomeLabel(outcome: string | null | undefined): string {
  if (!outcome) return 'Unknown';
  const parts = outcome.split(/[-_\s]+/).filter(Boolean);
  if (parts.length === 0) return 'Unknown';
  return parts.map((part) => part[0]!.toUpperCase() + part.slice(1).toLowerCase()).join(' ');
}

export function scopeLabel(scope: NamespaceScope): string {
  if (scope.kind === 'allNamespaces') return 'All namespaces';
  if (scope.kind === 'clusterScoped') return 'Cluster-scoped';
  return scope.namespace;
}

/** What may be wrong with a list of incidents if `unread` resources could not be read. */
export function incidentGapNote(unread: string[]): string {
  return `Some incidents may be missing or out of date. Could not read: ${unread.join(', ')}.`;
}

export function allowsNumericCount(state: RequestState): boolean {
  return state === 'live' || state === 'refreshing' || state === 'stale';
}

/** The tool that keeps an object as it is in Git or in a Helm release, and can undo live changes. */
export interface GitOpsOwner {
  tool: string;
  /** The Argo CD application, Flux object, Helm release or Fleet bundle. */
  app: string | null;
  appNamespace: string | null;
  /** The object that this one is created from. Git contains that one and not this one. */
  createdFrom: string | null;
  /** Git most likely contains values of a chart instead of the fields of this object. */
  usesHelm: boolean;
}

/** Such as "Argo CD: shop". */
export function gitOpsOwnerName({ tool, app }: GitOpsOwner): string {
  return app ? `${tool}: ${app}` : tool;
}

/** What happens to a live change of an object with this owner. */
export function gitOpsDriftWarning(owner: GitOpsOwner): string {
  const where = owner.createdFrom ? ` This object is created from ${owner.createdFrom}, so change that one.` : '';
  return owner.tool === 'Helm'
    ? `The next upgrade of this Helm release can undo a live change.${where}`
    : `${owner.tool} can undo a live change. Change it in Git to keep it.${where}`;
}

export interface AffectedObject {
  resource: ResourceRef;
  effect: string;
  /** It can stop working, or is deleted. */
  isLoss: boolean;
}

/** A change to look at without asking the cluster for it. */
export type SimulatedChange = 'delete' | 'restart' | 'scaleToZero';

/** What else a change affects. */
export interface BlastRadius {
  facts: string[];
  /** Why the change may not work out. */
  warnings: string[];
  affected: AffectedObject[];
  /** Kinds that could not be read, so objects of them can be missing. */
  unread: string[];
  /** The only namespace that was read, or null for all of them. */
  namespace: string | null;
}

/** A change as text for Git. WackOps does not write to Git. */
export interface GitPatch {
  kustomize: string;
  jsonPatch: string;
  description: string;
  notes: string[];
}

// ============================================================================
// Optional OpenAI-Compatible AI Assistant Types (ADR 0003)
// ============================================================================

export interface RedactionStats {
  secretsBlocked: number;
  envValues: number;
  jwts: number;
  vendorKeys: number;
  pemBlocks: number;
  urlCreds: number;
  headers: number;
  highEntropy: number;
  ipsHostsPii: number;
  strippedK8sFields: number;
}

export type AiProviderPreset =
  | 'openAi'
  | 'ollama'
  | 'liteLlm'
  | 'vllm'
  | 'openRouter'
  | 'custom';

export type AiAuthMode =
  | { mode: 'bearer' }
  | { mode: 'apiKeyHeader'; headerName: string }
  | { mode: 'none' };

export type AiProxyMode =
  | { mode: 'system' }
  | { mode: 'direct' }
  | { mode: 'custom'; url: string };

export type AiEndpointClass = 'loopback' | 'privateNetwork' | 'publicCloud';

export type AiContextEgressPolicy = 'allow' | 'ask' | 'block';

export type AiStructuredOutputMode = 'auto' | 'jsonSchema' | 'jsonObject' | 'promptOnly';

export interface AiSettings {
  enabled: boolean;
  defaultProfileId: string | null;
  includeEventsByDefault: boolean;
  includeLogsByDefault: boolean;
  includeYamlByDefault: boolean;
  includeTopologyByDefault: boolean;
  maxContextTokens: number;
  defaultLogTailLines: number;
  defaultMaxEvents: number;
  defaultContextPolicy: AiContextEgressPolicy;
  scrubNetworkAndPii: boolean;
  extraRedactedPrefixes: string[];
}

export interface AiProviderProfile {
  id: string;
  name: string;
  preset: AiProviderPreset;
  baseUrl: string;
  endpointClass: AiEndpointClass;
  model: string;
  authMode: AiAuthMode;
  proxyMode: AiProxyMode;
  structuredOutputMode: AiStructuredOutputMode;
  caCertPath: string | null;
  allowInsecureLanHttp: boolean;
  firstByteTimeoutSecs: number;
  maxOutputTokens: number;
  temperature: number;
  isDefault: boolean;
  hasApiKey: boolean;
  keyLast4: string | null;
  keyUpdatedAt: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface AiProviderProfileInput {
  id?: string | null;
  name: string;
  preset: AiProviderPreset;
  baseUrl: string;
  model: string;
  authMode: AiAuthMode;
  proxyMode: AiProxyMode;
  structuredOutputMode: AiStructuredOutputMode;
  caCertPath: string | null;
  allowInsecureLanHttp: boolean;
  firstByteTimeoutSecs: number;
  maxOutputTokens: number;
  temperature: number;
  isDefault: boolean;
}

export interface AiContextPolicyEntry {
  contextId: ContextId;
  policy: AiContextEgressPolicy;
  scrubNetworkAndPiiOverride: boolean | null;
  updatedAt: string;
}

export interface AiModelInfo {
  id: string;
  ownedBy: string | null;
  contextWindow: number | null;
}

export interface AiModelsResult {
  state: RequestState;
  models: AiModelInfo[];
  manualOverrideRecommended: boolean;
  note: string | null;
  error: ErrorDetail | null;
  durationMs: number;
}

export interface AiConnectionTestResult {
  state: RequestState;
  endpointClass: AiEndpointClass;
  normalizedBaseUrl: string;
  resolvedHost: string;
  modelChecked: string;
  modelsEndpointSupported: boolean;
  chatProbeOk: boolean;
  latencyMs: number;
  message: string;
  error: ErrorDetail | null;
}

export type AiTaskKind =
  | 'askQuestion'
  | 'diagnoseIncident'
  | 'analyzeLogs'
  | 'explainResource'
  | 'diagnoseRbac'
  | 'analyzeBlastRadius'
  | 'analyzeHelmDiff'
  | 'checkCluster';

export type AiAttachmentSpec =
  | { kind: 'resourceSummary'; target: ResourceRef }
  | { kind: 'resourceYaml'; target: ResourceRef }
  | { kind: 'resourceEvents'; target: ResourceRef; maxEvents?: number | null }
  | {
      kind: 'podLogs';
      namespace: string;
      podName: string;
      container?: string | null;
      previous?: boolean;
      lines: LogLine[];
    }
  | { kind: 'incidents'; findings: IncidentFinding[] }
  | {
      kind: 'rbacDenial';
      verb: string;
      group: string;
      resource: string;
      subresource?: string | null;
      namespace?: string | null;
      name?: string | null;
      reason: string;
    }
  | {
      kind: 'topologyNeighborhood';
      focus: ResourceRef;
      upstream: TypedEdge[];
      downstream: TypedEdge[];
      neighborSummaries?: string[];
    }
  | {
      kind: 'helmDiff';
      namespace: string;
      releaseName: string;
      fromRevision: number;
      toRevision: number;
      diff: HelmRevisionDiff;
    }
  | { kind: 'namespaceAccess'; namespace: string }
  | { kind: 'clusterOverview'; scope: NamespaceScope; overview: HomeOverview }
  | { kind: 'gpu'; pod: GpuPodDetails | null; nodes: GpuNode[]; cluster: GpuClusterUse | null; live: GpuLive | null }
  | { kind: 'conversation'; turns: AiConversationTurn[] };

/** A question of the user with the answer of the AI. */
export interface AiConversationTurn {
  question: string;
  answer: string;
  /** What the placeholders in the answer stand for, and those of all answers before it. */
  hiddenNames: HiddenName[];
}

export interface PrepareAiPromptRequest {
  contextId: ContextId;
  generation: Generation;
  taskKind: AiTaskKind;
  profileId?: string | null;
  userPrompt: string;
  attachments: AiAttachmentSpec[];
  disabledAttachmentIds?: string[];
  scrubNetworkAndPii?: boolean | null;
  /** Instead of the one in the settings. */
  maxContextTokens?: number | null;
}

export interface PreparedAttachmentPreview {
  id: string;
  label: string;
  kind: string;
  priority: number;
  bytes: number;
  estimatedTokens: number;
  included: boolean;
  /** There was no room for it. */
  leftOut: boolean;
  truncated: boolean;
  redactedPreview: string;
  redactionStats: RedactionStats;
}

/** A name or address that the AI only sees as a placeholder. */
export interface HiddenName {
  placeholder: string;
  value: string;
}

export interface PreparedPromptManifest {
  manifestId: string;
  contextId: ContextId;
  contextName: string;
  generation: Generation;
  taskKind: AiTaskKind;
  profileId: string;
  profileName: string;
  model: string;
  endpointHost: string;
  endpointClass: AiEndpointClass;
  allowInsecureLanHttp: boolean;
  egressPolicy: AiContextEgressPolicy;
  isProductionContext: boolean;
  scrubNetworkAndPii: boolean;
  hiddenNames: HiddenName[];
  userPromptRedacted: string;
  questionShortened: boolean;
  attachments: PreparedAttachmentPreview[];
  totalBytes: number;
  estimatedTokens: number;
  maxContextTokens: number;
  /** If evidence was shortened: the limit that takes all of it, or as much as possible. */
  roomierLimit: number | null;
  redactionStats: RedactionStats;
  warnings: string[];
  createdAt: string;
}

/** Names what does not fit the size limit, or fits it only in part. */
export function missingEvidence(manifest: PreparedPromptManifest | null): string | null {
  const labels = (of: (a: PreparedAttachmentPreview) => boolean) =>
    manifest?.attachments?.filter(of).map((a) => a.label).join(', ');
  const shortened = [manifest?.questionShortened && 'your question', labels((a) => a.truncated)]
    .filter(Boolean)
    .join(', ');
  const leftOut = labels((a) => a.leftOut);
  return [shortened && `Shortened: ${shortened}.`, leftOut && `Left out: ${leftOut}.`].filter(Boolean).join(' ') || null;
}

export interface AiCitation {
  tag: string;
  kind: 'log' | 'yaml' | 'event' | 'resource' | 'helm' | 'rbac' | string;
  targetLabel: string;
  logSeq?: number | null;
  yamlPath?: string | null;
  eventReason?: string | null;
  resourceKind?: string | null;
  resourceName?: string | null;
  resourceNamespace?: string | null;
  verified: boolean;
}

export type AiDraftRemediation =
  | {
      kind: 'scale';
      title: string;
      rationale: string;
      target: ResourceRef;
      desiredReplicas: number;
    }
  | {
      kind: 'restart';
      title: string;
      rationale: string;
      target: ResourceRef;
    }
  | {
      kind: 'patchConfigMap';
      title: string;
      rationale: string;
      target: ResourceRef;
      configMapData: Record<string, string>;
    }
  | {
      kind: 'applyYamlPatch';
      title: string;
      rationale: string;
      target: ResourceRef;
      yamlContent: string;
    }
  | {
      kind: 'createYaml';
      title: string;
      rationale: string;
      target: ResourceRef;
      yamlContent: string;
    }
  | {
      kind: 'diagnosticExec';
      title: string;
      rationale: string;
      namespace: string;
      podName: string;
      container?: string | null;
      command: string[];
    };

export interface AiAnalysisStructuredResult {
  summary: string;
  rootCauseHypotheses: string[];
  recommendedChecks: string[];
  citations: AiCitation[];
  drafts: AiDraftRemediation[];
  /** Questions that the AI suggests to ask next. */
  followUps: string[];
  rawMarkdown: string;
  structuredModeUsed: string;
}

/** How an AI answer ended. Everything but `finished` means that it is incomplete. */
export type AiAnswerEnd = 'finished' | 'tokenLimit' | 'contentFilter' | 'interrupted';

export interface AiTokenUsage {
  promptTokens?: number | null;
  completionTokens?: number | null;
  totalTokens?: number | null;
}

export interface AiRequestDetails {
  target: string | null;
  profileName: string;
  model: string;
  endpointClass: AiEndpointClass;
  egressPolicy: AiContextEgressPolicy;
  pseudonymized: boolean;
  attachmentKinds: string[];
  contextBytes: number;
  redactions: number;
  durationMs: number;
  end: AiAnswerEnd | null;
  usage: AiTokenUsage | null;
  citations: number | null;
}

export type AiStreamPayload =
  | {
      type: 'started';
      model: string;
      endpointHost: string;
      endpointClass: AiEndpointClass;
    }
  | {
      type: 'delta';
      text: string;
    }
  | {
      type: 'completed';
      result: AiAnalysisStructuredResult;
      usage?: AiTokenUsage | null;
      durationMs: number;
      end: AiAnswerEnd;
    }
  | {
      type: 'cancelled';
      partialText: string;
      reason: string;
    }
  | {
      type: 'error';
      state: RequestState;
      error: ErrorDetail;
      partialText: string;
    };

export interface AiStreamEnvelope {
  streamId: string;
  manifestId: string;
  contextId: ContextId;
  generation: Generation;
  seq: number;
  payload: AiStreamPayload;
}

export type AiAvailability = 'unconfigured' | 'disabled' | 'ready';

export function totalRedactions(stats: RedactionStats | null | undefined): number {
  if (!stats) return 0;
  return (
    stats.secretsBlocked +
    stats.envValues +
    stats.jwts +
    stats.vendorKeys +
    stats.pemBlocks +
    stats.urlCreds +
    stats.headers +
    stats.highEntropy +
    stats.ipsHostsPii +
    stats.strippedK8sFields
  );
}
