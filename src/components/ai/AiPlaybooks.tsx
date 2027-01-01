import { BrainCircuit } from 'lucide-react';
import type { AiPlaybook, PlaybookChoice } from './playbooks';

interface AiPlaybooksProps {
  choice: PlaybookChoice;
  disabled: boolean;
  onAsk: (playbook: AiPlaybook) => void;
}

export function AiPlaybooks({ choice: { suggested, templates }, disabled, onAsk }: AiPlaybooksProps) {
  if (!suggested && templates.length === 0) return null;
  return (
    <div className="ai-playbooks" role="group" aria-label="Ready-made questions">
      {suggested && (
        <button
          type="button"
          className="btn btn-ai ai-playbook-suggested"
          disabled={disabled}
          title={suggested.prompt}
          onClick={() => onAsk(suggested)}
        >
          <BrainCircuit size={14} aria-hidden="true" />
          <span>
            <strong>{suggested.label}</strong>
            {suggested.reason && <span>{suggested.reason}</span>}
          </span>
        </button>
      )}
      {templates.map((t) => (
        <button
          key={t.id}
          type="button"
          className="btn ai-playbook"
          disabled={disabled}
          title={t.prompt}
          onClick={() => onAsk(t)}
        >
          {t.label}
        </button>
      ))}
    </div>
  );
}
