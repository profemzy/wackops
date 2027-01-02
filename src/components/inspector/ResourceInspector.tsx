import {
  useEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import {
  ArrowLeft,
  BrainCircuit,
  Check,
  ChevronDown,
  ChevronUp,
  Columns2,
  Copy,
  Eye,
  EyeOff,
  GitBranch,
  Maximize2,
  Minimize2,
  PanelBottom,
  PanelRight,
  Pin,
  RefreshCw,
  RotateCw,
  Scale,
  Trash2,
  X,
} from 'lucide-react';
import { getApi } from '@/api/client';
import { HealthBadge } from '@/components/StatusBadge';
import { RequestStateBanner } from '@/components/RequestStateBanner';
import { AiContextManifest } from '@/components/ai/AiContextManifest';
import { AiAnalysisCard, formatShellCommand } from '@/components/ai/AiAnalysisCard';
import { useAiSession } from '@/components/ai/useAiSession';
import { AiPlaybooks } from '@/components/ai/AiPlaybooks';
import { AiConversation } from '@/components/ai/AiConversation';
import { buildResourceQuestion, type AskedQuestion } from '@/components/ai/evidence';
import { playbooksFor, type AiPlaybook, type LogSource } from '@/components/ai/playbooks';
import { GpuDetailsCard } from './GpuDetailsCard';
import { YamlViewer } from './YamlViewer';
import { LogViewer } from './LogViewer';
import { TerminalPane } from './TerminalPane';
import type {
  AiAttachmentSpec,
  AiAvailability,
  AiCitation,
  AiTaskKind,
  ErrorDetail,
  Generation,
  LogLine,
  MutationRequest,
  RequestState,
  ResourceDetail,
  ResourceRef,
} from '@/types/ipc';
import { formatAge, formatUtcTimestamp, gitOpsDriftWarning, gitOpsOwnerName, missingEvidence } from '@/types/ipc';
import { shortcut } from '@/platform';

export type InspectorTab = 'overview' | 'yaml' | 'events' | 'logs' | 'debug' | 'actions' | 'ai';
export type InspectorDock = 'right' | 'bottom';

export interface InspectorAiTrigger {
  seq: number;
  taskKind: AiTaskKind;
  prompt: string;
  /** Include the connected resources. */
  neighbors?: boolean;
  extraAttachments?: AiAttachmentSpec[];
}

interface ResourceInspectorProps {
  target: ResourceRef | null;
  generation: Generation;
  aiGeneration?: Generation;
  writeModeActive: boolean;
  isOffline?: boolean;
  aiAvailability?: AiAvailability;
  aiTrigger?: InspectorAiTrigger | null;
  dock: InspectorDock;
  maximized: boolean;
  width: number;
  height: number;
  pinned: boolean;
  requestedTab?: InspectorTab | null;
  tabRequestSeq?: number;
  siblingRefs?: ResourceRef[];
  onSelectSibling?: (ref: ResourceRef) => void;
  onToggleDock: () => void;
  onToggleMaximize: () => void;
  onTogglePin: () => void;
  onResizeWidth: (nextWidth: number, commit?: boolean) => void;
  onResizeHeight: (nextHeight: number, commit?: boolean) => void;
  onClose: () => void;
  onPreviewMutation: (req: MutationRequest) => void;
  /** `inUse` if there is a question or an answer that closing the inspector would lose. */
  onAiStreamController?: (streaming: boolean, stop: () => void, inUse: boolean) => void;
  onOpenAiSettings?: () => void;
  onExplainRbacDenial?: (reason: string) => void;
}

const DEFAULT_WIDTH = 540;
const DEFAULT_HEIGHT = 380;
const MIN_WIDTH = 360;
const MIN_HEIGHT = 220;
const MAIN_MIN_WIDTH_AND_SPLITTER = 250;
const MAIN_MIN_HEIGHT_AND_SPLITTER = 170;

export function ResourceInspector({
  target,
  generation,
  aiGeneration,
  writeModeActive,
  isOffline = false,
  aiAvailability = 'unconfigured',
  aiTrigger = null,
  dock,
  maximized,
  width,
  height,
  pinned,
  requestedTab = null,
  tabRequestSeq = 0,
  siblingRefs = [],
  onSelectSibling,
  onToggleDock,
  onToggleMaximize,
  onTogglePin,
  onResizeWidth,
  onResizeHeight,
  onClose,
  onPreviewMutation,
  onAiStreamController,
  onOpenAiSettings,
  onExplainRbacDenial,
}: ResourceInspectorProps) {
  const [tab, setTab] = useState<InspectorTab>('overview');
  const [state, setState] = useState<RequestState>('idle');
  const [detail, setDetail] = useState<ResourceDetail | null>(null);
  const [error, setError] = useState<ErrorDetail | null>(null);
  const [scaleValue, setScaleValue] = useState(1);
  const [revealedSecrets, setRevealedSecrets] = useState<Record<string, string>>({});
  const [cmDraft, setCmDraft] = useState<Record<string, string> | null>(null);
  const [copiedName, setCopiedName] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [dragBadgeText, setDragBadgeText] = useState<string | null>(null);

  // Optional AI session & evidence-jump state (zero work when aiAvailability !== 'ready')
  const aiReady = aiAvailability === 'ready';
  const effectiveAiGen = aiGeneration ?? generation;
  const aiSession = useAiSession(target?.contextId ?? null, effectiveAiGen);
  const [aiPromptInput, setAiPromptInput] = useState('');
  const [aiAsked, setAiAsked] = useState<AskedQuestion | null>(null);
  const aiBoxRef = useRef<HTMLTextAreaElement>(null);
  const [citedLogs, setCitedLogs] = useState<(LogSource & { podName: string; jump: number }) | null>(null);
  const [splitEvidence, setSplitEvidence] = useState(false);
  const [splitEvidenceTab, setSplitEvidenceTab] = useState<'logs' | 'yaml' | 'events'>('yaml');
  const [citationReturn, setCitationReturn] = useState<{ label: string } | null>(null);
  const [highlightLogSeq, setHighlightLogSeq] = useState<number | null>(null);
  const [highlightYamlPath, setHighlightYamlPath] = useState<string | null>(null);
  const [highlightEventReason, setHighlightEventReason] = useState<string | null>(null);
  const [yamlExternalDraft, setYamlExternalDraft] = useState<{
    yaml: string;
    seq: number;
    attribution: string;
  } | null>(null);
  const [execPrefill, setExecPrefill] = useState<{
    command: string;
    container?: string | null;
    seq: number;
  } | null>(null);
  const handledAiTriggerSeqRef = useRef(0);
  const localDraftSeqRef = useRef(0);
  const aiTabBtnRef = useRef<HTMLButtonElement>(null);

  const { stopStream: stopAiStream, clear: clearAiSession } = aiSession;
  const aiStreaming = aiSession.state.streaming;
  const aiInUse = aiStreaming || aiSession.state.preparing || aiSession.state.question !== null;
  useEffect(() => {
    onAiStreamController?.(
      aiStreaming,
      () => {
        void stopAiStream();
      },
      aiInUse,
    );
  }, [aiStreaming, aiInUse, stopAiStream, onAiStreamController]);

  useEffect(() => {
    if (!aiReady && tab === 'ai') {
      setTab('overview');
      void clearAiSession();
    }
  }, [aiReady, tab, clearAiSession]);

  const splitterRef = useRef<HTMLDivElement>(null);
  const asideRef = useRef<HTMLElement>(null);
  const dragOriginRef = useRef<{ startCoord: number; startSize: number; maxSize: number } | null>(null);
  const lastDragSizeRef = useRef<number | null>(null);
  const loadSeqRef = useRef(0);
  const prevTargetKeyRef = useRef<string | null>(null);
  const prevTargetIdentityRef = useRef<string | null>(null);
  const handledTabReqSeqRef = useRef(0);

  // Clear drag state if dock or maximized state flips mid-drag
  useEffect(() => {
    dragOriginRef.current = null;
    lastDragSizeRef.current = null;
    setDragging(false);
    setDragBadgeText(null);
  }, [dock, maximized]);

  // Move focus cleanly into inspector when entering Focus Mode (since .main-pane hides)
  useEffect(() => {
    if (maximized && asideRef.current) {
      asideRef.current.focus();
    }
  }, [maximized]);

  const loadDetail = async () => {
    if (!target) return;
    const seq = ++loadSeqRef.current;
    const targetKey = `${target.contextId}:${target.uid}`;
    if (prevTargetKeyRef.current !== targetKey) {
      prevTargetKeyRef.current = targetKey;
      setDetail(null);
      setError(null);
    }
    setState('loading');
    setError(null);
    setRevealedSecrets({});
    try {
      const res = await getApi().getResourceDetail(target, generation);
      if (seq !== loadSeqRef.current) return;
      setState(res.state);
      setError(res.error);
      if (res.data) {
        setDetail(res.data);
        setScaleValue(res.data.summary.replicasDesired ?? 1);
        setCmDraft(res.data.configData ? { ...res.data.configData } : null);
      } else {
        setDetail(null);
      }
    } catch (err) {
      if (seq !== loadSeqRef.current) return;
      setState('error');
      setDetail(null);
      setError({
        code: 'DETAIL_ERROR',
        message: String(err),
        httpStatus: null,
        retryable: true,
        nextStep: 'Retry loading resource detail.',
        correlationId: 'local',
      });
    }
  };

  const targetIdentity = target
    ? `${target.contextId}|${target.kind}|${target.namespace ?? ''}|${target.name}|${target.uid}`
    : null;

  useEffect(() => {
    if (!target || !targetIdentity) {
      loadSeqRef.current += 1;
      prevTargetKeyRef.current = null;
      prevTargetIdentityRef.current = null;
      setDetail(null);
      setError(null);
      setState('idle');
      setTab('overview');
      return;
    }

    const identityChanged = prevTargetIdentityRef.current !== targetIdentity;
    if (identityChanged) {
      prevTargetIdentityRef.current = targetIdentity;
      void aiSession.clear();
      setAiPromptInput('');
      setAiAsked(null);
      setYamlExternalDraft(null);
      setExecPrefill(null);
      setCitationReturn(null);
      setHighlightLogSeq(null);
      setCitedLogs(null);
      setHighlightYamlPath(null);
      setHighlightEventReason(null);
      // P0-2: Never carry Actions or Exec & Ports across resource transitions; reset to Overview
      // unless this exact selection came with a fresh explicit tab jump (handled right below).
      const hasFreshTabRequest =
        tabRequestSeq > handledTabReqSeqRef.current && requestedTab !== null;
      if (!hasFreshTabRequest) {
        setTab('overview');
      }
    }

    void loadDetail();
    return () => {
      loadSeqRef.current += 1;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [targetIdentity, generation]);

  // Apply explicit quick-action tab jump without triggering a redundant detail re-fetch
  useEffect(() => {
    if (!target || !targetIdentity) return;
    if (tabRequestSeq > handledTabReqSeqRef.current && requestedTab !== null) {
      handledTabReqSeqRef.current = tabRequestSeq;
      if ((requestedTab === 'logs' || requestedTab === 'debug') && target.kind !== 'Pod') {
        setTab('overview');
      } else if (requestedTab === 'ai' && !aiReady) {
        setTab('overview');
      } else {
        setTab(requestedTab);
      }
    }
  }, [target, targetIdentity, requestedTab, tabRequestSeq, aiReady]);

  // The card shows the question with its answer, so the box is free for the next one
  const { result: aiResult, question: aiQuestion } = aiSession.state;
  useEffect(() => {
    if (aiResult) setAiPromptInput((text) => (text === aiQuestion ? '' : text));
  }, [aiResult, aiQuestion]);

  // Handle external AI triggers (from Incident Lens / Dependency Map / Ctrl+Shift+A)
  useEffect(() => {
    if (!aiReady || !target || !aiTrigger) return;
    if (aiTrigger.seq <= handledAiTriggerSeqRef.current) return;
    handledAiTriggerSeqRef.current = aiTrigger.seq;
    setTab('ai');
    const { taskKind, prompt, neighbors, extraAttachments = [] } = aiTrigger;
    const asked = { question: { taskKind, prompt, neighbors }, extraAttachments, includeYaml: true, followsUp: false };
    setAiPromptInput(prompt);
    setAiAsked(asked);
    void aiSession.prepare(async () => ({
      ...(await buildResourceQuestion({ ...asked, target, detail: null, generation: effectiveAiGen })),
      asked,
    }));
  }, [aiReady, target, aiTrigger, effectiveAiGen, aiSession]);

  if (!target) return null;

  const resolvedRef = detail?.summary.resourceRef ?? target;
  const effectiveKind =
    resolvedRef.kind && resolvedRef.kind !== 'Unknown' ? resolvedRef.kind : target.kind;
  const targetInstanceKey = `${target.contextId}:${target.uid}`;
  const logViewerKey = `${targetInstanceKey}:${citedLogs?.jump ?? 0}`;
  const isPod = effectiveKind === 'Pod';
  // An answer about a workload can cite the logs of one of its Pods
  const logPod = isPod ? resolvedRef.name : citedLogs?.podName;
  const logContainers = isPod
    ? (detail?.summary.containers ?? [])
    : citedLogs
      ? [{ name: citedLogs.container, state: 'cited' }]
      : [];
  const isScalable = ['Deployment', 'StatefulSet', 'ReplicaSet'].includes(effectiveKind);
  const isRestartable = ['Deployment', 'StatefulSet', 'DaemonSet'].includes(effectiveKind);
  const isCronJob = effectiveKind === 'CronJob';

  const siblingIndex = siblingRefs.findIndex(
    (r) => r.uid === target.uid && r.contextId === target.contextId,
  );
  const hasStepper = Boolean(onSelectSibling && siblingRefs.length > 1 && siblingIndex >= 0);

  const tabs: Array<{ id: InspectorTab; label: string }> = [
    { id: 'overview', label: 'Overview' },
    { id: 'yaml', label: 'YAML' },
    { id: 'events', label: detail && !detail.eventsError ? `Events (${detail.events.length})` : 'Events' },
    ...(logPod ? [{ id: 'logs' as const, label: 'Logs' }] : []),
    ...(isPod ? [{ id: 'debug' as const, label: 'Exec & Ports' }] : []),
    { id: 'actions', label: 'Actions' },
    ...(aiReady ? [{ id: 'ai' as const, label: 'AI' }] : []),
  ];

  const eventsUnreadable = detail?.eventsError && (
    <div className="state-banner warning" role="status">
      <div style={{ minWidth: 0, overflowWrap: 'anywhere' }}>
        <div>Events could not be read, so there may be some you cannot see.</div>
        <div style={{ marginTop: 4, fontSize: '0.76rem' }}>{detail.eventsError.message}</div>
      </div>
      <button
        type="button"
        className="btn"
        style={{ flexShrink: 0 }}
        onClick={() => void loadDetail()}
      >
        Retry
      </button>
    </div>
  );

  const askResource = (asked: AskedQuestion) => {
    if (!aiReady) return;
    setTab('ai');
    setAiPromptInput(asked.question.prompt);
    setAiAsked(asked);
    void aiSession.prepare(
      async () => ({
        ...(await buildResourceQuestion({ ...asked, target: resolvedRef, detail, generation: effectiveAiGen })),
        asked,
      }),
      { mode: asked.followsUp ? 'followUp' : 'new' },
    );
  };
  const triggerResourceAi = (
    taskKind: AiTaskKind,
    prompt: string,
    extraAttachments: AiAttachmentSpec[] = [],
    includeYaml = true,
  ) => askResource({ question: { taskKind, prompt }, extraAttachments, includeYaml, followsUp: false });
  const askTemplate = ({ taskKind, prompt, neighbors, withoutLogs }: AiPlaybook) =>
    askResource({
      question: { taskKind, prompt, neighbors, withoutLogs },
      extraAttachments: [],
      includeYaml: true,
      followsUp: false,
    });
  // Keeps the connections and the choice of logs, and reads them again
  const askFollowUp = (prompt: string) => {
    const base = aiSession.state.asked ?? aiAsked;
    const extra = base?.extraAttachments ?? [];
    const shown = extra.find((a) => a.kind === 'podLogs');
    askResource({
      question: {
        taskKind: 'askQuestion',
        prompt,
        neighbors: base?.question.neighbors,
        logs: shown?.container
          ? { container: shown.container, previous: shown.previous ?? false }
          : base?.question.logs,
      },
      extraAttachments: extra.filter((a) => a.kind !== 'podLogs'),
      includeYaml: true,
      followsUp: true,
    });
  };
  const askTyped = () => {
    const prompt = aiPromptInput.trim();
    if (aiAsked?.question.prompt === prompt) askResource(aiAsked);
    else askFollowUp(prompt);
  };
  const cancelQuestion = () => {
    void aiSession.cancelQuestion();
    aiBoxRef.current?.focus();
  };
  const startOver = () => {
    setAiAsked(null);
    void aiSession.clear();
    aiBoxRef.current?.focus();
  };
  const aiBusy = aiSession.state.preparing || aiSession.state.streaming;

  const handleCitationJump = (cite: AiCitation) => {
    if (!cite.verified) return;
    setCitationReturn({ label: cite.targetLabel });
    const logs = aiSession.lastRequest()?.attachments.find((a) => a.kind === 'podLogs');
    if (cite.kind === 'log' && cite.logSeq != null && (isPod || logs?.container)) {
      setHighlightLogSeq(cite.logSeq);
      setCitedLogs(
        logs?.container
          ? {
              podName: logs.podName,
              container: logs.container,
              previous: logs.previous ?? false,
              jump: ++localDraftSeqRef.current,
            }
          : null,
      );
      if (maximized && splitEvidence) {
        setSplitEvidenceTab('logs');
      } else {
        setTab('logs');
      }
    } else if (cite.kind === 'yaml' && cite.yamlPath) {
      setHighlightYamlPath(cite.yamlPath);
      if (maximized && splitEvidence) {
        setSplitEvidenceTab('yaml');
      } else {
        setTab('yaml');
      }
    } else if (cite.kind === 'event' && cite.eventReason) {
      setHighlightEventReason(cite.eventReason);
      if (maximized && splitEvidence) {
        setSplitEvidenceTab('events');
      } else {
        setTab('events');
      }
    } else if (cite.kind === 'resource' && cite.resourceKind && cite.resourceName && onSelectSibling) {
      const matched = siblingRefs.find(
        (r) =>
          r.kind.toLowerCase() === cite.resourceKind?.toLowerCase() &&
          r.name.toLowerCase() === cite.resourceName?.toLowerCase(),
      );
      if (matched) {
        onSelectSibling(matched);
      }
    }
  };

  const gitOpsOwner = detail?.gitopsOwner ?? null;

  const getMaxDimension = (): number => {
    const parent = splitterRef.current?.parentElement;
    const rect = parent?.getBoundingClientRect();
    if (dock === 'right') {
      const avail = rect && rect.width > 0 ? rect.width : window.innerWidth || 1440;
      return Math.max(MIN_WIDTH, Math.floor(avail - MAIN_MIN_WIDTH_AND_SPLITTER));
    }
    const avail = rect && rect.height > 0 ? rect.height : window.innerHeight || 900;
    return Math.max(MIN_HEIGHT, Math.floor(avail - MAIN_MIN_HEIGHT_AND_SPLITTER));
  };

  const handleSplitterPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (maximized || e.button !== 0) return;
    e.preventDefault();
    const el = e.currentTarget;
    el.setPointerCapture?.(e.pointerId);
    const maxSize = getMaxDimension();
    const actualRect = asideRef.current?.getBoundingClientRect();
    const actualSize =
      dock === 'right'
        ? actualRect && actualRect.width > 0
          ? Math.round(actualRect.width)
          : width
        : actualRect && actualRect.height > 0
          ? Math.round(actualRect.height)
          : height;
    dragOriginRef.current = {
      startCoord: dock === 'right' ? e.clientX : e.clientY,
      startSize: actualSize,
      maxSize,
    };
    lastDragSizeRef.current = actualSize;
    setDragging(true);
  };

  const handleSplitterPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const origin = dragOriginRef.current;
    if (!origin) return;
    const currentCoord = dock === 'right' ? e.clientX : e.clientY;
    const delta = origin.startCoord - currentCoord;
    if (dock === 'right') {
      const nextW = Math.round(Math.max(MIN_WIDTH, Math.min(origin.maxSize, origin.startSize + delta)));
      lastDragSizeRef.current = nextW;
      const parentW = splitterRef.current?.parentElement?.getBoundingClientRect().width || window.innerWidth || 1200;
      setDragBadgeText(`${nextW}px · ${Math.round((nextW / parentW) * 100)}%`);
      onResizeWidth(nextW, false);
    } else {
      const nextH = Math.round(Math.max(MIN_HEIGHT, Math.min(origin.maxSize, origin.startSize + delta)));
      lastDragSizeRef.current = nextH;
      const parentH = splitterRef.current?.parentElement?.getBoundingClientRect().height || window.innerHeight || 800;
      setDragBadgeText(`${nextH}px · ${Math.round((nextH / parentH) * 100)}%`);
      onResizeHeight(nextH, false);
    }
  };

  const finishSplitterDrag = (e?: ReactPointerEvent<HTMLDivElement>) => {
    if (!dragOriginRef.current) return;
    if (e) {
      try {
        e.currentTarget.releasePointerCapture?.(e.pointerId);
      } catch {
        // ignore if already released
      }
    }
    const committed = lastDragSizeRef.current;
    dragOriginRef.current = null;
    lastDragSizeRef.current = null;
    setDragging(false);
    setDragBadgeText(null);
    if (committed !== null) {
      if (dock === 'right') onResizeWidth(committed, true);
      else onResizeHeight(committed, true);
    }
  };

  const handleSplitterKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const maxDim = getMaxDimension();
    if (dock === 'right') {
      if (e.key === 'ArrowLeft') {
        e.preventDefault();
        onResizeWidth(Math.min(maxDim, width + 32), true);
      } else if (e.key === 'ArrowRight') {
        e.preventDefault();
        onResizeWidth(Math.max(MIN_WIDTH, width - 32), true);
      } else if (e.key === 'Home') {
        e.preventDefault();
        onResizeWidth(MIN_WIDTH, true);
      } else if (e.key === 'End') {
        e.preventDefault();
        onResizeWidth(maxDim, true);
      }
    } else {
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        onResizeHeight(Math.min(maxDim, height + 32), true);
      } else if (e.key === 'ArrowDown') {
        e.preventDefault();
        onResizeHeight(Math.max(MIN_HEIGHT, height - 32), true);
      } else if (e.key === 'Home') {
        e.preventDefault();
        onResizeHeight(MIN_HEIGHT, true);
      } else if (e.key === 'End') {
        e.preventDefault();
        onResizeHeight(maxDim, true);
      }
    }
  };

  const handleCopyName = () => {
    void navigator.clipboard?.writeText(target.name);
    setCopiedName(true);
    window.setTimeout(() => setCopiedName(false), 1600);
  };

  const handleRevealSecret = async (key: string) => {
    if (revealedSecrets[key] !== undefined) {
      setRevealedSecrets((prev) => {
        const next = { ...prev };
        delete next[key];
        return next;
      });
      return;
    }
    if (!target.namespace) return;
    const reqKey = `${target.contextId}:${target.uid}`;
    const reqSeq = loadSeqRef.current;
    try {
      const value = await getApi().revealSecret(target.contextId, target.namespace, target.name, key);
      if (prevTargetKeyRef.current !== reqKey || loadSeqRef.current !== reqSeq) return;
      setRevealedSecrets((prev) => ({ ...prev, [key]: value }));
    } catch (err) {
      if (prevTargetKeyRef.current !== reqKey || loadSeqRef.current !== reqSeq) return;
      const msg =
        typeof err === 'object' && err && 'message' in err
          ? String((err as { message: unknown }).message)
          : String(err);
      setRevealedSecrets((prev) => ({ ...prev, [key]: `[Error: ${msg}]` }));
    }
  };

  const currentReplicas = detail?.summary.replicasDesired ?? 1;

  return (
    <>
      {!maximized && (
        <div
          ref={splitterRef}
          className={`inspector-splitter ${dock === 'right' ? 'vertical' : 'horizontal'}${dragging ? ' dragging' : ''}`}
          role="separator"
          aria-orientation={dock === 'right' ? 'vertical' : 'horizontal'}
          aria-label={
            dock === 'right'
              ? 'Resize inspector width (double-click to reset)'
              : 'Resize inspector height (double-click to reset)'
          }
          aria-valuemin={dock === 'right' ? MIN_WIDTH : MIN_HEIGHT}
          aria-valuemax={getMaxDimension()}
          aria-valuenow={dock === 'right' ? width : height}
          title={
            dock === 'right'
              ? 'Drag to resize inspector width (double-click to reset)'
              : 'Drag to resize inspector height (double-click to reset)'
          }
          tabIndex={0}
          onKeyDown={handleSplitterKeyDown}
          onPointerDown={handleSplitterPointerDown}
          onPointerMove={handleSplitterPointerMove}
          onPointerUp={finishSplitterDrag}
          onPointerCancel={finishSplitterDrag}
          onLostPointerCapture={() => finishSplitterDrag()}
          onDoubleClick={() => {
            if (dock === 'right') onResizeWidth(DEFAULT_WIDTH, true);
            else onResizeHeight(DEFAULT_HEIGHT, true);
          }}
        >
          <span className="inspector-splitter-grip" aria-hidden="true" />
          {dragging && dragBadgeText && <span className="inspector-size-badge">{dragBadgeText}</span>}
        </div>
      )}

      <aside
        ref={asideRef}
        tabIndex={-1}
        className={`inspector-pane dock-${dock}`}
        style={
          maximized
            ? undefined
            : dock === 'right'
              ? { width }
              : { height }
        }
        aria-label="Resource inspector"
      >
        <div
          className="inspector-header inspector-header-stacked"
          onDoubleClick={(e) => {
            if ((e.target as HTMLElement).closest('button')) return;
            onToggleMaximize();
          }}
        >
          {/* Row 1: Kind/status pills on left + utility icon strip on right */}
          <div className="inspector-header-top">
            <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap', minWidth: 0 }}>
              <span className="status-pill info">{effectiveKind}</span>
              {detail && (
                <HealthBadge
                  health={detail.summary.health}
                  label={detail.summary.statusLabel}
                  title={detail.summary.statusLabel}
                />
              )}
              {maximized && <span className="status-pill stale">Focus Mode</span>}
            </div>

            <div className="inspector-header-actions">
              {hasStepper && onSelectSibling && (
                <div
                  className="inspector-stepper"
                  role="group"
                  aria-label={`Resource ${siblingIndex + 1} of ${siblingRefs.length}`}
                >
                  <button
                    type="button"
                    className="btn btn-quiet"
                    style={{ padding: '2px 4px', minHeight: 24, minWidth: 24 }}
                    aria-label="Previous resource"
                    title="Previous resource in table"
                    disabled={siblingIndex <= 0}
                    onClick={() => {
                      const prev = siblingRefs[siblingIndex - 1];
                      if (prev) onSelectSibling(prev);
                    }}
                  >
                    <ChevronUp size={13} aria-hidden="true" />
                  </button>
                  <span className="inspector-stepper-count" aria-hidden="true">
                    {siblingIndex + 1}/{siblingRefs.length}
                  </span>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    style={{ padding: '2px 4px', minHeight: 24, minWidth: 24 }}
                    aria-label="Next resource"
                    title="Next resource in table"
                    disabled={siblingIndex >= siblingRefs.length - 1}
                    onClick={() => {
                      const next = siblingRefs[siblingIndex + 1];
                      if (next) onSelectSibling(next);
                    }}
                  >
                    <ChevronDown size={13} aria-hidden="true" />
                  </button>
                </div>
              )}
              <button
                type="button"
                className="btn btn-quiet"
                aria-label={dock === 'right' ? `Dock inspector to bottom (${shortcut('Ctrl+J')})` : `Dock inspector to right (${shortcut('Ctrl+J')})`}
                title={dock === 'right' ? `Dock bottom for wide logs (${shortcut('Ctrl+J')})` : `Dock right split (${shortcut('Ctrl+J')})`}
                onClick={onToggleDock}
              >
                {dock === 'right' ? <PanelBottom size={14} aria-hidden="true" /> : <PanelRight size={14} aria-hidden="true" />}
              </button>
              <button
                type="button"
                className="btn btn-quiet"
                aria-label={maximized ? `Restore inspector split (${shortcut('Ctrl+Shift+M')})` : `Maximize inspector to focus mode (${shortcut('Ctrl+Shift+M')})`}
                title={maximized ? `Restore split view (${shortcut('Ctrl+Shift+M')})` : `Full-workspace Focus Mode (${shortcut('Ctrl+Shift+M')})`}
                onClick={onToggleMaximize}
              >
                {maximized ? <Minimize2 size={14} aria-hidden="true" /> : <Maximize2 size={14} aria-hidden="true" />}
              </button>
              <button
                type="button"
                className="btn btn-quiet"
                aria-label={pinned ? 'Unpin inspector' : 'Pin inspector'}
                aria-pressed={pinned}
                onClick={onTogglePin}
                title={pinned ? 'Pinned across navigation within scope' : 'Pin inspector'}
              >
                <Pin size={14} aria-hidden="true" style={pinned ? { color: 'var(--wackops-brand-text)' } : undefined} />
              </button>
              <button
                type="button"
                className="btn btn-quiet"
                aria-label="Refresh resource"
                title="Refresh resource"
                onClick={() => void loadDetail()}
              >
                <RefreshCw size={14} aria-hidden="true" />
              </button>
              <button
                type="button"
                className="btn btn-quiet"
                aria-label="Close inspector"
                title="Close inspector (Esc)"
                onClick={onClose}
              >
                <X size={15} aria-hidden="true" />
              </button>
            </div>
          </div>

          {/* Row 2: Full-width resource name + Copy */}
          <div style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
            <h2 className="mono inspector-title" title={target.name}>
              {target.name}
            </h2>
            <button
              type="button"
              className="btn btn-quiet"
              style={{ padding: '2px 5px', minHeight: 24, minWidth: 24, flexShrink: 0 }}
              aria-label="Copy resource name"
              title={copiedName ? 'Copied!' : 'Copy resource name'}
              onClick={handleCopyName}
            >
              {copiedName ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
            </button>
          </div>

          {/* Row 3: Full-width context + namespace metadata */}
          <div className="inspector-scope">
            <div
              className="mono"
              style={{
                fontSize: '0.75rem',
                color: 'var(--wackops-ink-muted)',
                overflow: 'hidden',
                textOverflow: 'ellipsis',
                whiteSpace: 'nowrap',
              }}
              title={`${target.contextId} · ${target.namespace ? `ns: ${target.namespace}` : 'cluster-scoped'}`}
            >
              {target.contextId} · {target.namespace ? `ns: ${target.namespace}` : 'cluster-scoped'}
            </div>
            {gitOpsOwner && (
              <span className="status-pill stale" title={gitOpsDriftWarning(gitOpsOwner)}>
                <GitBranch size={12} aria-hidden="true" />
                <span>{gitOpsOwnerName(gitOpsOwner)}</span>
              </span>
            )}
          </div>
        </div>

        <div
          className="tab-list inspector-tabs"
          role="tablist"
          aria-label="Inspector sections"
          onKeyDown={(e) => {
            if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
            e.preventDefault();
            const idx = tabs.findIndex((t) => t.id === tab);
            const nextIdx =
              e.key === 'ArrowRight'
                ? (idx + 1) % tabs.length
                : (idx - 1 + tabs.length) % tabs.length;
            const nextTab = tabs[nextIdx];
            if (nextTab) setTab(nextTab.id);
          }}
        >
          {tabs.map((t) => (
            <button
              key={t.id}
              ref={t.id === 'ai' ? aiTabBtnRef : undefined}
              id={`inspector-tab-${t.id}`}
              type="button"
              role="tab"
              aria-selected={tab === t.id}
              aria-controls="inspector-tabpanel"
              className="tab-btn"
              onClick={() => setTab(t.id)}
            >
              {t.id === 'ai' ? (
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                  <BrainCircuit size={13} aria-hidden="true" style={{ color: 'var(--wackops-ai-icon)' }} />
                  {t.label}
                </span>
              ) : (
                t.label
              )}
            </button>
          ))}
        </div>

        {aiReady && citationReturn && tab !== 'ai' && (
          <div className="ai-return-breadcrumb" style={{ margin: '8px 14px 0', flexShrink: 0 }}>
            <span>
              Jumped from AI citation: <strong className="mono">{citationReturn.label}</strong>
            </span>
            <button
              type="button"
              className="btn btn-ai"
              style={{ padding: '2px 8px', minHeight: 24, fontSize: '0.75rem' }}
              onClick={() => {
                setTab('ai');
                setCitationReturn(null);
                window.setTimeout(() => aiTabBtnRef.current?.focus(), 0);
              }}
            >
              <ArrowLeft size={12} aria-hidden="true" />
              Back to AI Analysis
            </button>
          </div>
        )}

        <div
          id="inspector-tabpanel"
          role="tabpanel"
          aria-labelledby={`inspector-tab-${tab}`}
          className="inspector-body"
        >
          <RequestStateBanner
            state={state}
            resourceLabel={`${effectiveKind} ${target.name}`}
            scopeText={target.namespace ? `namespace ${target.namespace}` : 'cluster scope'}
            error={error}
            onRetry={() => void loadDetail()}
            onExplainRbac={
              aiReady && state === 'unauthorized' && onExplainRbacDenial
                ? () =>
                    onExplainRbacDenial(
                      error?.message ?? `403 Forbidden reading ${effectiveKind}/${target.name}`,
                    )
                : undefined
            }
          />

          {detail && tab === 'overview' && (
            <>
              {aiReady && (detail.summary.health === 'danger' || detail.summary.health === 'warning') && (
                <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
                  <button
                    type="button"
                    className="btn btn-ai"
                    onClick={() =>
                      triggerResourceAi(
                        'diagnoseIncident',
                        `Diagnose why ${effectiveKind} '${target.name}' is in state '${detail.summary.statusLabel}' and propose safe next checks.`,
                      )
                    }
                  >
                    <BrainCircuit size={14} aria-hidden="true" />
                    Diagnose {effectiveKind}
                  </button>
                </div>
              )}
              <div className="card" style={{ padding: 12 }}>
                <div className="kv-grid-2col">
                  <div className="kv-pair">
                    <span className="kv-key">API Version</span>
                    <span className="kv-val mono">{detail.summary.resourceRef.apiVersion}</span>
                  </div>
                  <div className="kv-pair">
                    <span className="kv-key">Age</span>
                    <span className="kv-val mono tabular">{formatAge(detail.summary.ageSeconds)}</span>
                  </div>
                  <div className="kv-pair">
                    <span className="kv-key">Resource Version</span>
                    <span className="kv-val mono tabular">{detail.summary.resourceRef.resourceVersion ?? '-'}</span>
                  </div>
                  {detail.summary.nodeName && (
                    <div className="kv-pair">
                      <span className="kv-key">Node</span>
                      <span className="kv-val mono">{detail.summary.nodeName}</span>
                    </div>
                  )}
                  {detail.summary.podIp && (
                    <div className="kv-pair">
                      <span className="kv-key">{effectiveKind === 'Node' ? 'Internal IP' : 'Pod IP'}</span>
                      <span className="kv-val mono tabular">{detail.summary.podIp}</span>
                    </div>
                  )}
                  {Object.entries(detail.summary.summaryFields)
                    .filter(([k]) => {
                      if (detail.summary.nodeName && k === 'Node') return false;
                      if (detail.summary.podIp && (k === 'Internal IP' || k === 'Pod IP' || k === 'IP')) return false;
                      return true;
                    })
                    .map(([k, v]) => (
                      <div key={k} className="kv-pair">
                        <span className="kv-key">{k}</span>
                        <span className="kv-val mono tabular">{v}</span>
                      </div>
                    ))}
                </div>
                {detail.metricsNote && (
                  <div
                    style={{
                      marginTop: 10,
                      paddingTop: 8,
                      borderTop: '1px solid var(--wackops-border-subtle)',
                      fontSize: '0.74rem',
                      color: 'var(--wackops-ink-muted)',
                    }}
                  >
                    {detail.metricsNote}
                  </div>
                )}
              </div>

              {detail.usesGpu && (
                <GpuDetailsCard
                  key={detail.summary.resourceRef.uid}
                  detail={detail}
                  generation={generation}
                  onSelect={(ref) => onSelectSibling?.(ref)}
                />
              )}

              {detail.summary.containers.length > 0 && (
                <section className="card" style={{ padding: 12 }}>
                  <h3 style={{ margin: '0 0 8px', fontSize: '0.84rem' }}>Containers</h3>
                  <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                    {detail.summary.containers.map((c) => {
                      const cpuSpec =
                        c.cpuRequest || c.cpuLimit
                          ? `${c.cpuRequest ?? '-'} req / ${c.cpuLimit ?? 'no limit'}`
                          : 'unspecified';
                      const memSpec =
                        c.memoryRequest || c.memoryLimit
                          ? `${c.memoryRequest ?? '-'} req / ${c.memoryLimit ?? 'no limit'}`
                          : c.hasMemoryLimit
                            ? 'limit set'
                            : 'no limit';
                      return (
                        <div
                          key={c.name}
                          style={{
                            padding: 9,
                            borderRadius: 6,
                            background: 'var(--wackops-bg-sunken)',
                            fontSize: '0.8rem',
                          }}
                        >
                          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
                            <strong className="mono">{c.name}</strong>
                            <HealthBadge
                              health={c.ready ? 'healthy' : c.reason ? 'danger' : 'warning'}
                              label={c.reason ?? c.state}
                            />
                          </div>
                          <div className="mono" style={{ fontSize: '0.74rem', color: 'var(--wackops-ink-muted)', marginTop: 4, wordBreak: 'break-all' }}>
                            {c.image}
                          </div>
                          <div className="tabular mono" style={{ fontSize: '0.74rem', marginTop: 5, color: 'var(--wackops-ink-muted)', display: 'flex', flexWrap: 'wrap', gap: '4px 12px' }}>
                            <span>Restarts: <strong style={{ color: 'var(--wackops-ink-primary)' }}>{c.restarts}</strong></span>
                            <span>CPU: {cpuSpec}</span>
                            <span>Mem: {memSpec}</span>
                          </div>
                          {c.lastTermination && (
                            <div
                              style={{
                                fontSize: '0.76rem',
                                marginTop: 5,
                                color: c.lastTermination.exitCode === 0
                                  ? 'var(--wackops-ink-muted)'
                                  : 'var(--wackops-warning-text)',
                              }}
                            >
                              Previous run ended: {c.lastTermination.reason ?? 'Unknown reason'}
                              {c.lastTermination.exitCode !== null && ` (exit code ${c.lastTermination.exitCode})`}
                              {c.lastTermination.finishedAt && `, ${formatUtcTimestamp(c.lastTermination.finishedAt)}`}
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                </section>
              )}

              {detail.secretKeys && (
                <section className="card" style={{ padding: 12 }}>
                  <h3 style={{ margin: '0 0 6px', fontSize: '0.84rem' }}>Secret Keys (Masked by default)</h3>
                  <p style={{ margin: '0 0 8px', fontSize: '0.76rem', color: 'var(--wackops-ink-muted)' }}>
                    Revealed values stay strictly in memory and are cleared when you navigate away.
                  </p>
                  <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                    {detail.secretKeys.map((sk) => (
                      <div
                        key={sk.key}
                        style={{
                          display: 'flex',
                          flexDirection: 'column',
                          gap: 4,
                          padding: 8,
                          borderRadius: 6,
                          background: 'var(--wackops-bg-sunken)',
                        }}
                      >
                        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                          <span className="mono" style={{ fontWeight: 600, fontSize: '0.8rem' }}>
                            {sk.key} ({sk.byteLength} bytes)
                          </span>
                          <button
                            type="button"
                            className="btn btn-quiet"
                            onClick={() => void handleRevealSecret(sk.key)}
                          >
                            {revealedSecrets[sk.key] !== undefined ? (
                              <>
                                <EyeOff size={13} aria-hidden="true" /> Hide
                              </>
                            ) : (
                              <>
                                <Eye size={13} aria-hidden="true" /> Reveal
                              </>
                            )}
                          </button>
                        </div>
                        {revealedSecrets[sk.key] !== undefined && (
                          <pre className="code-box wrap" style={{ margin: 0 }}>
                            {revealedSecrets[sk.key]}
                          </pre>
                        )}
                      </div>
                    ))}
                  </div>
                </section>
              )}

              {cmDraft && (
                <section className="card" style={{ padding: 12 }}>
                  <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 8 }}>
                    <h3 style={{ margin: 0, fontSize: '0.84rem' }}>ConfigMap Data</h3>
                    <button
                      type="button"
                      className="btn"
                      disabled={isOffline}
                      onClick={() =>
                        onPreviewMutation({
                          contextId: resolvedRef.contextId,
                          target: resolvedRef,
                          mutationKind: 'patchConfigMap',
                          desiredReplicas: null,
                          yamlContent: null,
                          configMapData: cmDraft,
                          targetRevision: null,
                        })
                      }
                    >
                      Preview ConfigMap update
                    </button>
                  </div>
                  <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                    {Object.entries(cmDraft).map(([k, v]) => (
                      <label key={k} style={{ display: 'flex', flexDirection: 'column', gap: 3, fontSize: '0.78rem' }}>
                        <span className="mono" style={{ fontWeight: 600 }}>{k}</span>
                        <input
                          type="text"
                          className="input mono"
                          value={v}
                          onChange={(e) => setCmDraft((prev) => ({ ...(prev ?? {}), [k]: e.target.value }))}
                        />
                      </label>
                    ))}
                  </div>
                </section>
              )}

              {detail.conditions.length > 0 && (
                <section className="card" style={{ padding: 12 }}>
                  <h3 style={{ margin: '0 0 8px', fontSize: '0.84rem' }}>Conditions</h3>
                  <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                    {detail.conditions.map((c, idx) => {
                      const isLast = idx === detail.conditions.length - 1;
                      const statusColor =
                        c.status === 'True'
                          ? 'var(--wackops-healthy-text)'
                          : c.status === 'False'
                            ? 'var(--wackops-ink-muted)'
                            : 'var(--wackops-warning-text)';
                      return (
                        <div
                          key={idx}
                          style={{
                            fontSize: '0.8rem',
                            borderBottom: isLast ? 'none' : '1px solid var(--wackops-border-subtle)',
                            paddingBottom: isLast ? 0 : 6,
                          }}
                        >
                          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                            <strong>{c.conditionType}</strong>
                            <span className="mono" style={{ color: statusColor, fontWeight: 600 }}>
                              {c.status}
                            </span>
                          </div>
                          {c.message && <div style={{ color: 'var(--wackops-ink-muted)', marginTop: 2 }}>{c.message}</div>}
                        </div>
                      );
                    })}
                  </div>
                </section>
              )}
            </>
          )}

          {detail && tab === 'yaml' && (
            <YamlViewer
              key={targetInstanceKey}
              yaml={detail.yaml}
              canEdit={effectiveKind !== 'Secret' && !isOffline}
              highlightPath={highlightYamlPath}
              externalDraft={yamlExternalDraft}
              onExplainYaml={
                aiReady && effectiveKind !== 'Secret'
                  ? () =>
                      triggerResourceAi(
                        'explainResource',
                        `Explain this ${effectiveKind} '${target.name}' YAML spec, operational risks, and any misconfigurations.`,
                        [],
                        true,
                      )
                  : undefined
              }
              onPreviewApplyYaml={(editedYaml, aiAttribution) =>
                onPreviewMutation({
                  contextId: resolvedRef.contextId,
                  target: resolvedRef,
                  // A draft from the AI can be a part of the object
                  mutationKind: aiAttribution ? 'patchYaml' : 'applyYaml',
                  desiredReplicas: null,
                  yamlContent: editedYaml,
                  configMapData: null,
                  targetRevision: null,
                  aiAttribution: aiAttribution ?? null,
                })
              }
            />
          )}

          {detail && tab === 'events' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {aiReady && detail.events.length > 0 && (
                <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
                  <button
                    type="button"
                    className="btn btn-ai"
                    onClick={() =>
                      triggerResourceAi(
                        'diagnoseIncident',
                        `Explain the Kubernetes Events for ${effectiveKind} '${target.name}' and the likely cause of any problem they show.`,
                        [],
                        false,
                      )
                    }
                  >
                    <BrainCircuit size={14} aria-hidden="true" />
                    Explain Events
                  </button>
                </div>
              )}
              {eventsUnreadable}
              {eventsUnreadable ? null : detail.events.length === 0 ? (
                <div className="empty-state" style={{ padding: 16 }}>
                  <p>No Kubernetes events recorded for this resource.</p>
                </div>
              ) : (
                detail.events.map((ev) => {
                  const isCited =
                    highlightEventReason !== null &&
                    ev.reason.toLowerCase() === highlightEventReason.toLowerCase();
                  return (
                    <div
                      key={ev.uid}
                      className={`card${isCited ? ' ai-citation-highlight' : ''}`}
                      style={{ padding: 10, fontSize: '0.8rem' }}
                    >
                      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                        <HealthBadge
                          health={ev.eventType === 'Warning' ? 'warning' : 'info'}
                          label={`${ev.eventType}: ${ev.reason}`}
                        />
                        <span className="tabular" style={{ color: 'var(--wackops-ink-muted)' }}>
                          x{ev.count}
                        </span>
                      </div>
                      <p style={{ margin: '6px 0 0' }}>{ev.message}</p>
                    </div>
                  );
                })
              )}
            </div>
          )}

          {detail && tab === 'logs' && logPod && !isPod && (
            <p style={{ margin: '0 0 8px', fontSize: '0.78rem' }}>
              Logs of Pod <strong className="mono">{logPod}</strong>
            </p>
          )}
          {detail && tab === 'logs' && logPod && resolvedRef.namespace && (
            <LogViewer
              key={logViewerKey}
              contextId={resolvedRef.contextId}
              generation={generation}
              namespace={resolvedRef.namespace}
              podName={logPod}
              containers={logContainers}
              initialSource={citedLogs}
              highlightSeq={highlightLogSeq}
              onExplainLogs={
                aiReady && isPod
                  ? (payload: { container: string | null; previous: boolean; lines: LogLine[] }) =>
                      triggerResourceAi(
                        'analyzeLogs',
                        `Analyze these ${payload.previous ? 'previous ' : ''}container logs from Pod '${resolvedRef.name}' and explain what they show, with [Log L<seq>] citations. If there is an error, isolate the primary error chain. If there is none, say so.`,
                        [
                          {
                            kind: 'podLogs',
                            namespace: resolvedRef.namespace!,
                            podName: resolvedRef.name,
                            container: payload.container,
                            previous: payload.previous,
                            lines: payload.lines,
                          },
                        ],
                        false,
                      )
                  : undefined
              }
            />
          )}

          {detail && tab === 'debug' && isPod && resolvedRef.namespace && (
            <TerminalPane
              key={targetInstanceKey}
              contextId={resolvedRef.contextId}
              namespace={resolvedRef.namespace}
              podName={resolvedRef.name}
              containers={detail.summary.containers}
              writeModeActive={writeModeActive}
              isOffline={isOffline}
              prefillCommand={execPrefill}
            />
          )}

          {detail && tab === 'actions' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
              <div className={`state-banner ${writeModeActive ? 'warning' : 'info'}`}>
                <span>
                  {writeModeActive
                    ? 'Write Mode is active for this context. Every action still opens a preview and dry-run before applying.'
                    : 'Read-Only guardrail is active. You can preview changes and copy them as a patch for Git. Enable Write Mode in the top bar to apply them.'}
                </span>
              </div>

              {isScalable && (
                <section className="card" style={{ padding: 12 }}>
                  <h3 style={{ margin: '0 0 8px', fontSize: '0.86rem' }}>Scale replicas</h3>
                  <div className="toolbar-row">
                    <label style={{ fontSize: '0.8rem' }}>
                      Desired replicas (current: {currentReplicas})
                      <input
                        type="number"
                        className="input tabular"
                        style={{ width: 84, marginLeft: 8 }}
                        min={0}
                        max={500}
                        value={scaleValue}
                        onChange={(e) => setScaleValue(Math.max(0, Number(e.target.value)))}
                      />
                    </label>
                    <button
                      type="button"
                      className="btn btn-primary"
                      disabled={isOffline || scaleValue === currentReplicas}
                      title={
                        isOffline
                          ? 'Cluster is offline'
                          : scaleValue === currentReplicas
                            ? 'Desired replicas match current value (no-op disabled)'
                            : undefined
                      }
                      onClick={() =>
                        onPreviewMutation({
                          contextId: resolvedRef.contextId,
                          target: resolvedRef,
                          mutationKind: 'scale',
                          desiredReplicas: scaleValue,
                          yamlContent: null,
                          configMapData: null,
                          targetRevision: null,
                        })
                      }
                    >
                      <Scale size={14} aria-hidden="true" />
                      Preview scale
                    </button>
                  </div>
                </section>
              )}

              {isRestartable && (
                <section className="card" style={{ padding: 12 }}>
                  <h3 style={{ margin: '0 0 8px', fontSize: '0.86rem' }}>Rollout restart</h3>
                  <p style={{ margin: '0 0 8px', fontSize: '0.8rem', color: 'var(--wackops-ink-muted)' }}>
                    Patches the pod template restart annotation to roll pods safely.
                  </p>
                  <button
                    type="button"
                    className="btn"
                    disabled={isOffline}
                    onClick={() =>
                      onPreviewMutation({
                        contextId: resolvedRef.contextId,
                        target: resolvedRef,
                        mutationKind: 'restart',
                        desiredReplicas: null,
                        yamlContent: null,
                        configMapData: null,
                        targetRevision: null,
                      })
                    }
                  >
                    <RotateCw size={14} aria-hidden="true" />
                    Preview restart
                  </button>
                </section>
              )}

              {isCronJob && (
                <section className="card" style={{ padding: 12 }}>
                  <h3 style={{ margin: '0 0 8px', fontSize: '0.86rem' }}>CronJob schedule control</h3>
                  <div className="toolbar-row">
                    <button
                      type="button"
                      className="btn"
                      disabled={isOffline}
                      onClick={() =>
                        onPreviewMutation({
                          contextId: resolvedRef.contextId,
                          target: resolvedRef,
                          mutationKind: 'suspendCronJob',
                          desiredReplicas: null,
                          yamlContent: null,
                          configMapData: null,
                          targetRevision: null,
                        })
                      }
                    >
                      Preview suspend
                    </button>
                    <button
                      type="button"
                      className="btn"
                      disabled={isOffline}
                      onClick={() =>
                        onPreviewMutation({
                          contextId: resolvedRef.contextId,
                          target: resolvedRef,
                          mutationKind: 'resumeCronJob',
                          desiredReplicas: null,
                          yamlContent: null,
                          configMapData: null,
                          targetRevision: null,
                        })
                      }
                    >
                      Preview resume
                    </button>
                  </div>
                </section>
              )}

              <section className="card" style={{ padding: 12, borderColor: 'var(--wackops-danger-icon)' }}>
                <h3 style={{ margin: '0 0 6px', fontSize: '0.86rem', color: 'var(--wackops-danger-text)' }}>
                  Delete {effectiveKind}
                </h3>
                <p style={{ margin: '0 0 8px', fontSize: '0.8rem', color: 'var(--wackops-ink-muted)' }}>
                  Requires Write Mode, RBAC authorization, preview, and typing the exact resource name.
                </p>
                <button
                  type="button"
                  className="btn btn-danger"
                  disabled={isOffline}
                  onClick={() =>
                    onPreviewMutation({
                      contextId: resolvedRef.contextId,
                      target: resolvedRef,
                      mutationKind: 'delete',
                      desiredReplicas: null,
                      yamlContent: null,
                      configMapData: null,
                      targetRevision: null,
                    })
                  }
                >
                  <Trash2 size={14} aria-hidden="true" />
                  Preview delete {target.name}
                </button>
              </section>
            </div>
          )}

          {aiReady && tab === 'ai' && (
            <div className={`ai-split-evidence${maximized && splitEvidence ? ' active' : ''}`}>
              <div className="ai-split-col">
                <div className="toolbar-row" style={{ justifyContent: 'space-between' }}>
                  <div className="toolbar-row">
                    <button
                      type="button"
                      className="btn btn-ai"
                      disabled={aiBusy}
                      onClick={() =>
                        triggerResourceAi(
                          'diagnoseIncident',
                          `Diagnose ${effectiveKind} '${target.name}' status, conditions, and Warning events.`,
                        )
                      }
                    >
                      <BrainCircuit size={13} aria-hidden="true" />
                      Diagnose {effectiveKind}
                    </button>
                  </div>

                  {maximized && (
                    <button
                      type="button"
                      className={splitEvidence ? 'btn btn-toggle-active' : 'btn'}
                      aria-pressed={splitEvidence}
                      onClick={() => setSplitEvidence((v) => !v)}
                    >
                      <Columns2 size={13} aria-hidden="true" />
                      Split with Evidence
                    </button>
                  )}
                </div>

                <AiPlaybooks choice={playbooksFor(effectiveKind, detail)} disabled={aiBusy} onAsk={askTemplate} />

                <div style={{ display: 'flex', gap: 6 }}>
                  <textarea
                    ref={aiBoxRef}
                    className="input"
                    rows={aiPromptInput.length > 110 ? 5 : 2}
                    style={{ flex: 1, resize: 'vertical', fontSize: '0.8rem' }}
                    aria-label="Ask AI about this resource"
                    placeholder={`Ask about ${effectiveKind}/${target.name} (${shortcut('Ctrl+Enter')} to prepare context)...`}
                    value={aiPromptInput}
                    onChange={(e) => {
                      setAiPromptInput(e.target.value);
                      if (!e.target.value.trim()) setAiAsked(null);
                    }}
                    onKeyDown={(e) => {
                      if ((e.ctrlKey || e.metaKey) && e.key === 'Enter' && aiPromptInput.trim()) {
                        e.preventDefault();
                        askTyped();
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="btn btn-ai"
                    style={{ alignSelf: 'flex-end' }}
                    disabled={!aiPromptInput.trim() || aiBusy}
                    onClick={askTyped}
                  >
                    <BrainCircuit size={13} aria-hidden="true" />
                    Prepare
                  </button>
                </div>

                <div className="ai-preparing">
                  <span role="status">{aiSession.state.preparing && 'Reading what the answer needs...'}</span>
                  {aiSession.state.preparing && (
                    <button type="button" className="btn btn-quiet" onClick={cancelQuestion}>
                      Cancel
                    </button>
                  )}
                </div>

                {aiSession.state.gaps.length > 0 && (
                  <div className="state-banner warning" role="status">
                    <ul className="ai-gaps" aria-label="Missing from this question">
                      {aiSession.state.gaps.map((gap) => (
                        <li key={gap}>{gap}</li>
                      ))}
                    </ul>
                  </div>
                )}

                <AiConversation turns={aiSession.state.turns} onStartOver={startOver} />

                {aiSession.state.manifest &&
                  !aiSession.state.manifestConsumed &&
                  !aiSession.state.streaming &&
                  !aiSession.state.result && (
                  <AiContextManifest
                    manifest={aiSession.state.manifest}
                    preparing={aiSession.state.preparing}
                    onToggleAttachment={(id, enabled) => void aiSession.toggleAttachment(id, enabled)}
                    onToggleScrubPii={(enabled) => void aiSession.toggleScrubPii(enabled)}
                    onRaiseLimit={(limit) => void aiSession.raiseLimit(limit)}
                    onSend={() =>
                      aiSession.state.manifest && void aiSession.sendManifest(aiSession.state.manifest)
                    }
                    onCancel={cancelQuestion}
                  />
                )}

                {(aiSession.state.streaming ||
                  aiSession.state.result ||
                  aiSession.state.streamText ||
                  aiSession.state.stopped ||
                  aiSession.state.errorDetail) && (
                  <AiAnalysisCard
                    title={`${effectiveKind}/${target.name}`}
                    question={aiSession.state.question}
                    names={aiSession.names}
                    missing={missingEvidence(aiSession.state.manifest)}
                    roomierLimit={aiSession.state.manifest?.roomierLimit}
                    onRaiseLimit={(limit) => void aiSession.raiseLimit(limit)}
                    modelLabel={aiSession.state.manifest?.model}
                    endpointHost={aiSession.state.manifest?.endpointHost}
                    streaming={aiSession.state.streaming}
                    stopped={aiSession.state.stopped}
                    streamText={aiSession.state.streamText}
                    result={aiSession.state.result}
                    errorState={aiSession.state.errorState}
                    errorDetail={aiSession.state.errorDetail}
                    usage={aiSession.state.usage}
                    durationMs={aiSession.state.durationMs}
                    answerEnd={aiSession.state.answerEnd}
                    reviewFirst={aiSession.state.manifest?.egressPolicy === 'ask'}
                    gitOpsOwner={gitOpsOwner}
                    onStop={() => void aiSession.stopStream()}
                    onRegenerate={() => void aiSession.regenerate()}
                    onClear={startOver}
                    onAsk={askFollowUp}
                    onClickCitation={handleCitationJump}
                    onOpenYamlDraft={
                      effectiveKind !== 'Secret'
                        ? (yamlText) => {
                            const attr = [
                              aiSession.state.manifest?.endpointHost,
                              aiSession.state.manifest?.model,
                            ]
                              .filter(Boolean)
                              .join('/');
                            setYamlExternalDraft({
                              yaml: yamlText,
                              seq: ++localDraftSeqRef.current,
                              attribution: attr || 'AI Assistant',
                            });
                            setTab('yaml');
                          }
                        : undefined
                    }
                    onPreviewDraftMutation={(req) => onPreviewMutation(req)}
                    onLoadDiagnosticExec={
                      isPod
                        ? (_ns, _pod, container, command) => {
                            setExecPrefill({
                              command: formatShellCommand(command),
                              container,
                              seq: ++localDraftSeqRef.current,
                            });
                            setTab('debug');
                          }
                        : undefined
                    }
                    onOpenSettings={onOpenAiSettings}
                  />
                )}
              </div>

              {maximized && splitEvidence && detail && (
                <div
                  className="ai-split-col"
                  style={{ borderLeft: '1px solid var(--wackops-border-subtle)', paddingLeft: 12 }}
                >
                  <div className="segmented-group" role="group" aria-label="Evidence panel view">
                    {(['yaml', 'events', ...(logPod ? (['logs'] as const) : [])] as const).map((evTab) => (
                      <button
                        key={evTab}
                        type="button"
                        className="segmented-btn"
                        aria-pressed={splitEvidenceTab === evTab}
                        onClick={() => setSplitEvidenceTab(evTab)}
                      >
                        {evTab === 'yaml' ? 'YAML' : evTab === 'events' ? 'Events' : 'Logs'}
                      </button>
                    ))}
                  </div>
                  {splitEvidenceTab === 'yaml' && (
                    <YamlViewer
                      key={`split-yaml-${targetInstanceKey}`}
                      yaml={detail.yaml}
                      canEdit={false}
                      highlightPath={highlightYamlPath}
                      onPreviewApplyYaml={() => {}}
                    />
                  )}
                  {splitEvidenceTab === 'events' && (
                    <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                      {eventsUnreadable}
                      {detail.events.map((ev) => (
                        <div key={ev.uid} className="card" style={{ padding: 8, fontSize: '0.78rem' }}>
                          <HealthBadge
                            health={ev.eventType === 'Warning' ? 'warning' : 'info'}
                            label={`${ev.eventType}: ${ev.reason}`}
                          />
                          <p style={{ margin: '4px 0 0' }}>{ev.message}</p>
                        </div>
                      ))}
                    </div>
                  )}
                  {splitEvidenceTab === 'logs' && logPod && resolvedRef.namespace && (
                    <LogViewer
                      key={`split-logs-${logViewerKey}`}
                      contextId={resolvedRef.contextId}
                      generation={generation}
                      namespace={resolvedRef.namespace}
                      podName={logPod}
                      containers={logContainers}
                      initialSource={citedLogs}
                      highlightSeq={highlightLogSeq}
                    />
                  )}
                </div>
              )}
            </div>
          )}
        </div>
      </aside>
    </>
  );
}
