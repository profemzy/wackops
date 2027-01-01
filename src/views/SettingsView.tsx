import { useEffect, useState } from 'react';
import { Check, Save, Sparkles, WifiOff } from 'lucide-react';
import { AiSettingsSection } from '@/components/ai/AiSettingsSection';
import type {
  AiContextPolicyEntry,
  AiProviderProfile,
  AiSettings,
  ContextInfo,
  UserPreferences,
} from '@/types/ipc';

interface SettingsViewProps {
  preferences: UserPreferences;
  contexts: ContextInfo[];
  activeContext: ContextInfo | null;
  aiSettings: AiSettings;
  aiProfiles: AiProviderProfile[];
  aiContextPolicies: AiContextPolicyEntry[];
  onRefreshAiState: () => Promise<void>;
  onToast?: (tone: 'healthy' | 'warning' | 'danger' | 'info', title: string, detail?: string) => void;
  onSavePreferences: (prefs: UserPreferences) => Promise<void>;
  onChangeTheme?: (theme: UserPreferences['theme']) => Promise<void>;
  onEnableDemo: () => Promise<void>;
  onToggleDemoOffline: (contextId: string, offline: boolean) => Promise<void>;
}

export function SettingsView({
  preferences,
  contexts,
  activeContext,
  aiSettings,
  aiProfiles,
  aiContextPolicies,
  onRefreshAiState,
  onToast,
  onSavePreferences,
  onChangeTheme,
  onEnableDemo,
  onToggleDemoOffline,
}: SettingsViewProps) {
  const [draft, setDraft] = useState<UserPreferences>(preferences);
  const [extraPaths, setExtraPaths] = useState(preferences.extraKubeconfigPaths.join('\n'));
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!dirty) {
      setDraft(preferences);
      setExtraPaths(preferences.extraKubeconfigPaths.join('\n'));
      return;
    }
    setDraft((prev) =>
      prev.zoomPercent === preferences.zoomPercent && prev.theme === preferences.theme
        ? prev
        : { ...prev, zoomPercent: preferences.zoomPercent, theme: preferences.theme },
    );
  }, [preferences, dirty]);

  const handleSave = async () => {
    if (!dirty) return;
    setSaving(true);
    try {
      const updated: UserPreferences = {
        ...draft,
        extraKubeconfigPaths: extraPaths
          .split('\n')
          .map((s) => s.trim())
          .filter(Boolean),
      };
      await onSavePreferences(updated);
      setDirty(false);
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="main-scroll">
      <div className="view-header">
        <div>
          <h1 className="view-title">Settings</h1>
          <p className="view-scope-subtitle">
            Appearance, accessibility, Write Mode safety timeout, and kubeconfig discovery paths.
          </p>
        </div>
        <button
          type="button"
          className={dirty ? 'btn btn-action' : 'btn'}
          disabled={saving || !dirty}
          onClick={() => void handleSave()}
        >
          {dirty ? (
            <>
              <Save size={14} aria-hidden="true" />
              {saving ? 'Saving...' : 'Save preferences'}
            </>
          ) : (
            <>
              <Check size={14} aria-hidden="true" />
              No changes
            </>
          )}
        </button>
      </div>

      <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'baseline', gap: 8, flexWrap: 'wrap' }}>
          <h2 style={{ margin: 0, fontSize: '0.96rem' }}>Appearance &amp; Accessibility</h2>
          <span style={{ fontSize: '0.75rem', color: 'var(--wackops-ink-muted)' }}>
            Theme saves immediately · Density, zoom, and reduced motion apply on Save
          </span>
        </div>
        <div className="toolbar-row">
          <label style={{ fontSize: '0.84rem' }}>
            Theme
            <select
              className="select"
              style={{ marginLeft: 8 }}
              value={draft.theme}
              onChange={(e) => {
                const nextTheme = e.target.value as UserPreferences['theme'];
                setDraft({ ...draft, theme: nextTheme });
                if (onChangeTheme) {
                  void onChangeTheme(nextTheme);
                } else {
                  setDirty(true);
                }
              }}
            >
              <option value="system">Follow Windows theme</option>
              <option value="light">Slate Crimson (Light)</option>
              <option value="dark">Obsidian Crimson (Dark)</option>
            </select>
          </label>
          <label style={{ fontSize: '0.84rem' }}>
            Table density
            <select
              className="select"
              style={{ marginLeft: 8 }}
              value={draft.density}
              onChange={(e) => {
                setDirty(true);
                setDraft({ ...draft, density: e.target.value as UserPreferences['density'] });
              }}
            >
              <option value="comfortable">Comfortable (40px)</option>
              <option value="compact">Compact (34px)</option>
            </select>
          </label>
          <label style={{ fontSize: '0.84rem' }}>
            Interface zoom
            <select
              className="select tabular"
              style={{ marginLeft: 8 }}
              value={draft.zoomPercent ?? 100}
              onChange={(e) => {
                setDirty(true);
                setDraft({ ...draft, zoomPercent: Number(e.target.value) });
              }}
            >
              {[80, 90, 100, 110, 120, 130, 140, 150, 160, 170, 180, 190, 200].map((pct) => (
                <option key={pct} value={pct}>
                  {pct}%
                </option>
              ))}
            </select>
          </label>
          <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: '0.84rem' }}>
            <input
              type="checkbox"
              checked={draft.reducedMotion}
              onChange={(e) => {
                setDirty(true);
                setDraft({ ...draft, reducedMotion: e.target.checked });
              }}
            />
            Force reduced motion
          </label>
        </div>
      </section>

      <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        <h2 style={{ margin: 0, fontSize: '0.96rem' }}>Safety &amp; Kubeconfig Sources</h2>
        <div className="toolbar-row">
          <label style={{ fontSize: '0.84rem' }}>
            Write Mode auto-lock timeout (minutes)
            <input
              type="number"
              className="input tabular"
              style={{ width: 86, marginLeft: 8 }}
              min={1}
              max={120}
              value={draft.writeModeTimeoutMinutes}
              onChange={(e) => {
                setDirty(true);
                setDraft({ ...draft, writeModeTimeoutMinutes: Math.max(1, Number(e.target.value)) });
              }}
            />
          </label>
        </div>
        <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: '0.82rem' }}>
          <span>Additional kubeconfig file paths (one per line; file contents are never copied into app storage)</span>
          <textarea
            className="code-box"
            style={{ minHeight: 84, width: '100%' }}
            value={extraPaths}
            onChange={(e) => {
              setDirty(true);
              setExtraPaths(e.target.value);
            }}
            placeholder="C:\Users\you\.kube\homelab-config"
          />
        </label>
      </section>

      <AiSettingsSection
        contexts={contexts}
        settings={aiSettings}
        profiles={aiProfiles}
        contextPolicies={aiContextPolicies}
        onRefreshAiState={onRefreshAiState}
        onToast={onToast}
      />

      <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        <h2 style={{ margin: 0, fontSize: '0.96rem' }}>Opt-in Local Demo Sandbox</h2>
        <p style={{ margin: 0, fontSize: '0.82rem', color: 'var(--wackops-ink-muted)' }}>
          Demo fixtures are clearly labeled and never replace a real cluster silently. Use them to test multi-context
          switching, restricted RBAC, guarded writes, and offline truthfulness safely.
        </p>
        <div className="toolbar-row">
          <button type="button" className="btn" onClick={() => void onEnableDemo()}>
            <Sparkles size={14} aria-hidden="true" />
            Enable Demo Sandbox Contexts
          </button>
          {activeContext?.isDemo && (
            <button
              type="button"
              className="btn"
              onClick={() =>
                void onToggleDemoOffline(activeContext.id, activeContext.connectionState !== 'offline')
              }
            >
              <WifiOff size={14} aria-hidden="true" />
              {activeContext.connectionState === 'offline'
                ? 'Restore Demo Cluster Online'
                : 'Simulate Cluster Offline'}
            </button>
          )}
        </div>
      </section>
    </div>
  );
}
