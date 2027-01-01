import { useEffect, useRef, useState } from 'react';
import { Check, Copy, Lock, Network, Play, Square, Terminal } from 'lucide-react';
import { getApi } from '@/api/client';
import type { ContainerSummary, ContextId, PortForwardInfo } from '@/types/ipc';

interface TerminalPaneProps {
  contextId: ContextId;
  namespace: string;
  podName: string;
  containers: ContainerSummary[];
  writeModeActive: boolean;
  isOffline?: boolean;
  prefillCommand?: { command: string; container?: string | null; seq: number } | null;
}

/** Splits a command line into argv tokens while preserving single- and double-quoted segments. */
function parseShellArgs(input: string): string[] {
  const args: string[] = [];
  let current = '';
  let quote: '"' | "'" | null = null;
  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i]!;
    if (quote) {
      if (ch === quote) {
        quote = null;
      } else if (ch === '\\' && quote === '"' && i + 1 < input.length) {
        current += input[i + 1]!;
        i += 1;
      } else {
        current += ch;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (/\s/.test(ch)) {
      if (current.length > 0) {
        args.push(current);
        current = '';
      }
    } else {
      current += ch;
    }
  }
  if (current.length > 0) {
    args.push(current);
  }
  return args;
}

export function TerminalPane({
  contextId,
  namespace,
  podName,
  containers,
  writeModeActive,
  isOffline = false,
  prefillCommand = null,
}: TerminalPaneProps) {
  const [container, setContainer] = useState(containers[0]?.name ?? '');
  const [commandText, setCommandText] = useState('id');
  const [confirmedExec, setConfirmedExec] = useState(false);
  const [aiPrefilledNotice, setAiPrefilledNotice] = useState(false);
  const [running, setRunning] = useState(false);
  const [transcript, setTranscript] = useState('');
  const [execError, setExecError] = useState<string | null>(null);
  const handledPrefillSeqRef = useRef(0);

  const [remotePort, setRemotePort] = useState(8080);
  const [localPort, setLocalPort] = useState(0);
  const [forwards, setForwards] = useState<PortForwardInfo[]>([]);
  const [pfError, setPfError] = useState<string | null>(null);
  const [copiedPfId, setCopiedPfId] = useState<string | null>(null);

  const execSeqRef = useRef(0);
  const pfSeqRef = useRef(0);

  const refreshForwards = async () => {
    const seq = ++pfSeqRef.current;
    try {
      const list = await getApi().listPortForwards();
      if (seq !== pfSeqRef.current) return;
      setForwards(
        list.filter((f) => f.contextId === contextId && f.namespace === namespace && f.podName === podName),
      );
    } catch {
      if (seq === pfSeqRef.current) setForwards([]);
    }
  };

  useEffect(() => {
    execSeqRef.current += 1;
    setContainer(containers[0]?.name ?? '');
    setConfirmedExec(false);
    setAiPrefilledNotice(false);
    setTranscript('');
    setExecError(null);
    setRunning(false);
    void refreshForwards();
    return () => {
      execSeqRef.current += 1;
      pfSeqRef.current += 1;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [contextId, namespace, podName]);

  useEffect(() => {
    if (prefillCommand && prefillCommand.seq > handledPrefillSeqRef.current) {
      handledPrefillSeqRef.current = prefillCommand.seq;
      setCommandText(prefillCommand.command);
      if (prefillCommand.container) {
        setContainer(prefillCommand.container);
      }
      setConfirmedExec(false);
      setAiPrefilledNotice(true);
    }
  }, [prefillCommand]);

  useEffect(() => {
    if (!writeModeActive || isOffline) {
      setConfirmedExec(false);
    }
  }, [writeModeActive, isOffline]);

  const runExec = async () => {
    if (!writeModeActive || isOffline) return;
    const argv = parseShellArgs(commandText.trim());
    if (argv.length === 0) return;
    const seq = ++execSeqRef.current;
    setRunning(true);
    setExecError(null);
    try {
      const out = await getApi().execPodCommand(
        contextId,
        namespace,
        podName,
        container || null,
        argv,
      );
      if (seq !== execSeqRef.current) return;
      setTranscript((prev) => `${prev}$ ${commandText.trim()}\n${out}\n`);
    } catch (err) {
      if (seq !== execSeqRef.current) return;
      const msg =
        typeof err === 'object' && err && 'message' in err
          ? String((err as { message: unknown }).message)
          : String(err);
      setExecError(msg);
    } finally {
      if (seq === execSeqRef.current) {
        setRunning(false);
      }
    }
  };

  const handleStartForward = async () => {
    if (isOffline) return;
    setPfError(null);
    if (!Number.isInteger(remotePort) || remotePort < 1 || remotePort > 65535) {
      setPfError('Pod port must be a whole number between 1 and 65535.');
      return;
    }
    if (!Number.isInteger(localPort) || localPort < 0 || localPort > 65535) {
      setPfError('Local port must be 0 (auto) or a whole number between 1 and 65535.');
      return;
    }
    try {
      await getApi().startPortForward(contextId, namespace, podName, remotePort, localPort);
      await refreshForwards();
    } catch (err) {
      const msg =
        typeof err === 'object' && err && 'message' in err
          ? String((err as { message: unknown }).message)
          : String(err);
      setPfError(msg);
    }
  };

  const handleStopForward = async (id: string) => {
    await getApi().stopPortForward(id);
    await refreshForwards();
  };

  const targetSummary = `${contextId} / ${namespace} / ${podName}${container ? ` (${container})` : ''}`;
  const canRunExec = writeModeActive && !isOffline && confirmedExec && !running && commandText.trim().length > 0;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
      <section className="card" style={{ padding: 12 }}>
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, marginBottom: 8 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <Terminal size={15} aria-hidden="true" />
            <strong style={{ fontSize: '0.86rem' }}>Pod Exec (native API WebSocket)</strong>
          </div>
          {!writeModeActive && (
            <span className="status-pill info">
              <Lock size={12} aria-hidden="true" />
              Requires Write Mode
            </span>
          )}
        </div>

        {isOffline ? (
          <div className="state-banner danger" style={{ marginBottom: 8 }}>
            <span>Cluster is offline. Reconnect before running Pod Exec.</span>
          </div>
        ) : !writeModeActive ? (
          <div className="state-banner info" style={{ marginBottom: 8 }}>
            <span>
              <strong>Blocked in Read-Only mode.</strong> Pod Exec runs arbitrary commands inside the container and can
              modify container state. Enable <strong>Write Mode</strong> in the top bar for{' '}
              <code className="mono">{contextId}</code> to run exec commands.
            </span>
          </div>
        ) : (
          <div className="state-banner warning" style={{ marginBottom: 8 }}>
            <span>
              Target: <strong className="mono">{targetSummary}</strong>. Every command is recorded in Session Activity.
            </span>
          </div>
        )}

        {aiPrefilledNotice && (
          <div className="state-banner warning" style={{ marginBottom: 8, fontSize: '0.78rem' }}>
            <span>
              <strong>AI-suggested command loaded (not executed).</strong> Review every argument carefully and
              explicitly check confirmation before running.
            </span>
          </div>
        )}

        <div className="toolbar-row" style={{ marginBottom: 8 }}>
          {containers.length > 0 && (
            <select
              className="select"
              aria-label="Exec container"
              disabled={!writeModeActive || isOffline}
              value={container}
              onChange={(e) => {
                setContainer(e.target.value);
                setConfirmedExec(false);
              }}
            >
              {containers.map((c) => (
                <option key={c.name} value={c.name}>
                  {c.name}
                </option>
              ))}
            </select>
          )}
          <label
            style={{
              display: 'inline-flex',
              alignItems: 'center',
              gap: 6,
              fontSize: '0.8rem',
              opacity: writeModeActive && !isOffline ? 1 : 0.6,
            }}
          >
            <input
              type="checkbox"
              disabled={!writeModeActive || isOffline}
              checked={confirmedExec}
              onChange={(e) => setConfirmedExec(e.target.checked)}
            />
            Confirm running <code className="mono">{commandText.trim() || '(empty)'}</code> in {namespace}/{podName}
          </label>
        </div>

        <div className="toolbar-row">
          <input
            type="text"
            className="input mono"
            style={{ flex: 1 }}
            aria-label="Command to execute in container"
            disabled={!writeModeActive || isOffline}
            value={commandText}
            onChange={(e) => {
              setCommandText(e.target.value);
              setConfirmedExec(false);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && canRunExec) {
                void runExec();
              }
            }}
            placeholder='e.g. id, env, sh -c "ls -la /app"'
          />
          <button
            type="button"
            className="btn btn-primary"
            disabled={!canRunExec}
            title={
              isOffline
                ? 'Cluster is offline'
                : !writeModeActive
                  ? 'Enable Write Mode to run Pod Exec'
                  : undefined
            }
            onClick={() => void runExec()}
          >
            <Play size={14} aria-hidden="true" />
            {running ? 'Running...' : 'Run'}
          </button>
        </div>

        {execError && (
          <div className="state-banner danger" role="alert" style={{ marginTop: 8 }}>
            <span>{execError}</span>
          </div>
        )}

        <pre className="code-box wrap" style={{ marginTop: 8, minHeight: 100, maxHeight: 220 }}>
          {transcript || 'Exec output stays strictly in volatile memory and is never persisted to disk.'}
        </pre>
      </section>

      <section className="card" style={{ padding: 12 }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8, marginBottom: 6 }}>
          <Network size={15} aria-hidden="true" />
          <strong style={{ fontSize: '0.86rem' }}>Port-Forward (loopback 127.0.0.1 only)</strong>
        </div>
        <p style={{ margin: '0 0 8px', fontSize: '0.76rem', color: 'var(--wackops-ink-muted)' }}>
          Binds strictly to <code className="mono">127.0.0.1</code> for{' '}
          <code className="mono">
            {contextId}/{namespace}/{podName}
          </code>
          . Automatically closed when you click Stop, switch contexts, or exit Ìṣàkóso.
        </p>

        <div
          style={{
            display: 'grid',
            gridTemplateColumns: 'minmax(90px, 1fr) minmax(110px, 1fr) auto',
            gap: 8,
            alignItems: 'end',
          }}
        >
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: '0.76rem', color: 'var(--wackops-ink-muted)' }}>
            <span>Pod port</span>
            <input
              type="number"
              className="input tabular"
              disabled={isOffline}
              value={remotePort}
              min={1}
              max={65535}
              onChange={(e) => setRemotePort(Number(e.target.value))}
            />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: '0.76rem', color: 'var(--wackops-ink-muted)' }}>
            <span>Local port (0 = auto)</span>
            <input
              type="number"
              className="input tabular"
              disabled={isOffline}
              value={localPort}
              min={0}
              max={65535}
              onChange={(e) => setLocalPort(Number(e.target.value))}
            />
          </label>
          <button
            type="button"
            className="btn"
            disabled={isOffline}
            title={isOffline ? 'Cluster is offline' : undefined}
            onClick={() => void handleStartForward()}
          >
            Start forward
          </button>
        </div>

        {pfError && (
          <div className="state-banner danger" role="alert" style={{ marginTop: 8 }}>
            <span>{pfError}</span>
          </div>
        )}

        {forwards.length > 0 && (
          <div style={{ marginTop: 10, display: 'flex', flexDirection: 'column', gap: 6 }}>
            {forwards.map((pf) => (
              <div
                key={pf.id}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 8,
                  padding: '6px 10px',
                  borderRadius: 6,
                  background: 'var(--wackops-bg-sunken)',
                  fontSize: '0.79rem',
                }}
              >
                <span className="mono" style={{ display: 'inline-flex', alignItems: 'center', gap: 7, minWidth: 0 }}>
                  <span className="stat-dot healthy" aria-hidden="true" />
                  <span style={{ overflow: 'hidden', textOverflow: 'ellipsis' }}>
                    {pf.bindAddress} -&gt; {pf.podName}:{pf.remotePort}
                  </span>
                </span>
                <div style={{ display: 'inline-flex', alignItems: 'center', gap: 4, flexShrink: 0 }}>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    style={{ padding: '3px 7px', minHeight: 26, fontSize: '0.76rem' }}
                    aria-label={`Copy ${pf.bindAddress}`}
                    title={`Copy ${pf.bindAddress}`}
                    onClick={() => {
                      void navigator.clipboard?.writeText(pf.bindAddress);
                      setCopiedPfId(pf.id);
                      window.setTimeout(() => setCopiedPfId((id) => (id === pf.id ? null : id)), 1500);
                    }}
                  >
                    {copiedPfId === pf.id ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    style={{ padding: '3px 7px', minHeight: 26, fontSize: '0.76rem' }}
                    onClick={() => void handleStopForward(pf.id)}
                  >
                    <Square size={12} aria-hidden="true" />
                    Stop
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
