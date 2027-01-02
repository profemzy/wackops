import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import {
  Activity,
  AlertTriangle,
  Box,
  Cpu,
  Check,
  ChevronDown,
  FileCode2,
  FolderKanban,
  GitFork,
  HardDrive,
  HelpCircle,
  Home,
  Layers,
  Lock,
  Monitor,
  Moon,
  Network,
  Package,
  RefreshCw,
  Search,
  Server,
  Settings,
  ShieldAlert,
  ShieldCheck,
  Sliders,
  Stethoscope,
  Sun,
} from 'lucide-react';
import { getApi, isTauriRuntime } from '@/api/client';
import { TitleBar } from '@/components/TitleBar';
import { RequestStatePill } from '@/components/StatusBadge';
import { CommandPalette } from '@/components/CommandPalette';
import { MutationPreviewDialog } from '@/components/MutationPreviewDialog';
import { WriteModeDialog } from '@/components/WriteModeDialog';
import { ToastRegion, type ToastItem } from '@/components/ToastRegion';
import { ShortcutsDialog } from '@/components/ShortcutsDialog';
import {
  ResourceInspector,
  type InspectorAiTrigger,
  type InspectorDock,
  type InspectorTab,
} from '@/components/inspector/ResourceInspector';
import { HomeView } from '@/views/HomeView';
import { ResourceListView, type ResourceSection, type WorkloadsTabCounts } from '@/views/ResourceListView';
import { EventsView } from '@/views/EventsView';
import { HelmView } from '@/views/HelmView';
import { RbacView, type ExternalRbacDenialTrigger } from '@/views/RbacView';
import { IncidentLensView } from '@/views/IncidentLensView';
import { DependencyMapView } from '@/views/DependencyMapView';
import { GpuAiView } from '@/views/GpuAiView';
import { ProjectsView } from '@/views/ProjectsView';
import { ActivityView } from '@/views/ActivityView';
import { DiagnosticsView } from '@/views/DiagnosticsView';
import { SettingsView } from '@/views/SettingsView';
import { HelpView } from '@/views/HelpView';
import type {
  ActionPreview,
  AiAvailability,
  AiContextPolicyEntry,
  AiProviderProfile,
  AiSettings,
  AppRoute,
  ContextInfo,
  ErrorDetail,
  Generation,
  GpuTotals,
  HomeOverview,
  IncidentFinding,
  MutationRequest,
  NamespaceScope,
  RequestState,
  ResourceRef,
  SearchResultItem,
  StorageProblem,
  UserPreferences,
  WriteModeState,
} from '@/types/ipc';
import { allowsNumericCount, scopeLabel } from '@/types/ipc';
import { readLayoutSetting } from './layoutStorage';
import { shortcut } from '@/platform';

const NAV_GROUPS: Array<{
  title: string;
  items: Array<{ route: AppRoute; label: string; Icon: typeof Home }>;
}> = [
  {
    title: 'Observe',
    items: [
      { route: 'home', label: 'Home', Icon: Home },
      { route: 'projects', label: 'Projects', Icon: FolderKanban },
      { route: 'events', label: 'Events', Icon: AlertTriangle },
      { route: 'incidents', label: 'Incident Lens', Icon: ShieldAlert },
      { route: 'map', label: 'Dependency Map', Icon: GitFork },
      { route: 'gpu', label: 'GPU & AI', Icon: Cpu },
    ],
  },
  {
    title: 'Resources',
    items: [
      { route: 'nodes', label: 'Nodes', Icon: Server },
      { route: 'pods', label: 'Pods', Icon: Box },
      { route: 'workloads', label: 'Workloads', Icon: Layers },
      { route: 'network', label: 'Network', Icon: Network },
      { route: 'configuration', label: 'Configuration', Icon: Sliders },
      { route: 'storage', label: 'Storage', Icon: HardDrive },
      { route: 'crds', label: 'Custom Resources', Icon: FileCode2 },
      { route: 'helm', label: 'Helm', Icon: Package },
      { route: 'rbac', label: 'Access / RBAC', Icon: ShieldCheck },
    ],
  },
  {
    title: 'Utilities',
    items: [
      { route: 'activity', label: 'Session Activity', Icon: Activity },
      { route: 'diagnostics', label: 'Diagnostics', Icon: Stethoscope },
    ],
  },
];

function errorText(err: unknown): string {
  return typeof err === 'object' && err && 'message' in err
    ? String((err as { message: unknown }).message)
    : String(err);
}

interface NavLiveCounts {
  contextId: string;
  /** Empty for all namespaces. */
  namespace: string;
  nodesTotal: number | null;
  podsTotal: number | null;
  podsFailing: number | null;
  workloadsTotal: number | null;
  workloadsBreakdown: WorkloadsTabCounts | null;
  incidentCount: number | null;
  gpus: GpuTotals | null;
}

function normalizeZoom(value: number | undefined | null): number {
  const n = typeof value === 'number' && Number.isFinite(value) ? value : 100;
  return Math.max(80, Math.min(200, Math.round(n / 10) * 10));
}

function readStoredNumber(name: string, fallback: number, min: number, max: number): number {
  const raw = readLayoutSetting(name);
  const num = raw ? Number(raw) : NaN;
  return Number.isFinite(num) ? Math.max(min, Math.min(max, Math.round(num))) : fallback;
}

function readStoredDock(): InspectorDock {
  return readLayoutSetting('inspectorDock') === 'bottom' ? 'bottom' : 'right';
}

function normalizeTheme(value: unknown): UserPreferences['theme'] {
  return value === 'light' || value === 'dark' || value === 'system' ? value : 'system';
}

function resolveBrowserSystemTheme(): 'light' | 'dark' {
  return window.matchMedia?.('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
}

export function App() {
  const [route, setRoute] = useState<AppRoute>('home');
  const [contexts, setContexts] = useState<ContextInfo[]>([]);
  const [activeContextId, setActiveContextId] = useState<string | null>(null);
  const [generation, setGeneration] = useState<Generation>(1);
  const [engineGeneration, setEngineGeneration] = useState<Generation>(1);
  const [scope, setScope] = useState<NamespaceScope>({ kind: 'allNamespaces' });
  const [namespaces, setNamespaces] = useState<string[]>([]);
  const [recentNamespaces, setRecentNamespaces] = useState<string[]>([]);
  const [writeMode, setWriteMode] = useState<WriteModeState | null>(null);
  const [preferences, setPreferences] = useState<UserPreferences>({
    theme: 'system',
    density: 'comfortable',
    writeModeTimeoutMinutes: 15,
    reducedMotion: false,
    autoRefreshSeconds: 30,
    zoomPercent: 100,
    extraKubeconfigPaths: [],
  });
  const preferencesRef = useRef(preferences);
  preferencesRef.current = preferences;

  // Workbench layout & inspector state
  const [railCollapsed, setRailCollapsed] = useState<boolean>(() =>
    readLayoutSetting('railCollapsed') === 'true',
  );
  const [isNarrowViewport, setIsNarrowViewport] = useState<boolean>(() =>
    Boolean(window.matchMedia?.('(max-width: 1120px)').matches),
  );
  const [selectedResource, setSelectedResource] = useState<ResourceRef | null>(null);
  const [requestedInspectorTab, setRequestedInspectorTab] = useState<InspectorTab | null>(null);
  const [tabRequestSeq, setTabRequestSeq] = useState(0);
  const [siblingRefs, setSiblingRefs] = useState<ResourceRef[]>([]);
  const [inspectorPinned, setInspectorPinned] = useState(false);
  const [inspectorDock, setInspectorDock] = useState<InspectorDock>(() => readStoredDock());
  const [inspectorMaximized, setInspectorMaximized] = useState(false);
  const [inspectorWidth, setInspectorWidth] = useState<number>(() =>
    readStoredNumber('inspectorWidth', 540, 360, 1400),
  );
  const [inspectorHeight, setInspectorHeight] = useState<number>(() =>
    readStoredNumber('inspectorHeight', 380, 220, 900),
  );
  const [systemTheme, setSystemTheme] = useState<'light' | 'dark'>(() => resolveBrowserSystemTheme());
  const [liveAnnouncement, setLiveAnnouncement] = useState('');
  const [storageProblem, setStorageProblem] = useState<StorageProblem | null>(null);

  // Transient UI state
  const [contextMenuOpen, setContextMenuOpen] = useState(false);
  const [contextFilter, setContextFilter] = useState('');
  const [nsMenuOpen, setNsMenuOpen] = useState(false);
  const [nsFilter, setNsFilter] = useState('');
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const [writeConfirmOpen, setWriteConfirmOpen] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [navCounts, setNavCounts] = useState<NavLiveCounts | null>(null);
  const countsNamespace = scope.kind === 'single' ? scope.namespace : '';
  const countsKey = `${activeContextId}|${generation}|${countsNamespace}`;
  const countsKeyRef = useRef(countsKey);
  countsKeyRef.current = countsKey;
  const countsNamespaceRef = useRef(countsNamespace);
  countsNamespaceRef.current = countsNamespace;
  /** The key that the numbers belong to, or the one that is being read. */
  const countsReadForRef = useRef<string | null>(null);
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const [nowMs, setNowMs] = useState(() => Date.now());

  // Guarded mutation preview state
  const [pendingMutationReq, setPendingMutationReq] = useState<MutationRequest | null>(null);
  const [pendingPreview, setPendingPreview] = useState<ActionPreview | null>(null);
  const [executingMutation, setExecutingMutation] = useState(false);
  const [refreshingPreview, setRefreshingPreview] = useState(false);
  const [mutationError, setMutationError] = useState<{ title: string; message: string } | null>(null);

  // Optional AI Assistant state (strictly local SQLite metadata on startup; zero AI network calls)
  const [aiSettings, setAiSettings] = useState<AiSettings>({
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
    scrubNetworkAndPii: true,
    extraRedactedPrefixes: [],
  });
  const [aiProfiles, setAiProfiles] = useState<AiProviderProfile[]>([]);
  const [aiContextPolicies, setAiContextPolicies] = useState<AiContextPolicyEntry[]>([]);
  const [inspectorAiTrigger, setInspectorAiTrigger] = useState<InspectorAiTrigger | null>(null);
  const [clusterCheckRequested, setClusterCheckRequested] = useState(false);
  const [externalRbacDenial, setExternalRbacDenial] = useState<ExternalRbacDenialTrigger | null>(null);
  const aiTriggerSeqRef = useRef(0);
  const aiStreamCtrlRef = useRef<{ streaming: boolean; stop: () => void; inUse: boolean }>({
    streaming: false,
    stop: () => {},
    inUse: false,
  });

  const aiAvailability: AiAvailability = useMemo(() => {
    if (aiProfiles.length === 0) return 'unconfigured';
    if (!aiSettings.enabled) return 'disabled';
    return 'ready';
  }, [aiProfiles.length, aiSettings.enabled]);

  const refreshAiState = useCallback(async () => {
    try {
      const api = getApi();
      if (typeof api.getAiSettings !== 'function') return;
      const [s, p, c] = await Promise.all([
        api.getAiSettings(),
        api.listAiProfiles(),
        api.listAiContextPolicies(),
      ]);
      setAiSettings(s);
      setAiProfiles(p);
      setAiContextPolicies(c);
    } catch {
      // Keep default unconfigured/disabled state on error
    }
  }, []);

  const activeContext = useMemo(
    () => contexts.find((c) => c.id === activeContextId) ?? null,
    [contexts, activeContextId],
  );
  const activeContextIdRef = useRef<string | null>(null);
  const contextSwitchSeqRef = useRef(0);
  const syncSeqRef = useRef(0);
  const syncSeqByCtxRef = useRef<Map<string, number>>(new Map());
  const ctxMenuWrapRef = useRef<HTMLDivElement>(null);
  const ctxTriggerRef = useRef<HTMLButtonElement>(null);
  const nsMenuWrapRef = useRef<HTMLDivElement>(null);
  const nsTriggerRef = useRef<HTMLButtonElement>(null);

  // Dismiss context / namespace dropdowns when clicking outside
  useEffect(() => {
    if (!contextMenuOpen && !nsMenuOpen) return undefined;
    const onMouseDown = (e: MouseEvent) => {
      const targetNode = e.target as Node | null;
      if (contextMenuOpen && ctxMenuWrapRef.current && targetNode && !ctxMenuWrapRef.current.contains(targetNode)) {
        setContextMenuOpen(false);
      }
      if (nsMenuOpen && nsMenuWrapRef.current && targetNode && !nsMenuWrapRef.current.contains(targetNode)) {
        setNsMenuOpen(false);
      }
    };
    window.addEventListener('mousedown', onMouseDown);
    return () => window.removeEventListener('mousedown', onMouseDown);
  }, [contextMenuOpen, nsMenuOpen]);

  const reportContextFreshness = useCallback(
    (
      ctxId: string,
      state: RequestState,
      lastContactAt: string | null,
      error?: ErrorDetail | null,
    ) => {
      // Only update global cluster connection state for cluster-level connectivity signals;
      // per-resource 403/404 errors stay scoped to the requesting view.
      if (state !== 'live' && state !== 'offline' && state !== 'stale') return;
      if (state === 'offline') {
        setNavCounts((prev) => (prev?.contextId === ctxId ? null : prev));
      }
      setContexts((prev) =>
        prev.map((c) => {
          if (c.id !== ctxId) return c;
          if (state === 'live') {
            return {
              ...c,
              connectionState: 'live',
              lastContactAt: lastContactAt ?? new Date().toISOString(),
              lastError: null,
            };
          }
          if (state === 'offline') {
            return {
              ...c,
              connectionState: 'offline',
              lastError: error ?? c.lastError,
            };
          }
          return {
            ...c,
            connectionState: 'stale',
            lastContactAt: lastContactAt ?? c.lastContactAt,
            lastError: error ?? c.lastError,
          };
        }),
      );
    },
    [],
  );

  const shownCounts =
    navCounts?.contextId === activeContextId && navCounts?.namespace === countsNamespace ? navCounts : null;

  const handleOverviewLoaded = useCallback((overview: HomeOverview) => {
    if (overview.contextId !== activeContextIdRef.current) return;
    countsReadForRef.current = countsKeyRef.current;
    if (overview.connectionState === 'offline') {
      setNavCounts(null);
      return;
    }
    setNavCounts({
      contextId: overview.contextId,
      namespace: countsNamespaceRef.current,
      nodesTotal: allowsNumericCount(overview.nodesState) ? overview.nodesTotal : null,
      podsTotal: allowsNumericCount(overview.podsState) ? overview.podsTotal : null,
      podsFailing: allowsNumericCount(overview.podsState) ? overview.podsFailing : null,
      workloadsTotal: allowsNumericCount(overview.workloadsState)
        ? (overview.primaryWorkloadsTotal ?? overview.workloadsTotal)
        : null,
      workloadsBreakdown: allowsNumericCount(overview.workloadsState)
        ? {
            deployments: overview.workloadsTotal,
            statefulsets: overview.statefulsetsTotal ?? null,
            daemonsets: overview.daemonsetsTotal ?? null,
            cronjobs: overview.cronjobsTotal ?? null,
          }
        : null,
      incidentCount: allowsNumericCount(overview.podsState) ? overview.incidentCount : null,
      gpus: overview.gpus?.totals ?? null,
    });
  }, []);

  // Home reads the numbers of the sidebar itself. Other pages need them too after a sync or a change.
  useEffect(() => {
    // The ref changes first when another cluster is chosen
    if (!activeContextId || activeContextIdRef.current !== activeContextId) return;
    if (route === 'home' || countsReadForRef.current === countsKey) return;
    countsReadForRef.current = countsKey;
    getApi()
      .getHomeOverview(activeContextId, generation, scope)
      .then((overview) => {
        if (countsKeyRef.current === countsKey) handleOverviewLoaded(overview);
      })
      .catch(() => {
        if (countsKeyRef.current !== countsKey) return;
        countsReadForRef.current = null;
        setNavCounts(null);
      });
  }, [activeContextId, countsKey, generation, handleOverviewLoaded, route, scope]);

  const addToast = useCallback((tone: ToastItem['tone'], title: string, detail?: string) => {
    const id = `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    setToasts((prev) => [...prev.slice(-3), { id, tone, title, detail }]);
    if (tone !== 'danger') {
      window.setTimeout(() => {
        setToasts((prev) => prev.filter((t) => t.id !== id));
      }, 4500);
    }
  }, []);

  const dismissToast = useCallback((id: string) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  // Track narrow viewport so TitleBar sidebar toggle reflects forced-compact rail accurately
  useEffect(() => {
    const mq = window.matchMedia?.('(max-width: 1120px)');
    if (!mq) return undefined;
    setIsNarrowViewport(mq.matches);
    const onChange = (e: MediaQueryListEvent) => setIsNarrowViewport(e.matches);
    mq.addEventListener?.('change', onChange);
    return () => mq.removeEventListener?.('change', onChange);
  }, []);

  // Track Windows/OS system theme: Tauri native window theme() / onThemeChanged is authoritative in desktop builds;
  // matchMedia serves as fallback in non-Tauri browser/test runtimes.
  useEffect(() => {
    let active = true;
    let unlistenNative: (() => void) | undefined;

    if (isTauriRuntime()) {
      const win = getCurrentWindow();
      void win
        .theme()
        .then((t) => {
          if (active && (t === 'dark' || t === 'light')) {
            setSystemTheme(t);
          }
        })
        .catch(() => {});
      void win
        .onThemeChanged(({ payload }) => {
          if (active && (payload === 'dark' || payload === 'light')) {
            setSystemTheme(payload);
          }
        })
        .then((fn) => {
          if (active) unlistenNative = fn;
          else fn();
        })
        .catch(() => {});
      return () => {
        active = false;
        unlistenNative?.();
      };
    }

    const mq = window.matchMedia?.('(prefers-color-scheme: dark)');
    const onMqChange = () => {
      if (active) setSystemTheme(mq.matches ? 'dark' : 'light');
    };
    mq?.addEventListener?.('change', onMqChange);
    return () => {
      active = false;
      mq?.removeEventListener?.('change', onMqChange);
    };
  }, []);

  // Apply resolved theme, density, and reduced motion to root element (and cache for FOUC-free startup)
  const effectiveTheme: 'light' | 'dark' =
    preferences.theme === 'system' ? systemTheme : preferences.theme;

  useEffect(() => {
    const root = document.documentElement;
    root.dataset.theme = effectiveTheme;
    root.dataset.density = preferences.density;
    root.dataset.reducedMotion = String(preferences.reducedMotion);
    try {
      window.localStorage?.setItem('wackops.cachedTheme', effectiveTheme);
    } catch {
      // ignore
    }
  }, [effectiveTheme, preferences.density, preferences.reducedMotion]);

  const handleToggleRail = useCallback(() => {
    if (isNarrowViewport) return;
    setRailCollapsed((prev) => {
      const next = !prev;
      try {
        window.localStorage?.setItem('wackops.railCollapsed', String(next));
      } catch {
        // ignore
      }
      setLiveAnnouncement(next ? 'Sidebar folded' : 'Sidebar expanded');
      return next;
    });
  }, [isNarrowViewport]);

  const handleToggleInspectorDock = useCallback(() => {
    setInspectorMaximized(false);
    setInspectorDock((prev) => {
      const next: InspectorDock = prev === 'right' ? 'bottom' : 'right';
      try {
        window.localStorage?.setItem('wackops.inspectorDock', next);
      } catch {
        // ignore
      }
      setLiveAnnouncement(next === 'bottom' ? 'Inspector docked to bottom' : 'Inspector docked to right');
      return next;
    });
  }, []);

  const handleResizeInspectorWidth = useCallback((nextWidth: number, commit = true) => {
    setInspectorWidth(nextWidth);
    if (commit) {
      try {
        window.localStorage?.setItem('wackops.inspectorWidth', String(nextWidth));
      } catch {
        // ignore
      }
    }
  }, []);

  const handleResizeInspectorHeight = useCallback((nextHeight: number, commit = true) => {
    setInspectorHeight(nextHeight);
    if (commit) {
      try {
        window.localStorage?.setItem('wackops.inspectorHeight', String(nextHeight));
      } catch {
        // ignore
      }
    }
  }, []);

  const handleOpenResource = useCallback((ref: ResourceRef, preferredTab?: InspectorTab) => {
    setSelectedResource(ref);
    if (preferredTab) {
      setRequestedInspectorTab(preferredTab);
      setTabRequestSeq((s) => s + 1);
    }
  }, []);

  // Tick remaining Write Mode countdown every 15 seconds while armed
  useEffect(() => {
    if (!writeMode?.enabled || !writeMode.expiresAt) return undefined;
    setNowMs(Date.now());
    const interval = window.setInterval(() => setNowMs(Date.now()), 15_000);
    return () => window.clearInterval(interval);
  }, [writeMode?.enabled, writeMode?.expiresAt]);

  const writeModeMinutesLeft = useMemo(() => {
    if (!writeMode?.enabled || !writeMode.expiresAt) return null;
    const ms = new Date(writeMode.expiresAt).getTime() - nowMs;
    if (!Number.isFinite(ms) || ms <= 0) return null;
    return Math.max(1, Math.ceil(ms / 60_000));
  }, [writeMode?.enabled, writeMode?.expiresAt, nowMs]);

  // Automatically lock Write Mode in UI when backend expiry time elapses
  useEffect(() => {
    if (!writeMode?.enabled || !writeMode.expiresAt || !activeContextId) return;
    const msRemaining = new Date(writeMode.expiresAt).getTime() - Date.now();
    const delay = Math.max(500, msRemaining + 250);
    const timer = window.setTimeout(async () => {
      try {
        const refreshed = await getApi().getWriteMode(activeContextId);
        if (activeContextIdRef.current === activeContextId) {
          setWriteMode(refreshed);
          if (!refreshed.enabled) {
            addToast('info', 'Write Mode auto-locked', 'Returned to Read-Only mode after timeout.');
          }
        }
      } catch {
        // ignore transient refresh failure
      }
    }, delay);
    return () => window.clearTimeout(timer);
  }, [writeMode, activeContextId, addToast]);

  const syncContextNow = useCallback(
    async (ctxId: string, showToast: boolean) => {
      const seq = ++syncSeqRef.current;
      syncSeqByCtxRef.current.set(ctxId, seq);
      setSyncing(true);
      try {
        const res = await getApi().syncContext(ctxId);
        // Ignore superseded sync responses for this context
        if (syncSeqByCtxRef.current.get(ctxId) !== seq) return;
        if (res.state === 'live' && res.data) {
          setContexts((prev) => prev.map((c) => (c.id === ctxId ? res.data! : c)));
          if (activeContextIdRef.current !== ctxId || syncSeqRef.current !== seq) return;
          if (typeof res.generation === 'number') {
            setEngineGeneration(res.generation);
          }
          const nsRes = await getApi().listNamespaces(ctxId, res.generation);
          if (activeContextIdRef.current !== ctxId || syncSeqRef.current !== seq) return;
          if (nsRes.data) setNamespaces(nsRes.data);
          setGeneration((g) => g + 1);
          if (showToast) {
            addToast(
              'healthy',
              `Synced ${res.data.name}`,
              `Kubernetes ${res.data.kubernetesVersion ?? 'API'} verified.`,
            );
          }
        } else {
          if (!allowsNumericCount(res.state)) {
            setNavCounts((prev) => (prev?.contextId === ctxId ? null : prev));
          }
          setContexts((prev) =>
            prev.map((c) =>
              c.id === ctxId
                ? {
                    ...c,
                    connectionState: res.state,
                    lastContactAt: res.lastSuccessAt ?? c.lastContactAt,
                    lastError: res.error,
                  }
                : c,
            ),
          );
          if (activeContextIdRef.current === ctxId && syncSeqRef.current === seq) {
            if (showToast) {
              addToast(
                'danger',
                `Sync failed for ${ctxId} (${res.state})`,
                res.error?.message ?? 'Cluster API could not be reached.',
              );
            }
          }
        }
      } catch (err) {
        if (syncSeqByCtxRef.current.get(ctxId) !== seq) return;
        if (activeContextIdRef.current === ctxId && syncSeqRef.current === seq) {
          reportContextFreshness(ctxId, 'offline', null, {
            code: 'SYNC_ERROR',
            message: String(err),
            httpStatus: null,
            retryable: true,
            nextStep: 'Retry cluster sync.',
            correlationId: 'local',
          });
        }
      } finally {
        if (syncSeqRef.current === seq) {
          setSyncing(false);
        }
      }
    },
    [addToast, reportContextFreshness],
  );

  const handleSelectContext = useCallback(
    async (ctxId: string) => {
      const switchSeq = ++contextSwitchSeqRef.current;
      syncSeqRef.current += 1;
      setSyncing(false);
      setContextMenuOpen(false);
      setSelectedResource(null);
      setInspectorPinned(false);
      setInspectorMaximized(false);
      setSiblingRefs([]);
      setNavCounts(null);
      setNamespaces([]);
      setRecentNamespaces([]);
      setScope({ kind: 'allNamespaces' });
      activeContextIdRef.current = ctxId;
      const [nextGen, info, wm] = await getApi().selectContext(ctxId);
      if (contextSwitchSeqRef.current !== switchSeq) return;
      setActiveContextId(ctxId);
      setGeneration(nextGen);
      setEngineGeneration(nextGen);
      setWriteMode(wm);
      if (info) {
        setContexts((prev) =>
          prev.map((c) =>
            c.id === ctxId
              ? {
                  ...info,
                  connectionState: info.isDemo ? info.connectionState : 'loading',
                }
              : c,
          ),
        );
      }
      setLiveAnnouncement(`Switched context to ${ctxId}. Read-Only mode active. Inspector cleared.`);
      void syncContextNow(ctxId, false);
    },
    [syncContextNow],
  );

  // Initial startup bootstrap (shell renders immediately; network populates asynchronously)
  const bootstrappedRef = useRef(false);
  useEffect(() => {
    if (bootstrappedRef.current) return;
    bootstrappedRef.current = true;
    void getApi()
      .getStorageProblem()
      .then(setStorageProblem, () => {});
    (async () => {
      try {
        const [prefs, ctxList] = await Promise.all([
          getApi().loadPreferences(),
          getApi().listContexts(),
        ]);
        void refreshAiState();
        const normalizedPrefs: UserPreferences = {
          ...prefs,
          theme: normalizeTheme(prefs.theme),
          zoomPercent: normalizeZoom(prefs.zoomPercent),
        };
        setPreferences(normalizedPrefs);
        preferencesRef.current = normalizedPrefs;
        if (normalizedPrefs.zoomPercent !== 100) {
          await getApi()
            .setZoomLevel(normalizedPrefs.zoomPercent)
            .then(() => {
              document.documentElement.style.zoom = '';
            })
            .catch(() => {
              document.documentElement.style.zoom = `${normalizedPrefs.zoomPercent}%`;
            });
        }
        setContexts(ctxList);
        const preferred = ctxList.find((c) => c.isCurrent) ?? ctxList[0];
        if (preferred) {
          await handleSelectContext(preferred.id);
        }
      } catch {
        // Stay truthful in empty/offline state
      }
    })();
  }, [handleSelectContext, refreshAiState]);

  const handleChangeScope = useCallback(
    async (nextScope: NamespaceScope) => {
      setNsMenuOpen(false);
      setScope(nextScope);
      const nextGen = await getApi().setNamespaceScope(nextScope);
      setGeneration(nextGen);
      setEngineGeneration(nextGen);
      if (nextScope.kind === 'single') {
        setRecentNamespaces((prev) => [nextScope.namespace, ...prev.filter((n) => n !== nextScope.namespace)].slice(0, 5));
      }
      // Automatic out-of-scope inspector clearing rule
      if (
        selectedResource &&
        nextScope.kind === 'single' &&
        selectedResource.namespace !== null &&
        selectedResource.namespace !== nextScope.namespace
      ) {
        if (aiStreamCtrlRef.current.inUse) {
          setLiveAnnouncement(
            `The details stay open to keep the AI answer, but the resource is outside namespace ${nextScope.namespace}.`,
          );
          return;
        }
        setSelectedResource(null);
        setInspectorMaximized(false);
        setLiveAnnouncement(`Inspector cleared: resource is outside namespace ${nextScope.namespace}.`);
      }
    },
    [selectedResource],
  );

  const handleNavigate = useCallback(
    (nextRoute: AppRoute) => {
      setRoute(nextRoute);
      setSiblingRefs([]);
      setInspectorMaximized(false);
      if (!inspectorPinned) {
        setSelectedResource(null);
      }
    },
    [inspectorPinned],
  );

  const zoomSaveTimerRef = useRef<number | null>(null);
  const applyZoom = useCallback(async (nextPercent: number, persist: boolean) => {
    const current = normalizeZoom(preferencesRef.current.zoomPercent);
    const clamped = normalizeZoom(nextPercent);
    if (clamped === current) return;

    const updated: UserPreferences = { ...preferencesRef.current, zoomPercent: clamped };
    // Update ref synchronously so rapid Ctrl++ repeats never drop steps
    preferencesRef.current = updated;
    setPreferences(updated);
    setLiveAnnouncement(`Zoom ${clamped}%`);

    try {
      await getApi().setZoomLevel(clamped);
      document.documentElement.style.zoom = '';
    } catch {
      document.documentElement.style.zoom = `${clamped}%`;
    }

    if (persist) {
      if (zoomSaveTimerRef.current !== null) {
        window.clearTimeout(zoomSaveTimerRef.current);
      }
      zoomSaveTimerRef.current = window.setTimeout(() => {
        zoomSaveTimerRef.current = null;
        void getApi().savePreferences(preferencesRef.current).catch(() => {});
      }, 250);
    }
  }, []);

  useEffect(() => {
    return () => {
      if (zoomSaveTimerRef.current !== null) {
        window.clearTimeout(zoomSaveTimerRef.current);
      }
    };
  }, []);

  // Global keyboard shortcuts (Ctrl+K, Ctrl+B, Ctrl+J, Ctrl+Shift+M, Zoom) and Ctrl+Wheel zoom
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const inEditable =
        e.target instanceof HTMLInputElement ||
        e.target instanceof HTMLTextAreaElement ||
        e.target instanceof HTMLSelectElement;

      if ((e.ctrlKey || e.metaKey) && !e.altKey) {
        const lower = e.key.toLowerCase();
        if (lower === 'k') {
          e.preventDefault();
          setPaletteOpen(true);
          return;
        }
        if (lower === 'b' && !e.shiftKey && !inEditable) {
          e.preventDefault();
          handleToggleRail();
          return;
        }
        if (lower === 'j' && !e.shiftKey && !inEditable && selectedResource) {
          e.preventDefault();
          handleToggleInspectorDock();
          return;
        }
        if (lower === 'm' && e.shiftKey && selectedResource) {
          e.preventDefault();
          setInspectorMaximized((m) => !m);
          return;
        }
        if (lower === 'a' && e.shiftKey && aiAvailability === 'ready' && selectedResource) {
          e.preventDefault();
          setRequestedInspectorTab('ai');
          setTabRequestSeq((s) => s + 1);
          return;
        }
        if (e.key === '+' || e.key === '=' || e.code === 'Equal' || e.code === 'NumpadAdd') {
          e.preventDefault();
          void applyZoom(normalizeZoom(preferencesRef.current.zoomPercent) + 10, true);
          return;
        }
        if (e.key === '-' || e.key === '_' || e.code === 'Minus' || e.code === 'NumpadSubtract') {
          e.preventDefault();
          void applyZoom(normalizeZoom(preferencesRef.current.zoomPercent) - 10, true);
          return;
        }
        if (!e.shiftKey && (e.key === '0' || e.code === 'Digit0' || e.code === 'Numpad0')) {
          e.preventDefault();
          void applyZoom(100, true);
          return;
        }
      }

      if (e.key === '?' && !inEditable) {
        e.preventDefault();
        setShortcutsOpen(true);
      } else if (e.key === 'Escape') {
        if (contextMenuOpen) {
          setContextMenuOpen(false);
          ctxTriggerRef.current?.focus();
        } else if (nsMenuOpen) {
          setNsMenuOpen(false);
          nsTriggerRef.current?.focus();
        } else if (selectedResource && !paletteOpen && !pendingPreview && !writeConfirmOpen && !shortcutsOpen) {
          const activeEl = document.activeElement as HTMLElement | null;
          // Do not discard unsaved YAML/ConfigMap edits when pressing Esc inside an editor field
          if (
            activeEl &&
            activeEl.closest('.inspector-pane') &&
            (activeEl instanceof HTMLTextAreaElement ||
              (activeEl instanceof HTMLInputElement && activeEl.type !== 'search'))
          ) {
            return;
          }
          if (aiStreamCtrlRef.current.streaming) {
            // Layered Esc: stop active AI stream first, preserving partial output
            aiStreamCtrlRef.current.stop();
          } else if (inspectorMaximized) {
            setInspectorMaximized(false);
          } else {
            setSelectedResource(null);
          }
        }
      }
    };

    const onWheel = (e: WheelEvent) => {
      if ((!e.ctrlKey && !e.metaKey) || e.altKey || e.deltaY === 0) return;
      e.preventDefault();
      const delta = e.deltaY < 0 ? 10 : -10;
      void applyZoom(normalizeZoom(preferencesRef.current.zoomPercent) + delta, true);
    };

    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('wheel', onWheel, { passive: false });
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('wheel', onWheel);
    };
  }, [
    applyZoom,
    handleToggleRail,
    handleToggleInspectorDock,
    aiAvailability,
    contextMenuOpen,
    nsMenuOpen,
    selectedResource,
    inspectorMaximized,
    paletteOpen,
    pendingPreview,
    writeConfirmOpen,
    shortcutsOpen,
  ]);

  const handlePreviewMutation = useCallback(
    async (req: MutationRequest) => {
      setMutationError(null);
      try {
        const preview = await getApi().previewMutation(req);
        setPendingMutationReq(req);
        setPendingPreview(preview);
      } catch (err) {
        addToast('danger', 'Preview failed', errorText(err));
      }
    },
    [addToast],
  );

  const handleConfirmMutation = async (confirmationText: string | null) => {
    if (!pendingMutationReq) return;
    setExecutingMutation(true);
    setMutationError(null);
    try {
      const boundReq: MutationRequest = {
        ...pendingMutationReq,
        previewId: pendingPreview?.previewId ?? pendingMutationReq.previewId ?? null,
      };
      const res = await getApi().executeMutation(boundReq, confirmationText);
      if (res.succeeded) {
        const refTag = (res.correlationId || res.activityId).slice(0, 8);
        addToast('healthy', res.message, `Recorded in Session Activity (Ref ${refTag}).`);
        setPendingPreview(null);
        setPendingMutationReq(null);
        setGeneration((g) => g + 1);
      } else {
        const message = res.error?.message ?? res.message;
        setMutationError(
          res.error?.code === 'OUTCOME_UNKNOWN'
            ? { title: 'Outcome unknown', message: `The change may have run. Check the resource before trying again. (${message})` }
            : { title: 'Execution failed', message },
        );
      }
    } catch (err) {
      setMutationError({ title: 'Execution failed', message: errorText(err) });
    } finally {
      setExecutingMutation(false);
    }
  };

  const handleRefreshPreview = async () => {
    if (!pendingMutationReq) return;
    setRefreshingPreview(true);
    try {
      setPendingPreview(await getApi().previewMutation(pendingMutationReq));
      setMutationError(null);
    } catch (err) {
      setMutationError({ title: 'Preview refresh failed', message: errorText(err) });
    } finally {
      setRefreshingPreview(false);
    }
  };

  const handleEnableDemo = async () => {
    const list = await getApi().enableDemoMode();
    setContexts(list);
    const demo = list.find((c) => c.isDemo);
    if (demo) {
      await handleSelectContext(demo.id);
      addToast('info', 'Demo Sandbox enabled', 'Clearly labeled local fixture contexts loaded.');
    }
  };

  const handleToggleDemoOffline = async (ctxId: string, offline: boolean) => {
    const updated = await getApi().setDemoOffline(ctxId, offline);
    if (offline) {
      setNavCounts((prev) => (prev?.contextId === ctxId ? null : prev));
    }
    setContexts((prev) => prev.map((c) => (c.id === ctxId ? updated : c)));
    setGeneration((g) => g + 1);
    addToast(
      offline ? 'warning' : 'healthy',
      offline ? 'Demo cluster set Offline' : 'Demo cluster restored Online',
      offline ? 'Sync and resource views will now report Offline truthfully.' : 'Live queries resumed.',
    );
  };

  const handlePaletteSelect = (item: SearchResultItem) => {
    if (item.resourceRef) {
      setSelectedResource(item.resourceRef);
      return;
    }
    if (item.route?.startsWith('action:switch-context:')) {
      const id = item.route.replace('action:switch-context:', '');
      void handleSelectContext(id);
      return;
    }
    if (item.route?.startsWith('action:namespace:')) {
      const ns = item.route.replace('action:namespace:', '');
      void handleChangeScope(ns === '__all__' ? { kind: 'allNamespaces' } : { kind: 'single', namespace: ns });
      return;
    }
    if (item.route === 'action:create-yaml') {
      handleNavigate('configuration');
      return;
    }
    if (item.route) {
      handleNavigate(item.route as AppRoute);
    }
  };

  const setThemeMode = useCallback(async (nextTheme: UserPreferences['theme']) => {
    const next: UserPreferences = { ...preferencesRef.current, theme: nextTheme };
    preferencesRef.current = next;
    setPreferences(next);
    setLiveAnnouncement(
      nextTheme === 'system'
        ? `Theme set to System (${systemTheme})`
        : `Theme set to ${nextTheme}`,
    );
    await getApi().savePreferences(next).catch(() => {});
  }, [systemTheme]);

  // Dead-click-free cycle used when sidebar is folded to icon rail:
  // skips whichever explicit theme already matches the active system theme.
  const cycleThemeSmart = useCallback(async () => {
    const cur = preferencesRef.current.theme;
    let nextTheme: UserPreferences['theme'];
    if (cur === 'system') {
      nextTheme = systemTheme === 'light' ? 'dark' : 'light';
    } else if (cur === 'light') {
      nextTheme = systemTheme === 'dark' ? 'system' : 'dark';
    } else {
      nextTheme = systemTheme === 'light' ? 'system' : 'light';
    }
    await setThemeMode(nextTheme);
  }, [setThemeMode, systemTheme]);

  const filteredContexts = contexts.filter((c) =>
    `${c.name} ${c.clusterName} ${c.server}`.toLowerCase().includes(contextFilter.trim().toLowerCase()),
  );
  const filteredNamespaces = namespaces.filter((n) =>
    n.toLowerCase().includes(nsFilter.trim().toLowerCase()),
  );

  const requestClusterCheck = () => {
    handleNavigate('incidents');
    setClusterCheckRequested(true);
  };

  const triggerExplainIncident = useCallback((finding: IncidentFinding) => {
    setSelectedResource(finding.target);
    setRequestedInspectorTab('ai');
    setTabRequestSeq((s) => s + 1);
    setInspectorAiTrigger({
      seq: ++aiTriggerSeqRef.current,
      taskKind: 'diagnoseIncident',
      prompt: `Explain active incident "${finding.title}" on ${finding.target.kind}/${finding.target.name} and suggest safe verification steps.`,
      extraAttachments: [{ kind: 'incidents', findings: [finding] }],
    });
  }, []);

  const triggerAnalyzeBlastRadius = useCallback((ref: ResourceRef) => {
    setSelectedResource(ref);
    setRequestedInspectorTab('ai');
    setTabRequestSeq((s) => s + 1);
    setInspectorAiTrigger({
      seq: ++aiTriggerSeqRef.current,
      taskKind: 'analyzeBlastRadius',
      prompt: `Analyze the blast radius and root cause for unhealthy ${ref.kind}/${ref.name} using its upstream dependents and outgoing references.`,
      neighbors: true,
    });
  }, []);

  const triggerExplainRbacDenial = useCallback(
    (info: { verb: string; group: string; resource: string; namespace: string | null; reason: string }) => {
      setRoute('rbac');
      setExternalRbacDenial({
        seq: ++aiTriggerSeqRef.current,
        ...info,
      });
    },
    [],
  );

  const handleAiStreamController = useCallback((streaming: boolean, stop: () => void, inUse: boolean) => {
    aiStreamCtrlRef.current = { streaming, stop, inUse };
  }, []);

  const isResourceSection = (r: AppRoute): r is Exclude<ResourceSection, 'access'> =>
    ['nodes', 'pods', 'workloads', 'network', 'configuration', 'storage', 'crds'].includes(r);

  return (
    <div className="window-frame">
      <a href="#main-content" className="skip-link">
        Skip to main content
      </a>
      <TitleBar
        contextName={activeContext?.name ?? null}
        connectionState={activeContext?.connectionState ?? null}
        writeModeActive={Boolean(writeMode?.enabled)}
        isDemo={Boolean(activeContext?.isDemo)}
        railCollapsed={railCollapsed}
        railForcedCompact={isNarrowViewport}
        onToggleRail={handleToggleRail}
        zoomPercent={preferences.zoomPercent ?? 100}
      />
      <div className={`app-shell${railCollapsed ? ' rail-collapsed' : ''}`}>
        <div role="status" aria-live="polite" className="visually-hidden">
          {liveAnnouncement}
        </div>

        {/* Left Navigation Rail */}
        <nav id="primary-nav-rail" className="nav-rail" aria-label="Primary">
          {/* Context Switcher Card */}
          <div ref={ctxMenuWrapRef} className="rail-ctx-wrap">
            <button
              ref={ctxTriggerRef}
              type="button"
              className="rail-ctx-card"
              aria-haspopup="dialog"
              aria-expanded={contextMenuOpen}
              aria-label={
                activeContext
                  ? `Switch Kubernetes context: ${activeContext.name}`
                  : 'Select Kubernetes context'
              }
              title={activeContext ? `Context: ${activeContext.name}` : 'Select Kubernetes context'}
              onClick={() => {
                setContextMenuOpen((o) => !o);
                setNsMenuOpen(false);
              }}
            >
              <span
                className={`rail-ctx-dot ${activeContext?.connectionState ?? 'idle'}`}
                aria-hidden="true"
              />
              <div className="rail-ctx-meta">
                <div className="rail-ctx-name mono">
                  {activeContext ? activeContext.name : 'Select context'}
                </div>
                <div className="rail-ctx-sub mono">
                  {activeContext
                    ? activeContext.isDemo
                      ? 'Demo Sandbox Fixture'
                      : activeContext.kubernetesVersion
                        ? `Kubernetes ${activeContext.kubernetesVersion}`
                        : activeContext.server.replace(/^https?:\/\//, '')
                    : 'No active kubeconfig context'}
                </div>
              </div>
              <ChevronDown
                size={14}
                aria-hidden="true"
                className="rail-ctx-chevron"
                style={{ flexShrink: 0, color: 'var(--wackops-rail-muted)' }}
              />
            </button>

            {contextMenuOpen && (
              <div className="dropdown-panel rail-ctx-dropdown" role="dialog" aria-label="Switch Kubernetes context">
                <input
                  type="search"
                  className="input"
                  aria-label="Filter contexts"
                  placeholder="Search contexts..."
                  value={contextFilter}
                  autoFocus
                  onChange={(e) => setContextFilter(e.target.value)}
                />
                <div className="dropdown-list" role="listbox" aria-label="Available contexts">
                  {filteredContexts.length === 0 ? (
                    <div style={{ padding: 8, fontSize: '0.8rem', color: 'var(--wackops-ink-muted)' }}>
                      No matching contexts.
                    </div>
                  ) : (
                    filteredContexts.map((c) => (
                      <button
                        key={c.id}
                        type="button"
                        role="option"
                        aria-selected={c.id === activeContextId}
                        className="dropdown-item"
                        onClick={() => void handleSelectContext(c.id)}
                      >
                        <div style={{ minWidth: 0 }}>
                          <div style={{ fontWeight: 600 }}>{c.name}</div>
                          <div className="mono" style={{ fontSize: '0.72rem', color: 'var(--wackops-ink-muted)' }}>
                            {c.server}
                          </div>
                        </div>
                        {c.isDemo && <span className="status-pill warning">Demo</span>}
                      </button>
                    ))
                  )}
                </div>
              </div>
            )}
          </div>

          <div className="rail-scroll">
            {NAV_GROUPS.map((group) => (
              <div key={group.title} className="rail-section">
                <div className="rail-section-label">{group.title}</div>
                {group.items.map(({ route: itemRoute, label, Icon }) => {
                  const activeCounts =
                    activeContext && allowsNumericCount(activeContext.connectionState) ? shownCounts : null;
                  let badgeText: string | null = null;
                  let badgeAlert = false;
                  if (activeCounts) {
                    if (itemRoute === 'incidents' && activeCounts.incidentCount !== null && activeCounts.incidentCount > 0) {
                      badgeText = String(activeCounts.incidentCount);
                      badgeAlert = true;
                    } else if (itemRoute === 'nodes' && activeCounts.nodesTotal !== null) {
                      badgeText = String(activeCounts.nodesTotal);
                    } else if (itemRoute === 'pods' && activeCounts.podsTotal !== null) {
                      badgeText = String(activeCounts.podsTotal);
                      badgeAlert = (activeCounts.podsFailing ?? 0) > 0;
                    } else if (itemRoute === 'workloads' && activeCounts.workloadsTotal !== null) {
                      badgeText = String(activeCounts.workloadsTotal);
                    } else if (itemRoute === 'gpu' && activeCounts.gpus) {
                      const { requested, allocatable } = activeCounts.gpus;
                      if (requested !== null && allocatable > 0) badgeText = `${requested}/${allocatable}`;
                    }
                  }
                  return (
                    <button
                      key={itemRoute}
                      type="button"
                      className={`nav-item${route === itemRoute ? ' active' : ''}`}
                      aria-label={badgeText !== null ? `${label}, ${badgeText}` : label}
                      aria-current={route === itemRoute ? 'page' : undefined}
                      title={badgeText ? `${label} (${badgeText})` : label}
                      onClick={() => handleNavigate(itemRoute)}
                    >
                      <Icon size={15} aria-hidden="true" style={{ flexShrink: 0 }} />
                      <span className="nav-item-label">{label}</span>
                      {badgeAlert && <span className="nav-item-alert-dot" aria-hidden="true" />}
                      {badgeText !== null && (
                        <span
                          className={`nav-item-count${badgeAlert ? ' alert' : ''}`}
                          aria-hidden="true"
                        >
                          {badgeText}
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            ))}
          </div>

          <div className="rail-footer">
            <div className="rail-util-row">
              <button
                type="button"
                className={`rail-util-btn${route === 'settings' ? ' active' : ''}`}
                aria-current={route === 'settings' ? 'page' : undefined}
                aria-label="Settings"
                title="Settings"
                onClick={() => handleNavigate('settings')}
              >
                <Settings size={14} aria-hidden="true" />
                <span className="nav-item-label">Settings</span>
              </button>
              <button
                type="button"
                className={`rail-util-btn${route === 'help' ? ' active' : ''}`}
                aria-current={route === 'help' ? 'page' : undefined}
                aria-label="Help"
                title="Help & shortcuts (?)"
                onClick={() => handleNavigate('help')}
              >
                <HelpCircle size={14} aria-hidden="true" />
                <span className="nav-item-label">Help</span>
              </button>
              <button
                type="button"
                className="rail-util-btn rail-util-icon rail-theme-compact-btn"
                aria-label={`Switch theme (current: ${preferences.theme}${preferences.theme === 'system' ? `, system ${systemTheme}` : ''})`}
                title={`Theme: ${preferences.theme}${preferences.theme === 'system' ? ` (${systemTheme})` : ''}`}
                onClick={() => void cycleThemeSmart()}
              >
                {preferences.theme === 'system' ? (
                  <Monitor size={14} aria-hidden="true" />
                ) : preferences.theme === 'light' ? (
                  <Sun size={14} aria-hidden="true" />
                ) : (
                  <Moon size={14} aria-hidden="true" />
                )}
              </button>
            </div>
            <div className="rail-theme-row">
              <div className="rail-theme-group" role="group" aria-label="Theme mode">
                <button
                  type="button"
                  className="rail-theme-btn"
                  aria-pressed={preferences.theme === 'system'}
                  aria-label={`Follow system theme (currently ${systemTheme})`}
                  title={`Follow system theme (${systemTheme})`}
                  onClick={() => void setThemeMode('system')}
                >
                  <Monitor size={12} aria-hidden="true" />
                  <span>Auto</span>
                </button>
                <button
                  type="button"
                  className="rail-theme-btn"
                  aria-pressed={preferences.theme === 'light'}
                  aria-label="Switch theme to Light"
                  title="Slate Crimson (Light)"
                  onClick={() => void setThemeMode('light')}
                >
                  <Sun size={12} aria-hidden="true" />
                  <span>Light</span>
                </button>
                <button
                  type="button"
                  className="rail-theme-btn"
                  aria-pressed={preferences.theme === 'dark'}
                  aria-label="Switch theme to Dark"
                  title="Obsidian Crimson (Dark)"
                  onClick={() => void setThemeMode('dark')}
                >
                  <Moon size={12} aria-hidden="true" />
                  <span>Dark</span>
                </button>
              </div>
            </div>
            <div className="rail-zoom-row">
              <span style={{ fontSize: '0.7rem', color: 'var(--wackops-rail-muted)' }}>
                v0.1.0 · {activeContext?.isDemo ? 'Demo' : 'Native Rust'}
              </span>
              <div className="rail-zoom-group" role="group" aria-label="Zoom controls">
                <button
                  type="button"
                  className="rail-zoom-btn"
                  aria-label={`Zoom out (${shortcut('Ctrl+-')})`}
                  title={`Zoom out (${shortcut('Ctrl+-')})`}
                  disabled={(preferences.zoomPercent ?? 100) <= 80}
                  onClick={() => void applyZoom((preferences.zoomPercent ?? 100) - 10, true)}
                >
                  -
                </button>
                <button
                  type="button"
                  className={`rail-zoom-btn tabular${(preferences.zoomPercent ?? 100) !== 100 ? ' zoomed' : ''}`}
                  aria-label={`Current zoom ${preferences.zoomPercent ?? 100}%, click to reset to 100%`}
                  title={`Click to reset zoom to 100% (${shortcut('Ctrl+0')})`}
                  onClick={() => void applyZoom(100, true)}
                >
                  {preferences.zoomPercent ?? 100}%
                </button>
                <button
                  type="button"
                  className="rail-zoom-btn"
                  aria-label={`Zoom in (${shortcut('Ctrl++')})`}
                  title={`Zoom in (${shortcut('Ctrl++')})`}
                  disabled={(preferences.zoomPercent ?? 100) >= 200}
                  onClick={() => void applyZoom((preferences.zoomPercent ?? 100) + 10, true)}
                >
                  +
                </button>
              </div>
            </div>
          </div>
        </nav>

        {/* Right Workspace Column */}
        <div className="workspace-column">
          <header className={`command-bar${writeMode?.enabled ? ' write-armed' : ''}`}>
            {/* Searchable Namespace Combobox */}
            <div ref={nsMenuWrapRef} className="dropdown-wrap">
              <button
                ref={nsTriggerRef}
                type="button"
                className="bar-chip"
                aria-haspopup="dialog"
                aria-expanded={nsMenuOpen}
                disabled={!activeContext}
                title={`Namespace scope: ${scopeLabel(scope)}`}
                onClick={() => {
                  setNsMenuOpen((o) => !o);
                  setContextMenuOpen(false);
                }}
              >
                <span>ns:</span>
                <strong className="mono command-ns-label">{scopeLabel(scope)}</strong>
                <ChevronDown size={13} aria-hidden="true" />
              </button>

            {nsMenuOpen && (
              <div className="dropdown-panel" role="dialog" aria-label="Select namespace scope">
                <input
                  type="search"
                  className="input dropdown-search"
                  aria-label="Filter namespaces"
                  placeholder="Type namespace name..."
                  value={nsFilter}
                  autoFocus
                  onChange={(e) => setNsFilter(e.target.value)}
                />
                <div className="dropdown-list" role="listbox" aria-label="Namespaces">
                  <button
                    type="button"
                    role="option"
                    aria-selected={scope.kind === 'allNamespaces'}
                    className="dropdown-item"
                    onClick={() => void handleChangeScope({ kind: 'allNamespaces' })}
                  >
                    <strong>All namespaces</strong>
                    {scope.kind === 'allNamespaces' && (
                      <Check size={14} aria-hidden="true" style={{ color: 'var(--wackops-brand-accent)' }} />
                    )}
                  </button>
                  {recentNamespaces.length > 0 && !nsFilter.trim() && (
                    <div className="dropdown-section-label">Recent</div>
                  )}
                  {!nsFilter.trim() &&
                    recentNamespaces.map((rn) => {
                      const active = scope.kind === 'single' && scope.namespace === rn;
                      return (
                        <button
                          key={`recent-${rn}`}
                          type="button"
                          role="option"
                          aria-selected={active}
                          className="dropdown-item mono"
                          onClick={() => void handleChangeScope({ kind: 'single', namespace: rn })}
                        >
                          <span>{rn}</span>
                          {active && (
                            <Check size={14} aria-hidden="true" style={{ color: 'var(--wackops-brand-accent)' }} />
                          )}
                        </button>
                      );
                    })}
                  <div className="dropdown-section-label">All ({filteredNamespaces.length})</div>
                  {filteredNamespaces.map((n) => {
                    const active = scope.kind === 'single' && scope.namespace === n;
                    return (
                      <button
                        key={n}
                        type="button"
                        role="option"
                        aria-selected={active}
                        className="dropdown-item mono"
                        onClick={() => void handleChangeScope({ kind: 'single', namespace: n })}
                      >
                        <span>{n}</span>
                        {active && (
                          <Check size={14} aria-hidden="true" style={{ color: 'var(--wackops-brand-accent)' }} />
                        )}
                      </button>
                    );
                  })}
                </div>
              </div>
            )}
          </div>

          {/* Command Palette Trigger */}
          <button
            type="button"
            className="bar-chip command-search-btn"
            onClick={() => setPaletteOpen(true)}
          >
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, color: 'var(--wackops-ink-muted)', overflow: 'hidden', textOverflow: 'ellipsis' }}>
              <Search size={14} aria-hidden="true" style={{ flexShrink: 0 }} />
              Jump to resource...
            </span>
            <span className="kbd">{shortcut('Ctrl+K')}</span>
          </button>

          <div className="bar-spacer" />

          {/* Truthful Connection State & Sync */}
          {activeContext && (
            <RequestStatePill
              state={syncing ? 'refreshing' : activeContext.connectionState}
              lastContactAt={activeContext.lastContactAt}
            />
          )}

          <button
            type="button"
            className="btn"
            disabled={!activeContext || syncing}
            onClick={() => activeContext && void syncContextNow(activeContext.id, true)}
          >
            <RefreshCw size={14} aria-hidden="true" />
            Sync
          </button>

          {/* Unmistakable Read-Only / Write Mode Pill */}
          <button
            type="button"
            className={`safety-pill ${writeMode?.enabled ? 'writemode' : 'readonly'}`}
            disabled={!activeContext}
            onClick={async () => {
              if (!activeContext) return;
              if (writeMode?.enabled) {
                const locked = await getApi().setWriteMode(activeContext.id, false, 'Locked by user');
                setWriteMode(locked);
                addToast('info', 'Read-Only mode restored', `Context ${activeContext.name} is now locked.`);
              } else {
                setWriteConfirmOpen(true);
              }
            }}
          >
            {writeMode?.enabled ? (
              <>
                <ShieldAlert size={14} aria-hidden="true" />
                {writeModeMinutesLeft !== null ? `Write Mode · ${writeModeMinutesLeft}m` : 'Write Mode'}
              </>
            ) : (
              <>
                <Lock size={14} aria-hidden="true" />
                Read-Only
              </>
            )}
          </button>
        </header>

        <div
          className={`workspace-body${inspectorDock === 'bottom' && selectedResource ? ' dock-bottom' : ''}${
            inspectorMaximized && selectedResource ? ' inspector-focused' : ''
          }`}
        >
          <main id="main-content" className="main-pane" tabIndex={-1}>
            {storageProblem && (
              <div className="state-banner danger storage-problem" role="alert">
                <div>
                  <strong>Nothing is saved in this session.</strong> WackOps could not open or copy its database, so
                  changes to settings, Projects and AI profiles, and new Session Activity, are lost when you close it.
                  Close other WackOps and Isakoso windows, check that the disk is not full, and restart WackOps. Do not
                  delete or move the database, because it may still hold your data.
                  <div className="mono">{storageProblem.databasePath}</div>
                  <div className="mono">{storageProblem.reason}</div>
                </div>
              </div>
            )}
            {route === 'home' && (
              <HomeView
                context={activeContext}
                generation={generation}
                scope={scope}
                syncing={syncing}
                onNavigate={handleNavigate}
                onSync={() => activeContext && void syncContextNow(activeContext.id, true)}
                onEnableDemo={() => void handleEnableDemo()}
                onSelectResource={handleOpenResource}
                onCheckCluster={aiAvailability === 'ready' ? requestClusterCheck : undefined}
                onOverviewLoaded={handleOverviewLoaded}
                onFreshness={reportContextFreshness}
              />
            )}

            {isResourceSection(route) && (
              <ResourceListView
                section={route}
                context={activeContext}
                generation={generation}
                scope={scope}
                writeModeActive={Boolean(writeMode?.enabled)}
                selectedUid={selectedResource?.uid ?? null}
                inspectorOpen={Boolean(selectedResource)}
                density={preferences.density}
                workloadsCounts={
                  shownCounts?.workloadsBreakdown ?? null
                }
                onSelectResource={handleOpenResource}
                onVisibleResourcesChange={setSiblingRefs}
                onPreviewMutation={(req) => void handlePreviewMutation(req)}
                onOpenDiagnostics={() => handleNavigate('diagnostics')}
                onOpenRbac={() => handleNavigate('rbac')}
                onExplainRbacDenial={
                  aiAvailability === 'ready' ? triggerExplainRbacDenial : undefined
                }
                onFreshness={reportContextFreshness}
              />
            )}

            {route === 'events' && (
              <EventsView
                context={activeContext}
                generation={generation}
                scope={scope}
                density={preferences.density}
                onFreshness={reportContextFreshness}
              />
            )}

            {route === 'helm' && (
              <HelmView
                context={activeContext}
                generation={generation}
                aiGeneration={engineGeneration}
                scope={scope}
                density={preferences.density}
                aiAvailability={aiAvailability}
                onOpenRbac={() => handleNavigate('rbac')}
                onOpenAiSettings={() => handleNavigate('settings')}
                onFreshness={reportContextFreshness}
              />
            )}

            {route === 'rbac' && (
              <RbacView
                context={activeContext}
                generation={generation}
                aiGeneration={engineGeneration}
                scope={scope}
                writeModeActive={Boolean(writeMode?.enabled)}
                selectedUid={selectedResource?.uid ?? null}
                inspectorOpen={Boolean(selectedResource)}
                density={preferences.density}
                aiAvailability={aiAvailability}
                externalDenial={externalRbacDenial}
                onExternalDenialHandled={() => setExternalRbacDenial(null)}
                onSelectResource={handleOpenResource}
                onVisibleResourcesChange={setSiblingRefs}
                onPreviewMutation={(req) => void handlePreviewMutation(req)}
                onOpenDiagnostics={() => handleNavigate('diagnostics')}
                onOpenAiSettings={() => handleNavigate('settings')}
                onFreshness={reportContextFreshness}
              />
            )}

            {route === 'incidents' && (
              <IncidentLensView
                context={activeContext}
                generation={generation}
                aiGeneration={engineGeneration}
                scope={scope}
                selectedUid={selectedResource?.uid ?? null}
                aiAvailability={aiAvailability}
                onSelectResource={setSelectedResource}
                checkRequested={clusterCheckRequested}
                onCheckHandled={() => setClusterCheckRequested(false)}
                onExplainIncident={triggerExplainIncident}
                onPreviewMutation={(req) => void handlePreviewMutation(req)}
                onOpenAiSettings={() => handleNavigate('settings')}
                onFreshness={reportContextFreshness}
              />
            )}

            {route === 'map' && (
              <DependencyMapView
                context={activeContext}
                generation={generation}
                scope={scope}
                aiAvailability={aiAvailability}
                onSelectResource={setSelectedResource}
                onAnalyzeBlastRadius={triggerAnalyzeBlastRadius}
                onFreshness={reportContextFreshness}
              />
            )}

            {route === 'gpu' && (
              <GpuAiView
                context={activeContext}
                generation={generation}
                scope={scope}
                selectedUid={selectedResource?.uid ?? null}
                onSelectResource={setSelectedResource}
                onNavigate={handleNavigate}
                onFreshness={reportContextFreshness}
              />
            )}

            {route === 'projects' && (
              <ProjectsView
                contexts={contexts}
                activeContext={activeContext}
                availableNamespaces={namespaces}
                onApplyProjectScope={async (ctxId, ns) => {
                  if (ctxId && ctxId !== activeContextId) {
                    await handleSelectContext(ctxId);
                  }
                  if (ns) {
                    await handleChangeScope({ kind: 'single', namespace: ns });
                  }
                  handleNavigate('pods');
                }}
              />
            )}

            {route === 'activity' && (
              <ActivityView activeContext={activeContext} density={preferences.density} />
            )}
            {route === 'diagnostics' && <DiagnosticsView />}
            {route === 'settings' && (
              <SettingsView
                preferences={preferences}
                contexts={contexts}
                activeContext={activeContext}
                aiSettings={aiSettings}
                aiProfiles={aiProfiles}
                aiContextPolicies={aiContextPolicies}
                onRefreshAiState={refreshAiState}
                onToast={addToast}
                onChangeTheme={setThemeMode}
                onSavePreferences={async (updated) => {
                  const normalized: UserPreferences = {
                    ...updated,
                    zoomPercent: normalizeZoom(updated.zoomPercent),
                  };
                  const saved = await getApi().savePreferences(normalized);
                  preferencesRef.current = saved;
                  setPreferences(saved);
                  await getApi()
                    .setZoomLevel(normalizeZoom(saved.zoomPercent))
                    .then(() => {
                      document.documentElement.style.zoom = '';
                    })
                    .catch(() => {
                      document.documentElement.style.zoom = `${normalizeZoom(saved.zoomPercent)}%`;
                    });
                  const reloaded = await getApi().listContexts();
                  setContexts(reloaded);
                  setSelectedResource((current) =>
                    reloaded.some((c) => c.id === current?.contextId) ? current : null,
                  );
                  if (storageProblem) {
                    addToast('warning', 'Preferences changed for this session only');
                  } else {
                    addToast('healthy', 'Preferences saved');
                  }
                }}
                onEnableDemo={handleEnableDemo}
                onToggleDemoOffline={handleToggleDemoOffline}
              />
            )}
            {route === 'help' && <HelpView />}
          </main>

          <ResourceInspector
            target={selectedResource}
            generation={generation}
            aiGeneration={engineGeneration}
            writeModeActive={Boolean(writeMode?.enabled)}
            isOffline={activeContext?.connectionState === 'offline'}
            aiAvailability={aiAvailability}
            aiTrigger={inspectorAiTrigger}
            dock={inspectorDock}
            maximized={inspectorMaximized}
            width={inspectorWidth}
            height={inspectorHeight}
            pinned={inspectorPinned}
            requestedTab={requestedInspectorTab}
            tabRequestSeq={tabRequestSeq}
            siblingRefs={siblingRefs}
            onSelectSibling={(ref) => setSelectedResource(ref)}
            onToggleDock={handleToggleInspectorDock}
            onToggleMaximize={() => setInspectorMaximized((m) => !m)}
            onTogglePin={() => setInspectorPinned((p) => !p)}
            onResizeWidth={handleResizeInspectorWidth}
            onResizeHeight={handleResizeInspectorHeight}
            onClose={() => {
              setInspectorMaximized(false);
              setSelectedResource(null);
            }}
            onPreviewMutation={(req) => void handlePreviewMutation(req)}
            onAiStreamController={handleAiStreamController}
            onOpenAiSettings={() => handleNavigate('settings')}
            onExplainRbacDenial={
              aiAvailability === 'ready' && selectedResource
                ? (reason) =>
                    triggerExplainRbacDenial({
                      verb: 'get',
                      group: selectedResource.apiVersion.includes('/')
                        ? selectedResource.apiVersion.split('/')[0]!
                        : '',
                      resource: selectedResource.plural,
                      namespace: selectedResource.namespace,
                      reason,
                    })
                : undefined
            }
          />
        </div>
      </div>

      {/* Native Modals */}
      <CommandPalette
        open={paletteOpen}
        onClose={() => setPaletteOpen(false)}
        contextId={activeContextId}
        scope={scope}
        onSelect={handlePaletteSelect}
      />

      <WriteModeDialog
        open={writeConfirmOpen}
        contextName={activeContext?.name ?? ''}
        timeoutMinutes={preferences.writeModeTimeoutMinutes}
        onCancel={() => setWriteConfirmOpen(false)}
        onConfirm={async () => {
          setWriteConfirmOpen(false);
          if (!activeContext) return;
          const armed = await getApi().setWriteMode(activeContext.id, true, 'Operator enabled Write Mode');
          setWriteMode(armed);
          addToast(
            'warning',
            `Write Mode armed for ${activeContext.name}`,
            `Auto-locks in ${preferences.writeModeTimeoutMinutes} min or on context switch.`,
          );
        }}
      />

      <MutationPreviewDialog
        preview={pendingPreview}
        aiAttribution={pendingMutationReq?.aiAttribution ?? null}
        executing={executingMutation}
        refreshing={refreshingPreview}
        error={mutationError}
        onCancel={() => {
          setPendingPreview(null);
          setPendingMutationReq(null);
          setMutationError(null);
        }}
        onConfirm={handleConfirmMutation}
        onRefresh={() => void handleRefreshPreview()}
        onExplainRbacDenial={
          aiAvailability === 'ready' && pendingPreview
            ? (reason) =>
                triggerExplainRbacDenial({
                  verb:
                    pendingPreview.mutationKind === 'createYaml'
                      ? 'create'
                      : pendingPreview.mutationKind === 'delete'
                        ? 'delete'
                        : 'patch',
                  group: pendingPreview.target.apiVersion.includes('/')
                    ? pendingPreview.target.apiVersion.split('/')[0]!
                    : '',
                  resource: pendingPreview.target.plural,
                  namespace: pendingPreview.target.namespace,
                  reason,
                })
            : undefined
        }
      />

      <ShortcutsDialog open={shortcutsOpen} onClose={() => setShortcutsOpen(false)} />
      <ToastRegion toasts={toasts} onDismiss={dismissToast} />
      </div>
    </div>
  );
}
