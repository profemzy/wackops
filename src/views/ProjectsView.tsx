import { useEffect, useMemo, useRef, useState } from 'react';
import { Check, ChevronDown, FolderKanban, Plus, Trash2, X } from 'lucide-react';
import { getApi } from '@/api/client';
import type { ContextInfo, ProjectDefinition } from '@/types/ipc';

interface ProjectsViewProps {
  contexts: ContextInfo[];
  activeContext: ContextInfo | null;
  availableNamespaces?: string[];
  onApplyProjectScope: (contextId: string, namespace: string | null) => void;
}

export function ProjectsView({
  contexts,
  activeContext,
  availableNamespaces = [],
  onApplyProjectScope,
}: ProjectsViewProps) {
  const [projects, setProjects] = useState<ProjectDefinition[]>([]);
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [selectedNamespaces, setSelectedNamespaces] = useState<string[]>([]);
  const [nsPickerOpen, setNsPickerOpen] = useState(false);
  const [nsQuery, setNsQuery] = useState('');
  const [selectedContextId, setSelectedContextId] = useState(activeContext?.id ?? '');
  const nsPickerRef = useRef<HTMLDivElement>(null);
  const nsTriggerRef = useRef<HTMLButtonElement>(null);

  const load = async () => {
    const list = await getApi().listProjects();
    setProjects(list);
  };

  useEffect(() => {
    void load();
  }, []);

  useEffect(() => {
    if (!selectedContextId && activeContext) {
      setSelectedContextId(activeContext.id);
    }
  }, [activeContext, selectedContextId]);

  useEffect(() => {
    if (!nsPickerOpen) return undefined;
    const onMouseDown = (e: MouseEvent) => {
      if (nsPickerRef.current && e.target instanceof Node && !nsPickerRef.current.contains(e.target)) {
        setNsPickerOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setNsPickerOpen(false);
        nsTriggerRef.current?.focus();
      }
    };
    window.addEventListener('mousedown', onMouseDown);
    window.addEventListener('keydown', onKeyDown, true);
    return () => {
      window.removeEventListener('mousedown', onMouseDown);
      window.removeEventListener('keydown', onKeyDown, true);
    };
  }, [nsPickerOpen]);

  const filteredNamespaces = useMemo(() => {
    const q = nsQuery.trim().toLowerCase();
    return availableNamespaces.filter((ns) => !q || ns.toLowerCase().includes(q));
  }, [availableNamespaces, nsQuery]);

  const toggleNamespace = (ns: string) => {
    setSelectedNamespaces((prev) =>
      prev.includes(ns) ? prev.filter((item) => item !== ns) : [...prev, ns],
    );
  };

  const addCustomNamespace = () => {
    const trimmed = nsQuery.trim();
    if (!trimmed) return;
    if (!selectedNamespaces.includes(trimmed)) {
      setSelectedNamespaces((prev) => [...prev, trimmed]);
    }
    setNsQuery('');
  };

  const handleCreate = async () => {
    if (!name.trim()) return;
    const project: ProjectDefinition = {
      id: `proj-${Date.now()}`,
      name: name.trim(),
      description: description.trim() || 'Application grouping saved locally in SQLite.',
      contextIds: selectedContextId ? [selectedContextId] : [],
      namespaces: selectedNamespaces,
      labelSelector: null,
      createdAt: new Date().toISOString(),
    };
    await getApi().saveProject(project);
    setName('');
    setDescription('');
    setSelectedNamespaces([]);
    setNsQuery('');
    await load();
  };

  const handleDelete = async (id: string) => {
    await getApi().deleteProject(id);
    await load();
  };

  return (
    <div className="main-scroll">
      <div className="view-header">
        <div>
          <h1 className="view-title">Projects ({projects.length})</h1>
          <p className="view-scope-subtitle">
            Explicit saved groupings across namespaces and contexts without silently mixing cluster state.
          </p>
        </div>
      </div>

      <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
        <h2 style={{ margin: 0, fontSize: '0.94rem' }}>Create application project</h2>
        <div
          style={{
            display: 'grid',
            gridTemplateColumns: 'repeat(auto-fit, minmax(220px, 1fr))',
            gap: 12,
            alignItems: 'end',
          }}
        >
          <div className="form-field">
            <label htmlFor="proj-name-input" className="form-label">
              Project name
            </label>
            <input
              id="proj-name-input"
              type="text"
              className="input"
              placeholder="e.g. Core Platform"
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </div>

          <div className="form-field">
            <label htmlFor="proj-ctx-select" className="form-label">
              Cluster context
            </label>
            <select
              id="proj-ctx-select"
              className="select"
              value={selectedContextId}
              onChange={(e) => setSelectedContextId(e.target.value)}
            >
              <option value="">Select context...</option>
              {contexts.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.name}
                </option>
              ))}
            </select>
          </div>

          <div className="form-field" ref={nsPickerRef} style={{ position: 'relative' }}>
            <label htmlFor="proj-ns-trigger" className="form-label">
              Namespaces ({selectedNamespaces.length} selected)
            </label>
            <button
              ref={nsTriggerRef}
              id="proj-ns-trigger"
              type="button"
              className="bar-chip"
              style={{ justifyContent: 'space-between', width: '100%' }}
              aria-haspopup="dialog"
              aria-expanded={nsPickerOpen}
              onClick={() => setNsPickerOpen((o) => !o)}
            >
              <span className="mono" style={{ overflow: 'hidden', textOverflow: 'ellipsis', color: selectedNamespaces.length === 0 ? 'var(--wackops-ink-muted)' : undefined }}>
                {selectedNamespaces.length > 0
                  ? selectedNamespaces.join(', ')
                  : 'Select cluster namespaces...'}
              </span>
              <ChevronDown size={13} aria-hidden="true" style={{ flexShrink: 0 }} />
            </button>

            {nsPickerOpen && (
              <div className="dropdown-panel" style={{ width: '100%', minWidth: 260 }} role="dialog" aria-label="Select project namespaces">
                <div style={{ display: 'flex', gap: 4 }}>
                  <input
                    type="search"
                    className="input dropdown-search"
                    style={{ flex: 1 }}
                    aria-label="Filter cluster namespaces"
                    placeholder="Search or enter namespace..."
                    value={nsQuery}
                    autoFocus
                    onChange={(e) => setNsQuery(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault();
                        addCustomNamespace();
                      }
                    }}
                  />
                  {nsQuery.trim() && !availableNamespaces.includes(nsQuery.trim()) && (
                    <button type="button" className="btn" onClick={addCustomNamespace}>
                      Add
                    </button>
                  )}
                </div>
                <div className="dropdown-list" role="listbox" aria-multiselectable="true" aria-label="Available cluster namespaces">
                  {filteredNamespaces.length === 0 ? (
                    <div style={{ padding: 8, fontSize: '0.78rem', color: 'var(--wackops-ink-muted)' }}>
                      {availableNamespaces.length === 0
                        ? 'Sync a cluster to pick live namespaces, or type a name and click Add.'
                        : 'No matching cluster namespaces.'}
                    </div>
                  ) : (
                    filteredNamespaces.map((ns) => {
                      const picked = selectedNamespaces.includes(ns);
                      return (
                        <button
                          key={ns}
                          type="button"
                          role="option"
                          aria-selected={picked}
                          className="dropdown-item mono"
                          onClick={() => toggleNamespace(ns)}
                        >
                          <span>{ns}</span>
                          {picked && <Check size={14} aria-hidden="true" style={{ color: 'var(--wackops-brand-accent)' }} />}
                        </button>
                      );
                    })
                  )}
                </div>
              </div>
            )}
          </div>

          <div className="form-field">
            <label htmlFor="proj-desc-input" className="form-label">
              Description
            </label>
            <input
              id="proj-desc-input"
              type="text"
              className="input"
              placeholder="Optional description"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
            />
          </div>
        </div>

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, flexWrap: 'wrap' }}>
          <div className="chip-list">
            {selectedNamespaces.map((ns) => (
              <span key={ns} className="chip-tag mono">
                {ns}
                <button
                  type="button"
                  className="chip-remove"
                  aria-label={`Remove namespace ${ns}`}
                  onClick={() => toggleNamespace(ns)}
                >
                  <X size={11} aria-hidden="true" />
                </button>
              </span>
            ))}
          </div>
          <button
            type="button"
            className="btn btn-action"
            disabled={!name.trim()}
            onClick={() => void handleCreate()}
          >
            <Plus size={14} aria-hidden="true" />
            Save project
          </button>
        </div>
      </section>

      {projects.length === 0 ? (
        <div className="empty-state">
          <h2>No saved projects yet</h2>
          <p>Group related namespaces into a named Project for one-click scoped switching.</p>
        </div>
      ) : (
        <div className="kpi-grid">
          {projects.map((p) => (
            <article key={p.id} className="card" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'flex-start' }}>
                <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                  <FolderKanban size={16} aria-hidden="true" />
                  <strong>{p.name}</strong>
                </div>
                <button
                  type="button"
                  className="btn btn-quiet"
                  aria-label={`Delete project ${p.name}`}
                  onClick={() => void handleDelete(p.id)}
                >
                  <Trash2 size={14} aria-hidden="true" />
                </button>
              </div>
              <p style={{ margin: 0, fontSize: '0.82rem', color: 'var(--wackops-ink-muted)' }}>{p.description}</p>
              <div style={{ fontSize: '0.76rem' }}>
                <strong>Contexts:</strong> <span className="mono">{p.contextIds.join(', ') || 'Any'}</span>
              </div>
              <div className="toolbar-row">
                {p.namespaces.length === 0 ? (
                  <button
                    type="button"
                    className="btn"
                    onClick={() => onApplyProjectScope(p.contextIds[0] ?? activeContext?.id ?? '', null)}
                  >
                    Open all namespaces
                  </button>
                ) : (
                  p.namespaces.map((ns) => (
                    <button
                      key={ns}
                      type="button"
                      className="btn"
                      onClick={() => onApplyProjectScope(p.contextIds[0] ?? activeContext?.id ?? '', ns)}
                    >
                      Open ns: {ns}
                    </button>
                  ))
                )}
              </div>
            </article>
          ))}
        </div>
      )}
    </div>
  );
}
