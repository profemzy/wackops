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

export interface ContainerSummary {
  name: string;
  image: string;
  ready: boolean;
  state: string;
  reason: string | null;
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
  secretKeys: MaskedSecretKey[] | null;
  configData: Record<string, string> | null;
  metricsNote: string;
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
}

export interface ActionPreview {
  previewId: string;
  contextId: ContextId;
  target: ResourceRef;
  mutationKind: MutationKind;
  summary: string;
  impactLines: string[];
  diffLines: SemanticDiffLine[];
  dryRunPassed: boolean;
  dryRunMessage: string;
  rbacVerdict: RbacVerdict;
  writeModeActive: boolean;
  isNoop: boolean;
  requiresTypedConfirmation: boolean;
  blockedReason: string | null;
  canExecute: boolean;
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
  category: 'incident' | 'hygiene';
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
  daemonsetsTotal?: number | null;
  cronjobsTotal?: number | null;
  warningEvents: EventSummary[];
  recentActivity: ActivityEntry[];
  incidentCount: number | null;
  hygieneCount: number | null;
  topIncidents?: IncidentFinding[];
  topHygieneRules?: HygieneRuleSummary[];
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
}

export type AppRoute =
  | 'home'
  | 'projects'
  | 'events'
  | 'incidents'
  | 'map'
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

export function allowsNumericCount(state: RequestState): boolean {
  return state === 'live' || state === 'refreshing' || state === 'stale';
}
