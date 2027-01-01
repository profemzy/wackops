import { useEffect, useRef } from 'react';
import { AiMarkdown } from './AiMarkdown';
import { withRealNames } from './hiddenNames';
import type { AiConversationTurn } from '@/types/ipc';

interface AiConversationProps {
  /** Earlier questions and answers, oldest first. */
  turns: AiConversationTurn[];
  onStartOver: () => void;
}

export function AiConversation({ turns, onStartOver }: AiConversationProps) {
  const lastRef = useRef<HTMLElement>(null);
  const shownRef = useRef(0);
  useEffect(() => {
    // The button that asked the question is gone, so the keyboard continues from here
    if (turns.length > shownRef.current && document.activeElement === document.body) lastRef.current?.focus();
    shownRef.current = turns.length;
  }, [turns.length]);
  if (turns.length === 0) return null;
  return (
    <section className="ai-turns" aria-label="Earlier in this conversation">
      <div className="ai-turns-header">
        <span>Earlier in this conversation</span>
        <button type="button" className="btn btn-quiet" onClick={onStartOver}>
          New conversation
        </button>
      </div>
      {turns.map((turn, i) => (
        <details key={i} className="ai-turn">
          <summary ref={i === turns.length - 1 ? lastRef : undefined}>
            {withRealNames(turn.question, turn.hiddenNames)}
          </summary>
          <AiMarkdown markdown={withRealNames(turn.answer, turn.hiddenNames)} />
        </details>
      ))}
    </section>
  );
}
