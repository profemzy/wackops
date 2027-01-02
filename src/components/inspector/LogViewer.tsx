import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  ArrowDown,
  BrainCircuit,
  Clock,
  Copy,
  Download,
  Hash,
  History,
  Pause,
  Play,
  RefreshCw,
  WrapText,
} from 'lucide-react';
import { getApi } from '@/api/client';
import type { ContainerSummary, ContextId, Generation, LogLine } from '@/types/ipc';
import type { LogSource } from '@/components/ai/playbooks';
import { shortcut } from '@/platform';

const MAX_LOG_RING_LINES = 20_000;
const ISO_TS_RE = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?)\s+(.*)$/;
const STRUCT_ERR_RE = /(?:level|lvl|severity)\s*[:=]\s*["']?(?:error|err|fatal|panic|crit|critical)\b/i;
const STRUCT_WARN_RE = /(?:level|lvl|severity)\s*[:=]\s*["']?(?:warn|warning)\b/i;
const STRUCT_INFO_RE = /(?:level|lvl|severity)\s*[:=]\s*["']?(?:info|notice)\b/i;
const BENIGN_ERR_RE = /\b(?:err(?:or)?s?\s*[:=]\s*(?:nil|null|none|false|0|""|'')|no\s+errors?)\b/i;
const TOKEN_ERR_RE = /(?:^|[\s[\](|])(?:ERROR|FATAL|PANIC|CRITICAL|EXCEPTION)(?:[\s:\]|)]|$)/;
const TOKEN_WARN_RE = /(?:^|[\s[\](|])(?:WARN|WARNING)(?:[\s:\]|)]|$)/i;
const TOKEN_INFO_RE = /(?:^|[\s[\](|])(?:INFO)(?:[\s:\]|)]|$)/i;

type LogLevel = 'error' | 'warn' | 'info' | 'other';
type LogLevelFilter = 'all' | 'error' | 'warn';

interface ParsedLogLine {
  seq: number;
  rawText: string;
  tsDisplay: string | null;
  body: string;
  searchable: string;
  level: LogLevel;
}

function classifyBody(body: string): LogLevel {
  if (STRUCT_ERR_RE.test(body)) return 'error';
  if (STRUCT_WARN_RE.test(body)) return 'warn';
  if (STRUCT_INFO_RE.test(body)) return 'info';
  if (TOKEN_ERR_RE.test(body) && !BENIGN_ERR_RE.test(body)) return 'error';
  if (TOKEN_WARN_RE.test(body)) return 'warn';
  if (TOKEN_INFO_RE.test(body)) return 'info';
  return 'other';
}

function parseLogLine(line: LogLine): ParsedLogLine {
  const match = ISO_TS_RE.exec(line.text);
  const rawTs = match ? match[1]! : line.timestamp;
  const body = match ? match[2]! : line.text;
  const tsDisplay = rawTs ? rawTs.replace('T', ' ').replace(/\.\d+Z$/, 'Z') : null;
  const searchable = `${tsDisplay ?? ''} ${body}`.toLowerCase();
  return {
    seq: line.seq,
    rawText: line.text,
    tsDisplay,
    body,
    searchable,
    level: classifyBody(body),
  };
}

function highlightMatches(text: string, query: string): ReactNode {
  if (!query) return text;
  const lower = text.toLowerCase();
  const qLower = query.toLowerCase();
  const parts: ReactNode[] = [];
  let cursor = 0;
  let idx = lower.indexOf(qLower, cursor);
  let key = 0;
  while (idx !== -1) {
    if (idx > cursor) parts.push(text.slice(cursor, idx));
    parts.push(
      <mark key={key++} className="log-mark">
        {text.slice(idx, idx + query.length)}
      </mark>,
    );
    cursor = idx + query.length;
    idx = lower.indexOf(qLower, cursor);
  }
  if (cursor < text.length) parts.push(text.slice(cursor));
  return parts;
}

interface LogViewerProps {
  contextId: ContextId;
  generation: Generation;
  namespace: string;
  podName: string;
  containers: Pick<ContainerSummary, 'name' | 'state'>[];
  /** Which logs to show first, otherwise the current ones of the first container. */
  initialSource?: LogSource | null;
  highlightSeq?: number | null;
  onExplainLogs?: (payload: {
    container: string | null;
    previous: boolean;
    lines: LogLine[];
  }) => void;
}

export function LogViewer({
  contextId,
  generation,
  namespace,
  podName,
  containers,
  initialSource = null,
  highlightSeq = null,
  onExplainLogs,
}: LogViewerProps) {
  const defaultContainer = containers[0]?.name ?? '';
  const [container, setContainer] = useState(initialSource?.container ?? defaultContainer);
  const [previous, setPrevious] = useState(initialSource?.previous ?? false);
  const [timestamps, setTimestamps] = useState(true);
  const [showLineNumbers, setShowLineNumbers] = useState(true);
  const [tailLines, setTailLines] = useState(200);
  const [following, setFollowing] = useState(false);
  const [wrap, setWrap] = useState(true);
  const [levelFilter, setLevelFilter] = useState<LogLevelFilter>('all');
  const [search, setSearch] = useState('');
  const [lines, setLines] = useState<LogLine[]>([]);
  const [loading, setLoading] = useState(true);
  const [streamEnded, setStreamEnded] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [autoScrollLocked, setAutoScrollLocked] = useState(true);
  const [hasOverflow, setHasOverflow] = useState(false);

  const streamIdRef = useRef<string | null>(null);
  const followSeqRef = useRef(0);
  const mountedRef = useRef(true);
  const boxRef = useRef<HTMLDivElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const programmaticScrollRef = useRef(false);
  const highlightedLineRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (highlightSeq !== null && highlightedLineRef.current) {
      setAutoScrollLocked(false);
      highlightedLineRef.current.scrollIntoView({ block: 'center', behavior: 'smooth' });
    }
  }, [highlightSeq]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      followSeqRef.current += 1;
      void stopActiveStream();
    };
  }, []);

  // Support Ctrl+F inside LogViewer to focus log search directly
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') {
        const active = document.activeElement as HTMLElement | null;
        if (active?.closest('.inspector-pane') || document.querySelector('.workspace-body.inspector-focused')) {
          e.preventDefault();
          searchInputRef.current?.focus();
          searchInputRef.current?.select();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const containerNamesKey = containers.map((c) => c.name).join('\0');
  useEffect(() => {
    const names = containerNamesKey ? containerNamesKey.split('\0') : [];
    setContainer((prev) => {
      if (prev && names.includes(prev)) return prev;
      return names[0] ?? '';
    });
  }, [podName, containerNamesKey]);

  const stopActiveStream = async () => {
    followSeqRef.current += 1;
    if (streamIdRef.current) {
      const id = streamIdRef.current;
      streamIdRef.current = null;
      await getApi().stopLogStream(id).catch(() => {});
    }
  };

  const scrollToBottom = () => {
    const el = boxRef.current;
    if (!el) return;
    programmaticScrollRef.current = true;
    el.scrollTop = el.scrollHeight;
    setHasOverflow(el.scrollHeight > el.clientHeight + 8);
    window.requestAnimationFrame(() => {
      programmaticScrollRef.current = false;
    });
  };

  const loadSeqRef = useRef(0);
  const loadLogs = async () => {
    const seq = ++loadSeqRef.current;
    await stopActiveStream();
    if (seq !== loadSeqRef.current) return;
    setFollowing(false);
    setLoading(true);
    setError(null);
    setStreamEnded(false);
    try {
      const fetched = await getApi().fetchPodLogs(
        contextId,
        namespace,
        podName,
        container || null,
        previous,
        timestamps,
        tailLines,
      );
      if (seq !== loadSeqRef.current) return;
      setLines(fetched.slice(-MAX_LOG_RING_LINES));
      setAutoScrollLocked(true);
    } catch (err) {
      if (seq !== loadSeqRef.current) return;
      const msg =
        typeof err === 'object' && err && 'message' in err
          ? String((err as { message: unknown }).message)
          : String(err);
      setError(msg);
    } finally {
      if (seq === loadSeqRef.current) {
        setLoading(false);
      }
    }
  };

  // Before the buttons can be used, because a load that starts after Follow would end it
  useLayoutEffect(() => {
    void loadLogs();
    return () => {
      loadSeqRef.current += 1;
      void stopActiveStream();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [contextId, namespace, podName, container, previous, timestamps, tailLines]);

  const toggleFollow = async () => {
    if (following) {
      await stopActiveStream();
      setFollowing(false);
      return;
    }
    // The stream sends the last lines itself, so a load that still runs must not replace them
    const loadSeq = ++loadSeqRef.current;
    setLoading(true);
    await stopActiveStream();
    if (loadSeq !== loadSeqRef.current) return;
    const followSeq = ++followSeqRef.current;
    setError(null);
    setStreamEnded(false);
    setAutoScrollLocked(true);
    setLines([]);
    let endedEarly = false;
    try {
      const sid = await getApi().startLogStream(
        contextId,
        generation,
        namespace,
        podName,
        container || null,
        previous,
        timestamps,
        tailLines,
        (batch) => {
          if (!mountedRef.current || followSeqRef.current !== followSeq) return;
          if (batch.contextId !== contextId || batch.generation !== generation) return;
          if (batch.error) {
            setError(batch.error.message);
            setFollowing(false);
          }
          if (batch.lines.length > 0) {
            setLines((prev) => {
              const merged = prev.concat(batch.lines);
              return merged.length > MAX_LOG_RING_LINES
                ? merged.slice(merged.length - MAX_LOG_RING_LINES)
                : merged;
            });
          }
          if (batch.ended) {
            endedEarly = true;
            setStreamEnded(!batch.error);
            setFollowing(false);
          }
        },
      );
      if (!mountedRef.current || followSeqRef.current !== followSeq) {
        await getApi().stopLogStream(sid).catch(() => {});
        return;
      }
      setLoading(false);
      if (endedEarly) return;
      streamIdRef.current = sid;
      setFollowing(true);
    } catch (err) {
      if (!mountedRef.current || followSeqRef.current !== followSeq) return;
      const msg =
        typeof err === 'object' && err && 'message' in err
          ? String((err as { message: unknown }).message)
          : String(err);
      setError(msg);
      setLoading(false);
      setFollowing(false);
    }
  };

  const parsedLines = useMemo(() => lines.map(parseLogLine), [lines]);

  const levelCounts = useMemo(() => {
    let errorCount = 0;
    let warnCount = 0;
    for (const l of parsedLines) {
      if (l.level === 'error') errorCount += 1;
      else if (l.level === 'warn') warnCount += 1;
    }
    return { errorCount, warnCount };
  }, [parsedLines]);

  const query = search.trim();
  const qLower = query.toLowerCase();

  const filteredLines = useMemo(() => {
    return parsedLines.filter((l) => {
      if (levelFilter === 'error' && l.level !== 'error') return false;
      if (levelFilter === 'warn' && l.level !== 'warn' && l.level !== 'error') return false;
      if (qLower && !l.searchable.includes(qLower)) return false;
      return true;
    });
  }, [parsedLines, qLower, levelFilter]);

  useEffect(() => {
    const el = boxRef.current;
    if (!el) return;
    if (autoScrollLocked) {
      scrollToBottom();
    } else {
      setHasOverflow(el.scrollHeight > el.clientHeight + 8);
    }
  }, [filteredLines, autoScrollLocked, wrap]);

  const handleViewportScroll = () => {
    if (programmaticScrollRef.current) return;
    const el = boxRef.current;
    if (!el) return;
    const overflow = el.scrollHeight > el.clientHeight + 8;
    setHasOverflow(overflow);
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    setAutoScrollLocked(!overflow || distanceFromBottom < 36);
  };

  const jumpToLatest = () => {
    setAutoScrollLocked(true);
    scrollToBottom();
  };

  const copyLogs = () => {
    const text = filteredLines.map((l) => l.rawText).join('\n');
    void navigator.clipboard?.writeText(text);
  };

  const downloadLogs = () => {
    const blob = new Blob([filteredLines.map((l) => l.rawText).join('\n')], { type: 'text/plain;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${podName}-${container || 'logs'}.log`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const warnPlusCount = levelCounts.warnCount + levelCounts.errorCount;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 8, height: '100%', minHeight: 240 }}>
      {/* Row 1: Stream & Display Controls (strictly single-row) */}
      <div className="log-toolbar-row">
        {containers.length > 0 && (
          <select
            className="select"
            aria-label="Container"
            style={{ flex: '1 1 110px', minWidth: 92 }}
            value={container}
            onChange={(e) => setContainer(e.target.value)}
          >
            {containers.map((c) => (
              <option key={c.name} value={c.name}>
                {c.name} ({c.state})
              </option>
            ))}
          </select>
        )}
        <select
          className="select"
          aria-label="Tail lines"
          style={{ width: 80, flexShrink: 0, padding: '4px 6px' }}
          value={tailLines}
          onChange={(e) => setTailLines(Number(e.target.value))}
        >
          <option value={100}>Tail 100</option>
          <option value={200}>Tail 200</option>
          <option value={500}>Tail 500</option>
          <option value={1000}>Tail 1000</option>
        </select>
        <button
          type="button"
          className={following ? 'btn btn-primary' : 'btn'}
          style={{ padding: '4px 8px', flexShrink: 0 }}
          onClick={() => void toggleFollow()}
        >
          {following ? (
            <>
              <span className="live-pulse-dot" aria-hidden="true" />
              <Pause size={13} aria-hidden="true" />
              Pause
            </>
          ) : (
            <>
              <Play size={13} aria-hidden="true" />
              Follow
            </>
          )}
        </button>
        <button
          type="button"
          className="btn log-toolbar-icon-btn"
          aria-label="Reload logs"
          title="Reload logs"
          onClick={() => void loadLogs()}
          disabled={loading}
        >
          <RefreshCw size={13} aria-hidden="true" />
        </button>
        <button
          type="button"
          className={previous ? 'btn btn-toggle-active log-toolbar-icon-btn' : 'btn log-toolbar-icon-btn'}
          aria-pressed={previous}
          aria-label="Previous container logs"
          title="Previous terminated container logs"
          onClick={() => setPrevious((p) => !p)}
        >
          <History size={13} aria-hidden="true" />
        </button>
        <button
          type="button"
          className={timestamps ? 'btn btn-toggle-active log-toolbar-icon-btn' : 'btn log-toolbar-icon-btn'}
          aria-pressed={timestamps}
          aria-label="Toggle log timestamps"
          title="Show timestamps"
          onClick={() => setTimestamps((t) => !t)}
        >
          <Clock size={13} aria-hidden="true" />
        </button>
        <button
          type="button"
          className={showLineNumbers ? 'btn btn-toggle-active log-toolbar-icon-btn' : 'btn log-toolbar-icon-btn'}
          aria-pressed={showLineNumbers}
          aria-label="Toggle log line numbers"
          title="Toggle line numbers"
          onClick={() => setShowLineNumbers((v) => !v)}
        >
          <Hash size={13} aria-hidden="true" />
        </button>
        <button
          type="button"
          className={wrap ? 'btn btn-toggle-active log-toolbar-icon-btn' : 'btn log-toolbar-icon-btn'}
          aria-pressed={wrap}
          aria-label={wrap ? 'Disable line wrapping' : 'Enable line wrapping'}
          title="Toggle line wrapping"
          onClick={() => setWrap((w) => !w)}
        >
          <WrapText size={13} aria-hidden="true" />
        </button>
        <button
          type="button"
          className="btn log-toolbar-icon-btn"
          onClick={copyLogs}
          aria-label="Copy logs"
          title="Copy visible logs"
        >
          <Copy size={13} aria-hidden="true" />
        </button>
        <button
          type="button"
          className="btn log-toolbar-icon-btn"
          onClick={downloadLogs}
          aria-label="Download logs"
          title="Save visible logs to file"
        >
          <Download size={13} aria-hidden="true" />
        </button>
      </div>

      {/* Row 2: Search + Severity Filter + Count */}
      <div className="log-toolbar-row">
        <input
          ref={searchInputRef}
          type="search"
          className="input"
          style={{ flex: '1 1 130px', minWidth: 110 }}
          aria-label="Filter log lines"
          placeholder={`Search logs (${shortcut('Ctrl+F')})...`}
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        <div className="segmented-group" role="group" aria-label="Log severity filter">
          <button
            type="button"
            className="segmented-btn"
            aria-pressed={levelFilter === 'all'}
            aria-label={`All, ${parsedLines.length}`}
            onClick={() => setLevelFilter('all')}
          >
            <span>All</span>
            <span className="seg-count" aria-hidden="true">
              {parsedLines.length}
            </span>
          </button>
          <button
            type="button"
            className="segmented-btn"
            aria-pressed={levelFilter === 'error'}
            aria-label={`Errors, ${levelCounts.errorCount}`}
            onClick={() => setLevelFilter('error')}
          >
            {levelCounts.errorCount > 0 && levelFilter !== 'error' && (
              <span className="stat-dot danger" aria-hidden="true" />
            )}
            <span>Errors</span>
            <span className="seg-count" aria-hidden="true">
              {levelCounts.errorCount}
            </span>
          </button>
          <button
            type="button"
            className="segmented-btn"
            aria-pressed={levelFilter === 'warn'}
            aria-label={`Warn+, ${warnPlusCount}`}
            onClick={() => setLevelFilter('warn')}
          >
            {warnPlusCount > 0 && levelFilter !== 'warn' && (
              <span className="stat-dot warning" aria-hidden="true" />
            )}
            <span>Warn+</span>
            <span className="seg-count" aria-hidden="true">
              {warnPlusCount}
            </span>
          </button>
        </div>
        <span
          className="status-pill stale tabular"
          title={`Retains up to ${MAX_LOG_RING_LINES.toLocaleString()} lines in memory`}
        >
          {filteredLines.length} / {parsedLines.length}
        </span>
        {onExplainLogs && (
          <button
            type="button"
            className="btn btn-ai"
            style={{ padding: '4px 9px', flexShrink: 0 }}
            disabled={filteredLines.length === 0}
            title="Analyze currently loaded/filtered log lines with AI (does not auto-stream)"
            onClick={() =>
              onExplainLogs({
                container: container || null,
                previous,
                lines: filteredLines.map((l) => ({
                  seq: l.seq,
                  timestamp: l.tsDisplay,
                  text: l.rawText,
                })),
              })
            }
          >
            <BrainCircuit size={13} aria-hidden="true" />
            Explain
          </button>
        )}
      </div>

      {error && (
        <div className="state-banner danger" role="alert">
          <span>{error}</span>
          <button type="button" className="btn" onClick={() => void loadLogs()}>
            Retry
          </button>
        </div>
      )}

      {streamEnded && (
        <div className="state-banner stale" role="status">
          <span>Log stream ended. Retained {parsedLines.length} lines in memory (not written to disk).</span>
        </div>
      )}

      <div className="log-viewport-wrap">
        <div className="log-viewport-frame">
          <div
            ref={boxRef}
            className={`code-box log-viewport${wrap ? ' wrap' : ''}`}
            style={{ fontSize: '12.5px', lineHeight: 1.5 }}
            onScroll={handleViewportScroll}
          >
            {loading && parsedLines.length === 0
              ? 'Loading container logs from Kubernetes API...'
              : filteredLines.length === 0
                ? following && parsedLines.length === 0
                  ? 'Waiting for the next log line...'
                  : 'No log lines match the current query.'
                : filteredLines.map((l) => {
                    const levelClass =
                      l.level === 'error'
                        ? 'log-lvl-err'
                        : l.level === 'warn'
                          ? 'log-lvl-warn'
                          : l.level === 'info'
                            ? 'log-lvl-info'
                            : '';
                    const isCited = highlightSeq !== null && l.seq === highlightSeq;
                    return (
                      <div
                        key={l.seq}
                        ref={isCited ? highlightedLineRef : undefined}
                        className={`log-line${isCited ? ' ai-citation-highlight' : ''}`}
                      >
                        {showLineNumbers && (
                          <span className="log-lineno" aria-hidden="true">
                            {l.seq}
                          </span>
                        )}
                        {l.tsDisplay && (
                          <span className="log-ts">{highlightMatches(l.tsDisplay, query)}</span>
                        )}
                        <span className={`log-text ${levelClass}`}>
                          {highlightMatches(l.body, query)}
                        </span>
                      </div>
                    );
                  })}
          </div>
        </div>
        {!autoScrollLocked && hasOverflow && (
          <button
            type="button"
            className="btn btn-primary log-jump-btn"
            onClick={jumpToLatest}
          >
            <ArrowDown size={13} aria-hidden="true" />
            Jump to latest
          </button>
        )}
      </div>
    </div>
  );
}
