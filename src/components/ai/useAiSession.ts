import { useCallback, useEffect, useRef, useState } from 'react';
import { getApi } from '@/api/client';
import type {
  AiAnalysisStructuredResult,
  AiAnswerEnd,
  AiStreamEnvelope,
  AiTokenUsage,
  ContextId,
  ErrorDetail,
  Generation,
  PrepareAiPromptRequest,
  PreparedPromptManifest,
  RequestState,
} from '@/types/ipc';

export interface AiSessionState {
  preparing: boolean;
  /** What the answer would need but could not be read. */
  gaps: string[];
  manifest: PreparedPromptManifest | null;
  manifestConsumed: boolean;
  streaming: boolean;
  streamText: string;
  result: AiAnalysisStructuredResult | null;
  errorState: RequestState | null;
  errorDetail: ErrorDetail | null;
  usage: AiTokenUsage | null;
  durationMs: number | null;
  /** Null while there is no answer. */
  answerEnd: AiAnswerEnd | null;
  startedGeneration: Generation | null;
}

const INITIAL_STATE: AiSessionState = {
  preparing: false,
  gaps: [],
  manifest: null,
  manifestConsumed: false,
  streaming: false,
  streamText: '',
  result: null,
  errorState: null,
  errorDetail: null,
  usage: null,
  durationMs: null,
  answerEnd: null,
  startedGeneration: null,
};

export function useAiSession(contextId: ContextId | null, generation: Generation) {
  const [state, setState] = useState<AiSessionState>(INITIAL_STATE);
  const streamIdRef = useRef<string | null>(null);
  const lastRequestRef = useRef<PrepareAiPromptRequest | null>(null);
  const activeContextRef = useRef<ContextId | null>(contextId);
  const activeGenRef = useRef<Generation>(generation);
  const runSeqRef = useRef(0);

  activeContextRef.current = contextId;
  activeGenRef.current = generation;

  const stopStream = useCallback(async () => {
    const sid = streamIdRef.current;
    streamIdRef.current = null;
    if (sid) {
      await getApi().cancelAiAnalysis(sid).catch(() => {});
    }
    setState((prev) => (prev.streaming ? { ...prev, streaming: false } : prev));
  }, []);

  // Cancel stream and clear volatile AI state on context switch or unmount
  const prevCtxRef = useRef<ContextId | null>(contextId);
  useEffect(() => {
    if (prevCtxRef.current !== contextId) {
      prevCtxRef.current = contextId;
      runSeqRef.current += 1;
      void stopStream();
      lastRequestRef.current = null;
      setState(INITIAL_STATE);
    }
  }, [contextId, stopStream]);

  useEffect(() => {
    return () => {
      runSeqRef.current += 1;
      const sid = streamIdRef.current;
      streamIdRef.current = null;
      if (sid) {
        void getApi().cancelAiAnalysis(sid).catch(() => {});
      }
    };
  }, []);

  const sendManifest = useCallback(async (manifest: PreparedPromptManifest) => {
    const seq = ++runSeqRef.current;
    await stopStream();
    if (seq !== runSeqRef.current) return;
    setState((prev) => ({
      ...prev,
      manifest,
      manifestConsumed: true,
      preparing: false,
      streaming: true,
      streamText: '',
      result: null,
      errorState: null,
      errorDetail: null,
      usage: null,
      durationMs: null,
      answerEnd: null,
      startedGeneration: manifest.generation,
    }));

    try {
      const sid = await getApi().sendAiPrompt(manifest.manifestId, (env: AiStreamEnvelope) => {
        // Strict (contextId, generation) drop guard so stale chunks NEVER bleed across contexts
        if (
          seq !== runSeqRef.current ||
          env.contextId !== activeContextRef.current ||
          env.generation !== manifest.generation
        ) {
          return;
        }
        const p = env.payload;
        if (p.type === 'started') {
          setState((prev) => ({ ...prev, streaming: true }));
        } else if (p.type === 'delta') {
          setState((prev) => ({
            ...prev,
            streamText: prev.streamText + p.text,
          }));
        } else if (p.type === 'completed') {
          streamIdRef.current = null;
          setState((prev) => ({
            ...prev,
            streaming: false,
            result: p.result,
            usage: p.usage ?? null,
            durationMs: p.durationMs,
            answerEnd: p.end,
          }));
        } else if (p.type === 'cancelled') {
          streamIdRef.current = null;
          setState((prev) => ({
            ...prev,
            streaming: false,
            streamText: prev.streamText || p.partialText,
          }));
        } else if (p.type === 'error') {
          streamIdRef.current = null;
          setState((prev) => ({
            ...prev,
            streaming: false,
            errorState: p.state,
            errorDetail: p.error,
            streamText: prev.streamText || p.partialText,
          }));
        }
      });

      if (seq !== runSeqRef.current) {
        await getApi().cancelAiAnalysis(sid).catch(() => {});
        return;
      }
      streamIdRef.current = sid;
    } catch (err) {
      if (seq !== runSeqRef.current) return;
      const detail: ErrorDetail =
        typeof err === 'object' && err && 'code' in err && 'message' in err
          ? (err as ErrorDetail)
          : {
              code: 'AI_SEND_ERROR',
              message: String(err),
              httpStatus: null,
              retryable: true,
              nextStep: 'Retry preparing and sending the prompt.',
              correlationId: 'local',
            };
      setState((prev) => ({
        ...prev,
        streaming: false,
        errorState: 'error',
        errorDetail: detail,
      }));
    }
  }, [stopStream]);

  const prepare = useCallback(
    async (
      request:
        | PrepareAiPromptRequest
        | (() => Promise<{ request: PrepareAiPromptRequest; gaps: string[] }>),
      autoSendIfAllow = true,
    ) => {
      const seq = ++runSeqRef.current;
      const isNew = typeof request === 'function';
      lastRequestRef.current = isNew ? null : request;
      await stopStream();
      if (seq !== runSeqRef.current) return null;
      setState((prev) => ({
        ...prev,
        preparing: true,
        // The manifest of an earlier question must not be sent in place of this one
        ...(isNew ? { manifest: null, gaps: [] } : {}),
        result: null,
        streamText: '',
        errorState: null,
        errorDetail: null,
        usage: null,
        durationMs: null,
        answerEnd: null,
      }));

      try {
        let req = request;
        if (typeof req === 'function') {
          const { request: built, gaps } = await req();
          if (seq !== runSeqRef.current) return null;
          setState((prev) => ({ ...prev, gaps }));
          req = built;
          lastRequestRef.current = built;
        }
        const manifest = await getApi().prepareAiPrompt(req);
        if (seq !== runSeqRef.current) return null;
        setState((prev) => ({
          ...prev,
          preparing: false,
          manifest,
          manifestConsumed: false,
        }));
        if (autoSendIfAllow && manifest.egressPolicy === 'allow') {
          await sendManifest(manifest);
        }
        return manifest;
      } catch (err) {
        if (seq !== runSeqRef.current) return null;
        const detail: ErrorDetail =
          typeof err === 'object' && err && 'code' in err && 'message' in err
            ? (err as ErrorDetail)
            : {
                code: 'AI_PREPARE_ERROR',
                message: String(err),
                httpStatus: null,
                retryable: true,
                nextStep: 'Check AI Assistant settings and retry.',
                correlationId: 'local',
              };
        setState((prev) => ({
          ...prev,
          preparing: false,
          errorState: detail.httpStatus === 403 ? 'unauthorized' : 'error',
          errorDetail: detail,
        }));
        return null;
      }
    },
    [sendManifest, stopStream],
  );

  const toggleAttachment = useCallback(
    async (attachmentId: string, enabled: boolean) => {
      const prevReq = lastRequestRef.current;
      if (!prevReq) return;
      const disabled = new Set(prevReq.disabledAttachmentIds ?? []);
      if (enabled) disabled.delete(attachmentId);
      else disabled.add(attachmentId);
      await prepare(
        {
          ...prevReq,
          generation: activeGenRef.current,
          disabledAttachmentIds: Array.from(disabled),
        },
        false,
      );
    },
    [prepare],
  );

  const toggleScrubPii = useCallback(
    async (enabled: boolean) => {
      const prevReq = lastRequestRef.current;
      if (!prevReq) return;
      await prepare(
        {
          ...prevReq,
          generation: activeGenRef.current,
          scrubNetworkAndPii: enabled,
        },
        false,
      );
    },
    [prepare],
  );

  const regenerate = useCallback(async () => {
    const prevReq = lastRequestRef.current;
    if (!prevReq) return;
    await prepare({ ...prevReq, generation: activeGenRef.current });
  }, [prepare]);

  const clear = useCallback(async () => {
    runSeqRef.current += 1;
    lastRequestRef.current = null;
    setState(INITIAL_STATE);
    await stopStream();
  }, [stopStream]);

  const lastRequest = useCallback(() => lastRequestRef.current, []);

  return {
    state,
    lastRequest,
    prepare,
    sendManifest,
    stopStream,
    toggleAttachment,
    toggleScrubPii,
    regenerate,
    clear,
  };
}
