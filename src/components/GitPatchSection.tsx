import { useEffect, useRef, useState } from 'react';
import { Check, Copy } from 'lucide-react';
import type { GitPatch } from '@/types/ipc';

const TABS = [
  { id: 'kustomize', label: 'Kustomize' },
  { id: 'jsonPatch', label: 'JSON Patch' },
  { id: 'description', label: 'Pull request text' },
] as const;

/** A change as text to copy to Git. */
export function GitPatchSection({ patch }: { patch: GitPatch }) {
  const [tab, setTab] = useState<(typeof TABS)[number]['id']>('kustomize');
  const [copied, setCopied] = useState<string | null>(null);
  const headingRef = useRef<HTMLHeadingElement>(null);
  const tabRefs = useRef<Record<string, HTMLButtonElement | null>>({});

  useEffect(() => {
    headingRef.current?.focus();
    headingRef.current?.scrollIntoView?.({ block: 'start' });
  }, []);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(patch[tab]);
      setCopied(tab);
    } catch {
      setCopied(null);
    }
  };

  return (
    <section className="git-patch" aria-labelledby="git-patch-title">
      <h2 id="git-patch-title" ref={headingRef} tabIndex={-1}>
        Patch for Git
      </h2>
      {patch.notes.length > 0 && (
        <div className="state-banner warning">
          <ul>
            {patch.notes.map((note) => (
              <li key={note}>{note}</li>
            ))}
          </ul>
        </div>
      )}
      <div className="git-patch-bar">
        <div
          className="tab-list"
          role="tablist"
          aria-label="Formats of the patch"
          onKeyDown={(e) => {
            const step = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
            if (step === 0) return;
            e.preventDefault();
            const at = TABS.findIndex((t) => t.id === tab);
            const next = TABS[(at + step + TABS.length) % TABS.length]!;
            setTab(next.id);
            tabRefs.current[next.id]?.focus();
          }}
        >
          {TABS.map(({ id, label }) => (
            <button
              key={id}
              ref={(el) => {
                tabRefs.current[id] = el;
              }}
              id={`git-patch-tab-${id}`}
              type="button"
              role="tab"
              className="tab-btn"
              aria-selected={tab === id}
              aria-controls="git-patch-text"
              tabIndex={tab === id ? 0 : -1}
              onClick={() => setTab(id)}
            >
              {label}
            </button>
          ))}
        </div>
        <button type="button" className="btn" onClick={() => void copy()}>
          {copied === tab ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
          {copied === tab ? 'Copied' : 'Copy'}
        </button>
      </div>
      <pre
        id="git-patch-text"
        role="tabpanel"
        aria-labelledby={`git-patch-tab-${tab}`}
        tabIndex={0}
        className="code-box wrap"
      >
        {patch[tab]}
      </pre>
    </section>
  );
}
