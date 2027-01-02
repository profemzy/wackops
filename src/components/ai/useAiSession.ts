import { useCallback, useEffect, useRef, useState } from 'react';
import { getApi } from '@/api/client';
import type { AskedQuestion } from './evidence';
import type {
  AiAnalysisStructuredResult,
  AiAnswerEnd,
  AiAttachmentSpec,
  AiConversationTurn,
  AiStreamEnvelope,
  AiTokenUsage,
  ContextId,
  ErrorDetail,
  Generation,
  HiddenName,
  PrepareAiPromptRequest,
  PreparedPromptManifest,
  RequestState,
} from '@/types/ipc';

export interface AiSessionState {
  /** The question of the current request and answer, without what the app adds to it. */
  question: string | null;
  /**
   * Earlier questions and answers that the current question follows up on, oldest first. They are as
   * the AI knows them, with placeholders, because they go back to it.
   */
  turns: AiConversationTurn[];
  /** What a follow-up continues if the current question has no answer. */
  kept: AiConversationTurn[];
  /** How the evidence for the question was chosen, if it is about a resource. */
  asked: AskedQuestion | null;
  preparing: boolean;
  /** What the answer would need but could not be read. */
  gaps: string[];
  manifest: PreparedPromptManifest | null;
  manifestConsumed: boolean;
  streaming: boolean;
  /** The answer ended early, because something stopped it. */
  stopped: boolean;
  streamText: string;
  result: AiAnalysisStructuredResult | null;
  errorState: RequestState | null;
  errorDetail: ErrorDetail | null;
  usage: AiTokenUsage | null;
  durationMs: number | null;
  /** Null while there is no answer. */
  answerEnd: AiAnswerEnd | null;
}

const INITIAL_STATE: AiSessionState = {
  question: null,
  turns: [],
  kept: [],
  asked: null,
  preparing: false,
  gaps: [],
  manifest: null,
  manifestConsumed: false,
  streaming: false,
  stopped: false,
  streamText: '',
  result: null,
  errorState: null,
  errorDetail: null,
  usage: null,
  durationMs: null,
  answerEnd: null,
};

/** `same` repeats or changes the current request. `followUp` continues the conversation. */
type PrepareMode = 'new' | 'followUp' | 'same';

interface BuiltRequest {
  request: PrepareAiPromptRequest;
  gaps: string[];
  question: string;
  asked?: AskedQuestion;
}

/** Reads what a question needs. `generation` is the current one, also when the user retries later. */
type BuildRequest = (generation: Generation) => Promise<BuiltRequest>;

const ASK_NEXT = /^((#+ *|\*\*)ask next( questions)?( *\([^)]*\))?[:* ]*|ask next( questions)?:)$/i;

/** The suggested questions become buttons when the answer is complete, so they are not shown before. */
export function withoutSuggestedQuestions(answer: string): string {
  let inCode = false;
  const lines = answer.split(/\r?\n/);
  const at = lines.findIndex((line) => {
    const text = line.trim();
    if (text.startsWith('```')) inCode = !inCode;
    return !inCode && ASK_NEXT.test(text);
  });
  return at < 0 ? answer : lines.slice(0, at).join('\n');
}

const answerOf = ({ result, streamText }: AiSessionState) =>
  (result?.rawMarkdown || withoutSuggestedQuestions(streamText)).trim();

const NONE: HiddenName[] = [];

/** What the placeholders of the current question and answer stand for. They keep their meaning in a conversation. */
const hiddenIn = ({ manifest, turns }: AiSessionState) => manifest?.hiddenNames ?? turns.at(-1)?.hiddenNames ?? NONE;

/** The conversation with the current answer, if there is one. */
function conversationOf(state: AiSessionState): AiConversationTurn[] {
  const answer = answerOf(state);
  if (!state.question || !answer) return state.kept;
  const note = state.answerEnd === 'finished' ? '' : '\n\n(This answer is incomplete.)';
  return [...state.turns, { question: state.question, answer: answer + note, hiddenNames: hiddenIn(state) }];
}

/** `subject` is what the questions are about. Another one starts over. */
export function useAiSession(contextId: ContextId | null, generation: Generation, subject = '') {
  const [state, setState] = useState<AiSessionState>(INITIAL_STATE);
  const streamIdRef = useRef<string | null>(null);
  const lastRequestRef = useRef<PrepareAiPromptRequest | null>(null);
  /** A question that is not built yet, so that it can be tried again if that fails. */
  const unbuiltRef = useRef<{ build: BuildRequest; mode: PrepareMode } | null>(null);
  const activeContextRef = useRef<ContextId | null>(contextId);
  const activeGenRef = useRef<Generation>(generation);
  const runSeqRef = useRef(0);
  const stoppedSeqRef = useRef<number | null>(null);
  const stateRef = useRef(state);
  /** The last answer and its request, which come back if the next question is cancelled. */
  const answeredRef = useRef<{ state: AiSessionState; request: PrepareAiPromptRequest } | null>(null);
  /** The user's choice to hide names and addresses holds for the whole conversation. */
  const scrubRef = useRef<boolean | null | undefined>(undefined);
  /** So does a larger limit. */
  const limitRef = useRef<number | null | undefined>(undefined);
  stateRef.current = state;

  activeContextRef.current = contextId;
  activeGenRef.current = generation;

  const stopStream = useCallback(async () => {
    const sid = streamIdRef.current;
    streamIdRef.current = null;
    if (sid) {
      await getApi().cancelAiAnalysis(sid).catch(() => {});
    }
    setState((prev) => (prev.streaming ? { ...prev, streaming: false, stopped: true } : prev));
  }, []);

  /** The user may stop before the engine has given the stream an id. */
  const stop = useCallback(() => {
    stoppedSeqRef.current = runSeqRef.current;
    return stopStream();
  }, [stopStream]);

  const clear = useCallback(async () => {
    runSeqRef.current += 1;
    lastRequestRef.current = null;
    unbuiltRef.current = null;
    answeredRef.current = null;
    scrubRef.current = undefined;
    limitRef.current = undefined;
    setState(INITIAL_STATE);
    await stopStream();
  }, [stopStream]);

  // Cancel stream and clear volatile AI state when the context or subject changes
  const subjectKey = `${contextId}\n${subject}`;
  const prevSubjectRef = useRef(subjectKey);
  useEffect(() => {
    if (prevSubjectRef.current !== subjectKey) {
      prevSubjectRef.current = subjectKey;
      void clear();
    }
  }, [subjectKey, clear]);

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
      stopped: false,
      streamText: '',
      result: null,
      errorState: null,
      errorDetail: null,
      usage: null,
      durationMs: null,
      answerEnd: null,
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
          setState((prev) => ({ ...prev, streaming: !prev.stopped }));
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
            stopped: false,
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
            stopped: true,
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
      if (stoppedSeqRef.current === seq) {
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
      request: PrepareAiPromptRequest | BuildRequest,
      { mode = 'new', autoSend = true }: { mode?: PrepareMode; autoSend?: boolean } = {},
    ) => {
      const seq = ++runSeqRef.current;
      const before = stateRef.current;
      // Without a request, another question has already replaced the one of this answer
      if (answerOf(before) && lastRequestRef.current) {
        answeredRef.current = { state: { ...before, streaming: false, stopped: before.stopped || before.streaming }, request: lastRequestRef.current };
      }
      const kept = mode === 'new' ? [] : conversationOf(before);
      const turns = mode === 'same' ? before.turns : kept;
      if (mode === 'new') {
        scrubRef.current = undefined;
        limitRef.current = undefined;
      }
      lastRequestRef.current = mode === 'same' && typeof request !== 'function' ? request : null;
      unbuiltRef.current = typeof request === 'function' ? { build: request, mode } : null;
      await stopStream();
      if (seq !== runSeqRef.current) return null;
      setState((prev) => ({
        ...prev,
        preparing: true,
        turns,
        kept,
        // The manifest of an earlier question must not be sent in place of this one
        ...(mode === 'same' ? {} : { manifest: null, gaps: [], question: null, asked: null }),
        stopped: false,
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
          const built: BuiltRequest =
            typeof request === 'function'
              ? await request(activeGenRef.current)
              : { request, gaps: [], question: request.userPrompt };
          if (seq !== runSeqRef.current) return null;
          const { gaps, question, asked = null } = built;
          setState((prev) => ({ ...prev, gaps, question, asked }));
          const attachments: AiAttachmentSpec[] = built.request.attachments.filter((a) => a.kind !== 'conversation');
          if (turns.length > 0) {
            attachments.push({ kind: 'conversation', turns });
          }
          req = {
            ...built.request,
            attachments,
            scrubNetworkAndPii: built.request.scrubNetworkAndPii ?? scrubRef.current,
            maxContextTokens: limitRef.current,
          };
          lastRequestRef.current = req;
        }
        scrubRef.current = req.scrubNetworkAndPii;
        limitRef.current = req.maxContextTokens;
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

  const raiseLimit = useCallback(
    async (maxContextTokens: number) => {
      const prevReq = lastRequestRef.current;
      if (!prevReq) return;
      // Below an answer, this asks again. In the review, the user still sends it.
      const { manifest, manifestConsumed } = stateRef.current;
      await prepare(
        { ...prevReq, generation: activeGenRef.current, maxContextTokens },
        { mode: 'same', autoSend: manifestConsumed && manifest?.egressPolicy !== 'ask' },
      );
    },
    [prepare],
  );

  /** Asks the same question with the same evidence. If that could not be read, it is read again. */
  const regenerate = useCallback(async () => {
    const prevReq = lastRequestRef.current;
    const unbuilt = unbuiltRef.current;
    if (!prevReq && unbuilt) await prepare(unbuilt.build, { mode: unbuilt.mode });
    if (!prevReq) return;
    // Whoever reviewed the context before sending does so again, also if the policy changed since
    const autoSend = stateRef.current.manifest?.egressPolicy !== 'ask';
    await prepare({ ...prevReq, generation: activeGenRef.current }, { mode: 'same', autoSend });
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

  /** Drops the question that is being prepared. The answer before it comes back. */
  const cancelQuestion = useCallback(async () => {
    const answered = answeredRef.current;
    if (!answered) return clear();
    runSeqRef.current += 1;
    lastRequestRef.current = answered.request;
    scrubRef.current ||= answered.request.scrubNetworkAndPii;
    limitRef.current = answered.request.maxContextTokens;
    setState({ ...answered.state, preparing: false });
    await stopStream();
  }, [clear, stopStream]);

  const lastRequest = useCallback(() => lastRequestRef.current, []);

  return {
    state,
    names: hiddenIn(state),
    lastRequest,
    prepare,
    sendManifest,
    stopStream: stop,
    toggleAttachment,
    toggleScrubPii,
    raiseLimit,
    regenerate,
    followUp,
    cancelQuestion,
    clear,
  };
}
