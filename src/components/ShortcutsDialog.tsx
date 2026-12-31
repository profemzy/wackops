import { useEffect, useRef } from 'react';
import { X } from 'lucide-react';

interface ShortcutsDialogProps {
  open: boolean;
  onClose: () => void;
}

const SHORTCUTS: Array<[string, string]> = [
  ['Ctrl+K', 'Open global command palette'],
  ['Ctrl+B', 'Fold or expand left navigation sidebar'],
  ['Ctrl+J', 'Toggle inspector dock between Right Split and Bottom Drawer'],
  ['Ctrl+Shift+M', 'Toggle full-workspace Focus Mode for active inspector'],
  ['Ctrl+F', 'Focus in-view filter or log/YAML search'],
  ['Ctrl++ / Ctrl+=', 'Zoom in (+10%, up to 200%)'],
  ['Ctrl+-', 'Zoom out (-10%, down to 80%)'],
  ['Ctrl+0', 'Reset zoom to 100%'],
  ['?', 'Open keyboard shortcuts reference'],
  ['Esc', 'Close active dialog, popover, or inspector'],
  ['ArrowUp / ArrowDown', 'Move through resource tables and palette results'],
  ['Enter', 'Open selected resource in inspector'],
  ['Home / End', 'Jump to first or last row in active table'],
];

export function ShortcutsDialog({ open, onClose }: ShortcutsDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const el = dialogRef.current;
    if (!el) return;
    if (open && !el.open) el.showModal();
    else if (!open && el.open) el.close();
  }, [open]);

  return (
    <dialog
      ref={dialogRef}
      aria-labelledby="shortcuts-title"
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
    >
      <div className="dialog-inner">
        <div className="dialog-header">
          <h1 id="shortcuts-title">Keyboard shortcuts</h1>
          <button type="button" className="btn btn-quiet" aria-label="Close" onClick={onClose}>
            <X size={16} aria-hidden="true" />
          </button>
        </div>
        <div className="dialog-content">
          <table className="data-table">
            <caption className="visually-hidden">Ìṣàkóso keyboard shortcuts</caption>
            <thead>
              <tr>
                <th scope="col">Shortcut</th>
                <th scope="col">Action</th>
              </tr>
            </thead>
            <tbody>
              {SHORTCUTS.map(([key, desc]) => (
                <tr key={key}>
                  <td>
                    <span className="kbd">{key}</span>
                  </td>
                  <td>{desc}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <div className="dialog-footer">
          <button type="button" className="btn btn-primary" autoFocus onClick={onClose}>
            Done
          </button>
        </div>
      </div>
    </dialog>
  );
}
