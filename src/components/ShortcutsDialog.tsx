import { useEffect, useRef } from 'react';
import { X } from 'lucide-react';
import { shortcut } from '@/platform';

interface ShortcutsDialogProps {
  open: boolean;
  onClose: () => void;
}

export const APP_SHORTCUTS: Array<[string, string]> = [
  [shortcut('Ctrl+K'), 'Open global command palette across views, contexts, namespaces, and resources'],
  [shortcut('Ctrl+B'), 'Fold or expand left navigation sidebar'],
  [shortcut('Ctrl+J'), 'Toggle inspector dock between Right Split and Bottom Drawer'],
  [shortcut('Ctrl+Shift+M'), 'Toggle full-workspace Focus Mode for the active inspector'],
  ['/', 'Focus the active resource list filter'],
  [shortcut('Ctrl+F'), 'Focus find in the active inspector (Logs / YAML) or current view'],
  [`${shortcut('Ctrl++')} / ${shortcut('Ctrl+=')}`, 'Zoom in (+10%, up to 200%)'],
  [shortcut('Ctrl+-'), 'Zoom out (-10%, down to 80%)'],
  [shortcut('Ctrl+0'), 'Reset zoom to 100%'],
  ['?', 'Open keyboard shortcuts reference'],
  ['Esc', 'Close topmost dialog, popover, Focus Mode, or inspector'],
  ['ArrowUp / ArrowDown', 'Move through resource tables and command palette results'],
  ['Enter', 'Open selected resource in the inspector'],
  ['Home / End', 'Jump to first or last row in active table'],
];

export function ShortcutsDialog({ open, onClose }: ShortcutsDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    const el = dialogRef.current;
    if (!el) return;
    if (open && !el.open) {
      previousFocusRef.current = document.activeElement as HTMLElement | null;
      el.showModal();
    } else if (!open && el.open) {
      el.close();
      const prev = previousFocusRef.current;
      previousFocusRef.current = null;
      prev?.focus?.();
    }
  }, [open]);

  // Reliable Escape dismissal on Windows WebView2 regardless of which control inside <dialog> has focus
  useEffect(() => {
    if (!open) return undefined;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [open, onClose]);

  return (
    <dialog
      ref={dialogRef}
      aria-labelledby="shortcuts-title"
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        if (e.target === dialogRef.current) onClose();
      }}
    >
      <div className="dialog-inner">
        <div className="dialog-header">
          <h1 id="shortcuts-title">Keyboard shortcuts</h1>
          <button
            type="button"
            className="btn btn-quiet dialog-close-btn"
            aria-label="Close keyboard shortcuts"
            onClick={onClose}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>
        <div className="dialog-content">
          <div className="shortcuts-table" role="table" aria-label="WackOps keyboard shortcuts">
            <div className="shortcuts-row shortcuts-head" role="row">
              <span role="columnheader">Shortcut</span>
              <span role="columnheader">Action</span>
            </div>
            {APP_SHORTCUTS.map(([key, desc]) => (
              <div key={key} className="shortcuts-row" role="row">
                <span role="cell">
                  <span className="kbd">{key}</span>
                </span>
                <span role="cell">{desc}</span>
              </div>
            ))}
          </div>
        </div>
        <div className="dialog-footer">
          <button type="button" className="btn btn-action" autoFocus onClick={onClose}>
            Done
          </button>
        </div>
      </div>
    </dialog>
  );
}
