import { useCallback, useEffect, useRef, useState } from 'react';
import { getApi } from '@/api/client';
import type {
  AiAnalysisStructuredResult,
  AiAnswerEnd,
  AiConversationTurn,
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
  /** The question of the current request and answer, without what the app adds to it. */
  question: string | null;
  /** Earlier questions and answers that the current question follows up on, oldest first. */
  turns: AiConversationTurn[];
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
  question: null,
  turns: [],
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

/** `same` repeats or changes the current request. `followUp` continues the conversation. */
type PrepareMode = 'new' | 'followUp' | 'same';

interface BuiltRequest {
  request: PrepareAiPromptRequest;
  gaps: string[];
  question: string;
}

/** The suggested questions become buttons when the answer is complete. */
export function withoutSuggestedQuestions(answer: string): string {
  return answer.replace(/(^|\n)(#{1,6} *|\*\*)ask next[:* ]*(\n[\s\S]*)?$/i, '');
}

/** The conversation with the current answer, if there is one. */
function withCurrentAnswer({ turns, question, result, streamText }: AiSessionState): AiConversationTurn[] {
  const answer = result?.rawMarkdown || withoutSuggestedQuestions(streamText);
  return question && answer.trim() ? [...turns, { question, answer }] : turns;
}

export function useAiSession(contextId: ContextId | null, generation: Generation) {
  const [state, setState] = useState<AiSessionState>(INITIAL_STATE);
  const streamIdRef = useRef<string | null>(null);
  const lastRequestRef = useRef<PrepareAiPromptRequest | null>(null);
  const activeContextRef = useRef<ContextId | null>(contextId);
  const activeGenRef = useRef<Generation>(generation);
  const runSeqRef = useRef(0);
  const stateRef = useRef(state);
  stateRef.current = state;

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
      request: PrepareAiPromptRequest | (() => Promise<BuiltRequest>),
      { mode = 'new', autoSend = true }: { mode?: PrepareMode; autoSend?: boolean } = {},
    ) => {
      const seq = ++runSeqRef.current;
      const before = stateRef.current;
      const previous = lastRequestRef.current;
      const turns = mode === 'new' ? [] : mode === 'followUp' ? withCurrentAnswer(before) : before.turns;
      lastRequestRef.current = mode === 'same' && typeof request !== 'function' ? request : null;
      await stopStream();
      if (seq !== runSeqRef.current) return null;
      setState((prev) => ({
        ...prev,
        preparing: true,
        turns,
        // The manifest of an earlier question must not be sent in place of this one
        ...(mode === 'same' ? {} : { manifest: null, gaps: [], question: null }),
        result: null,
        streamText: '',
        errorState: null,
        errorDetail: null,
        usage: null,
        durationMs: null,
        answerEnd: null,
      }));

      try {
        let req: PrepareAiPromptRequest;
        if (mode === 'same' && typeof request !== 'function') {
          req = request;
        } else {
          const built =
            typeof request === 'function' ? await request() : { request, gaps: [], question: request.userPrompt };
          if (seq !== runSeqRef.current) return null;
          setState((prev) => ({ ...prev, gaps: built.gaps, question: built.question }));
          req = built.request;
          if (turns.length > 0) {
            req = {
              ...req,
              // The user's choice to hide names and addresses holds for the whole conversation
              scrubNetworkAndPii: req.scrubNetworkAndPii ?? previous?.scrubNetworkAndPii,
              attachments: [...req.attachments.filter((a) => a.kind !== 'conversation'), { kind: 'conversation', turns }],
            };
          }
          lastRequestRef.current = req;
        }
        const manifest = await getApi().prepareAiPrompt(req);
        if (seq !== runSeqRef.current) return null;
        setState((prev) => ({
          ...prev,
          preparing: false,
          manifest,
          manifestConsumed: false,
        }));
        if (autoSend && manifest.egressPolicy === 'allow') {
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
        { mode: 'same', autoSend: false },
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
        { mode: 'same', autoSend: false },
      );
    },
    [prepare],
  );

  const regenerate = useCallback(async () => {
    const prevReq = lastRequestRef.current;
    if (!prevReq) return;
    await prepare({ ...prevReq, generation: activeGenRef.current }, { mode: 'same' });
  }, [prepare]);

  /** Asks another question about the same evidence. */
  const followUp = useCallback(
    async (question: string) => {
      const base = lastRequestRef.current;
      if (!base) return;
      await prepare(
        { ...base, generation: activeGenRef.current, taskKind: 'askQuestion', userPrompt: question },
        { mode: 'followUp' },
      );
    },
    [prepare],
  );

  /** Drops the question that is being prepared, and keeps the conversation. */
  const cancelQuestion = useCallback(async () => {
    runSeqRef.current += 1;
    lastRequestRef.current = null;
    setState((prev) => ({ ...INITIAL_STATE, turns: prev.turns }));
    await stopStream();
  }, [stopStream]);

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
    followUp,
    cancelQuestion,
    clear,
  };
}
