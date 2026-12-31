import { useEffect, useState } from 'react';
import { FolderKanban, Plus, Trash2 } from 'lucide-react';
import { getApi } from '@/api/client';
import type { ContextInfo, ProjectDefinition } from '@/types/ipc';

interface ProjectsViewProps {
  contexts: ContextInfo[];
  activeContext: ContextInfo | null;
  onApplyProjectScope: (contextId: string, namespace: string | null) => void;
}

export function ProjectsView({ contexts, activeContext, onApplyProjectScope }: ProjectsViewProps) {
  const [projects, setProjects] = useState<ProjectDefinition[]>([]);
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [namespacesText, setNamespacesText] = useState('payments, monitoring');
  const [selectedContextId, setSelectedContextId] = useState(activeContext?.id ?? '');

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

  const handleCreate = async () => {
    if (!name.trim()) return;
    const namespaces = namespacesText
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    const project: ProjectDefinition = {
      id: `proj-${Date.now()}`,
      name: name.trim(),
      description: description.trim() || 'Application grouping saved locally in SQLite.',
      contextIds: selectedContextId ? [selectedContextId] : [],
      namespaces,
      labelSelector: null,
      createdAt: new Date().toISOString(),
    };
    await getApi().saveProject(project);
    setName('');
    setDescription('');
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

      <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        <h2 style={{ margin: 0, fontSize: '0.94rem' }}>Create application project</h2>
        <div className="toolbar-row">
          <input
            type="text"
            className="input"
            aria-label="Project name"
            placeholder="Project name (e.g. Payments Platform)"
            value={name}
            onChange={(e) => setName(e.target.value)}
            style={{ minWidth: 220 }}
          />
          <select
            className="select"
            aria-label="Project context"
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
          <input
            type="text"
            className="input mono"
            aria-label="Project namespaces (comma-separated)"
            placeholder="Namespaces (comma-separated)"
            value={namespacesText}
            onChange={(e) => setNamespacesText(e.target.value)}
            style={{ minWidth: 220 }}
          />
          <input
            type="text"
            className="input"
            aria-label="Project description"
            placeholder="Description"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            style={{ flex: 1, minWidth: 200 }}
          />
          <button type="button" className="btn btn-primary" disabled={!name.trim()} onClick={() => void handleCreate()}>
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
              <p style={{ margin: 0, fontSize: '0.82rem', color: 'var(--isakoso-ink-muted)' }}>{p.description}</p>
              <div style={{ fontSize: '0.76rem' }}>
                <strong>Contexts:</strong> <span className="mono">{p.contextIds.join(', ') || 'Any'}</span>
              </div>
              <div className="toolbar-row">
                {p.namespaces.map((ns) => (
                  <button
                    key={ns}
                    type="button"
                    className="btn"
                    onClick={() => onApplyProjectScope(p.contextIds[0] ?? activeContext?.id ?? '', ns)}
                  >
                    Open ns: {ns}
                  </button>
                ))}
              </div>
            </article>
          ))}
        </div>
      )}
    </div>
  );
}
