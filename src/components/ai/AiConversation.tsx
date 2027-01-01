import { AiMarkdown } from './AiMarkdown';
import type { AiConversationTurn } from '@/types/ipc';

interface AiConversationProps {
  /** Earlier questions and answers, oldest first. */
  turns: AiConversationTurn[];
  onStartOver: () => void;
}

export function AiConversation({ turns, onStartOver }: AiConversationProps) {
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
          <summary>{turn.question}</summary>
          <AiMarkdown markdown={turn.answer} />
        </details>
      ))}
    </section>
  );
}
