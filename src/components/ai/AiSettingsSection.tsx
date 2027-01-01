import { useEffect, useMemo, useState } from 'react';
import {
  AlertTriangle,
  BrainCircuit,
  CheckCircle2,
  Globe,
  HardDrive,
  KeyRound,
  Plus,
  RefreshCw,
  Save,
  ShieldCheck,
  Trash2,
  WifiOff,
} from 'lucide-react';
import { getApi } from '@/api/client';
import { PSEUDONYMIZED, STILL_VISIBLE } from './AiContextManifest';
import type {
  AiAuthMode,
  AiConnectionTestResult,
  AiContextEgressPolicy,
  AiContextPolicyEntry,
  AiModelInfo,
  AiProviderPreset,
  AiProviderProfile,
  AiProviderProfileInput,
  AiProxyMode,
  AiSettings,
  AiStructuredOutputMode,
  ContextInfo,
} from '@/types/ipc';
import { KEY_STORE_NAME } from '@/platform';

interface AiSettingsSectionProps {
  contexts: ContextInfo[];
  settings: AiSettings;
  profiles: AiProviderProfile[];
  contextPolicies: AiContextPolicyEntry[];
  onRefreshAiState: () => Promise<void>;
  onToast?: (tone: 'healthy' | 'warning' | 'danger' | 'info', title: string, detail?: string) => void;
}

interface PresetDefaults {
  name: string;
  baseUrl: string;
  model: string;
  authMode: AiAuthMode;
  proxyMode: AiProxyMode;
  timeoutSecs: number;
}

const PRESET_DEFAULTS: Record<AiProviderPreset, PresetDefaults> = {
  ollama: {
    name: 'Local Ollama',
    baseUrl: 'http://127.0.0.1:11434/v1',
    model: 'qwen2.5:14b',
    authMode: { mode: 'none' },
    proxyMode: { mode: 'direct' },
    timeoutSecs: 90,
  },
  liteLlm: {
    name: 'LiteLLM Proxy',
    baseUrl: 'http://127.0.0.1:4000/v1',
    model: 'gpt-4.1-mini',
    authMode: { mode: 'bearer' },
    proxyMode: { mode: 'system' },
    timeoutSecs: 45,
  },
  vllm: {
    name: 'vLLM / llama.cpp',
    baseUrl: 'http://127.0.0.1:8000/v1',
    model: 'Qwen/Qwen2.5-14B-Instruct',
    authMode: { mode: 'none' },
    proxyMode: { mode: 'direct' },
    timeoutSecs: 90,
  },
  openAi: {
    name: 'OpenAI',
    baseUrl: 'https://api.openai.com/v1',
    model: 'gpt-4.1-mini',
    authMode: { mode: 'bearer' },
    proxyMode: { mode: 'system' },
    timeoutSecs: 30,
  },
  openRouter: {
    name: 'OpenRouter',
    baseUrl: 'https://openrouter.ai/api/v1',
    model: 'openai/gpt-4.1-mini',
    authMode: { mode: 'bearer' },
    proxyMode: { mode: 'system' },
    timeoutSecs: 30,
  },
  custom: {
    name: 'Custom Endpoint',
    baseUrl: 'https://llm.example.internal/v1',
    model: 'custom-model',
    authMode: { mode: 'bearer' },
    proxyMode: { mode: 'system' },
    timeoutSecs: 45,
  },
};

function classifyUrlPreview(rawUrl: string, allowInsecureLanHttp: boolean): {
  tone: 'healthy' | 'warning' | 'danger';
  label: string;
} {
  try {
    const u = new URL(rawUrl.trim());
    if (u.protocol !== 'http:' && u.protocol !== 'https:') {
      return { tone: 'danger', label: 'Blocked scheme (use http:// or https://)' };
    }
    const host = u.hostname.toLowerCase();
    const isLoopback =
      host === 'localhost' ||
      host.endsWith('.localhost') ||
      host === '::1' ||
      host === '[::1]' ||
      host.startsWith('127.');
    if (isLoopback) {
      return { tone: 'healthy', label: 'Local / Loopback' };
    }
    const isPrivate =
      host.startsWith('10.') ||
      host.startsWith('192.168.') ||
      /^172\.(1[6-9]|2\d|3[01])\./.test(host) ||
      /^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./.test(host) ||
      host.endsWith('.local') ||
      host.endsWith('.lan') ||
      host.endsWith('.internal') ||
      host.endsWith('.ts.net') ||
      !host.includes('.');
    if (isPrivate) {
      if (u.protocol === 'http:' && !allowInsecureLanHttp) {
        return { tone: 'danger', label: 'Private LAN HTTP blocked (enable opt-in below or use HTTPS)' };
      }
      return {
        tone: u.protocol === 'http:' ? 'warning' : 'healthy',
        label: u.protocol === 'http:' ? 'Private LAN (Plaintext HTTP)' : 'Private LAN / Tailscale (HTTPS)',
      };
    }
    if (u.protocol === 'http:') {
      return { tone: 'danger', label: 'External Cloud requires HTTPS (HTTP blocked)' };
    }
    return { tone: 'warning', label: 'External Cloud (HTTPS)' };
  } catch {
    return { tone: 'danger', label: 'Enter a valid URL' };
  }
}

/** Same default and range as the Rust side. */
const DEFAULT_MAX_OUTPUT_TOKENS = 4096;
const clampOutputTokens = (tokens: number) =>
  tokens ? Math.max(128, Math.min(16384, Math.round(tokens))) : DEFAULT_MAX_OUTPUT_TOKENS;

function originOf(url: string): string | null {
  try {
    return new URL(url.trim()).origin;
  } catch {
    return null;
  }
}

function emptyDraft(preset: AiProviderPreset = 'ollama'): AiProviderProfileInput {
  const d = PRESET_DEFAULTS[preset];
  return {
    id: null,
    name: d.name,
    preset,
    baseUrl: d.baseUrl,
    model: d.model,
    authMode: d.authMode,
    proxyMode: d.proxyMode,
    structuredOutputMode: 'auto',
    caCertPath: null,
    allowInsecureLanHttp: false,
    firstByteTimeoutSecs: d.timeoutSecs,
    maxOutputTokens: DEFAULT_MAX_OUTPUT_TOKENS,
    temperature: 0.15,
    isDefault: true,
  };
}

function profileToInput(p: AiProviderProfile): AiProviderProfileInput {
  return {
    id: p.id,
    name: p.name,
    preset: p.preset,
    baseUrl: p.baseUrl,
    model: p.model,
    authMode: p.authMode,
    proxyMode: p.proxyMode,
    structuredOutputMode: p.structuredOutputMode,
    caCertPath: p.caCertPath,
    allowInsecureLanHttp: p.allowInsecureLanHttp,
    firstByteTimeoutSecs: p.firstByteTimeoutSecs,
    maxOutputTokens: p.maxOutputTokens,
    temperature: p.temperature,
    isDefault: p.isDefault,
  };
}

function errorText(err: unknown): string {
  return typeof err === 'object' && err && 'message' in err
    ? String((err as { message: unknown }).message)
    : String(err);
}

export function AiSettingsSection({
  contexts,
  settings,
  profiles,
  contextPolicies,
  onRefreshAiState,
  onToast,
}: AiSettingsSectionProps) {
  const [selectedId, setSelectedId] = useState<string | '__new__'>(
    () => profiles[0]?.id ?? '__new__',
  );
  const [creatingNew, setCreatingNew] = useState(false);
  const [draft, setDraft] = useState<AiProviderProfileInput>(() =>
    profiles[0] ? profileToInput(profiles[0]) : emptyDraft('ollama'),
  );
  // A typed key counts only for the profile and server it was typed for.
  const [typedKey, setTypedKey] = useState<{
    value: string;
    profileId: string;
    origin: string | null;
  } | null>(null);
  const draftOrigin = originOf(draft.baseUrl);
  const apiKeyInput =
    typedKey?.profileId === selectedId && typedKey.origin === draftOrigin && draft.authMode.mode !== 'none'
      ? typedKey.value
      : '';
  const [replacingKey, setReplacingKey] = useState(false);
  const [savingProfile, setSavingProfile] = useState(false);
  const [savingKey, setSavingKey] = useState(false);
  const [deletingProfile, setDeletingProfile] = useState(false);
  const [togglingEnabled, setTogglingEnabled] = useState(false);
  const [testing, setTesting] = useState(false);
  const [fetchingModels, setFetchingModels] = useState(false);
  const [models, setModels] = useState<AiModelInfo[]>([]);
  const [modelsNote, setModelsNote] = useState<string | null>(null);
  const [lastTest, setLastTest] = useState<{ profile: string; result: AiConnectionTestResult } | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [extraPrefixesText, setExtraPrefixesText] = useState(
    settings.extraRedactedPrefixes.join(', '),
  );
  const [maxTokensText, setMaxTokensText] = useState(String(settings.maxContextTokens));
  const [logLinesText, setLogLinesText] = useState(String(settings.defaultLogTailLines));
  const [maxEventsText, setMaxEventsText] = useState(String(settings.defaultMaxEvents));
  const [showSetup, setShowSetup] = useState(settings.enabled || profiles.length > 0);

  useEffect(() => {
    setExtraPrefixesText(settings.extraRedactedPrefixes.join(', '));
  }, [settings.extraRedactedPrefixes]);

  useEffect(() => {
    setMaxTokensText(String(settings.maxContextTokens));
    setLogLinesText(String(settings.defaultLogTailLines));
    setMaxEventsText(String(settings.defaultMaxEvents));
  }, [settings.maxContextTokens, settings.defaultLogTailLines, settings.defaultMaxEvents]);

  useEffect(() => {
    if (profiles.length > 0 || settings.enabled) {
      setShowSetup(true);
    }
  }, [profiles.length, settings.enabled]);

  useEffect(() => {
    if (selectedId === '__new__') {
      if (!creatingNew && profiles.length > 0) {
        setSelectedId(profiles[0]!.id);
        setDraft(profileToInput(profiles[0]!));
      }
      return;
    }
    const found = profiles.find((p) => p.id === selectedId);
    if (!found) {
      setTypedKey(null);
      setReplacingKey(false);
      if (profiles[0]) {
        setSelectedId(profiles[0].id);
        setDraft(profileToInput(profiles[0]));
      } else {
        setSelectedId('__new__');
        setDraft(emptyDraft('ollama'));
      }
    }
  }, [profiles, selectedId, creatingNew]);

  const selectedProfile = useMemo(
    () => (selectedId === '__new__' ? null : profiles.find((p) => p.id === selectedId) ?? null),
    [profiles, selectedId],
  );
  const serverChanged =
    selectedProfile !== null && draftOrigin !== originOf(selectedProfile.baseUrl);
  // The saved profile that a connection test used. Every saved change makes a new one.
  const testedProfile = selectedProfile && `${selectedProfile.id} ${selectedProfile.updatedAt}`;
  const testResult = lastTest?.profile === testedProfile && !serverChanged ? lastTest?.result : null;
  const keyWillBeRemoved = serverChanged && selectedProfile.hasApiKey;

  const policyMap = useMemo(() => {
    const m = new Map<string, AiContextPolicyEntry>();
    for (const entry of contextPolicies) {
      m.set(entry.contextId, entry);
    }
    return m;
  }, [contextPolicies]);

  const urlClass = classifyUrlPreview(draft.baseUrl, draft.allowInsecureLanHttp);

  const handleToggleEnabled = async (nextEnabled: boolean) => {
    if (togglingEnabled) return;
    setTogglingEnabled(true);
    try {
      await getApi().saveAiSettings({ ...settings, enabled: nextEnabled });
      await onRefreshAiState();
      onToast?.(
        nextEnabled ? 'healthy' : 'info',
        nextEnabled ? 'AI Assistant enabled' : 'AI Assistant disabled',
        nextEnabled
          ? 'Contextual triage actions are now active for configured profiles.'
          : 'Zero AI UI or network activity while disabled.',
      );
    } catch (err) {
      setFormError(errorText(err));
    } finally {
      setTogglingEnabled(false);
    }
  };

  const handleSaveSettingsPatch = async (patch: Partial<AiSettings>) => {
    try {
      await getApi().saveAiSettings({ ...settings, ...patch });
      await onRefreshAiState();
    } catch (err) {
      setFormError(errorText(err));
    }
  };

  const handleSaveProfile = async () => {
    setFormError(null);
    setSavingProfile(true);
    let saved: AiProviderProfile | null = null;
    try {
      saved = await getApi().saveAiProfile(draft);
      // If user typed a fresh API key alongside saving the profile, store it strictly in CredMan and wipe input immediately
      if (apiKeyInput.trim()) {
        await getApi().setAiProfileSecret(saved.id, apiKeyInput.trim());
        setTypedKey(null);
        setReplacingKey(false);
      }
      onToast?.('healthy', `Saved AI profile "${saved.name}"`);
    } catch (err) {
      setFormError(errorText(err));
    } finally {
      // Also after a failure, because part of the change may have been saved.
      await onRefreshAiState().catch((err) => setFormError(errorText(err)));
      // Only after the refresh: until then a new profile is not in the list and cannot be selected.
      if (saved) {
        const { id } = saved;
        setCreatingNew(false);
        setSelectedId(id);
        setTypedKey((prev) => prev && { ...prev, profileId: id });
        setDraft(profileToInput(saved));
      }
      setSavingProfile(false);
    }
  };

  const handleSaveApiKeyOnly = async () => {
    if (!selectedProfile || !apiKeyInput.trim()) return;
    setFormError(null);
    setSavingKey(true);
    try {
      await getApi().setAiProfileSecret(selectedProfile.id, apiKeyInput.trim());
      setTypedKey(null);
      setReplacingKey(false);
      await onRefreshAiState();
      onToast?.('healthy', `API key stored in ${KEY_STORE_NAME}`);
    } catch (err) {
      setFormError(errorText(err));
    } finally {
      setSavingKey(false);
    }
  };

  const handleClearApiKey = async () => {
    if (!selectedProfile) return;
    setFormError(null);
    setSavingKey(true);
    try {
      await getApi().clearAiProfileSecret(selectedProfile.id);
      setTypedKey(null);
      setReplacingKey(false);
      await onRefreshAiState();
      onToast?.('info', `API key removed from ${KEY_STORE_NAME}`);
    } catch (err) {
      setFormError(errorText(err));
    } finally {
      setSavingKey(false);
    }
  };

  const handleDeleteProfile = async () => {
    if (!selectedProfile) return;
    setFormError(null);
    setDeletingProfile(true);
    try {
      await getApi().deleteAiProfile(selectedProfile.id);
      setTypedKey(null);
      setReplacingKey(false);
      setSelectedId('__new__');
      setDraft(emptyDraft('ollama'));
      setModels([]);
      await onRefreshAiState();
      onToast?.('info', `Deleted AI profile "${selectedProfile.name}"`);
    } catch (err) {
      setFormError(errorText(err));
    } finally {
      setDeletingProfile(false);
    }
  };

  const handleFetchModels = async () => {
    if (!selectedProfile) return;
    setFetchingModels(true);
    setModelsNote(null);
    try {
      const res = await getApi().listAiModels(selectedProfile.id);
      setModels(res.models);
      setModelsNote(
        res.error
          ? res.error.message
          : res.note ?? `Discovered ${res.models.length} model(s) in ${res.durationMs}ms.`,
      );
    } catch (err) {
      setModelsNote(errorText(err));
    } finally {
      setFetchingModels(false);
    }
  };

  const handleTestConnection = async () => {
    if (!selectedProfile || !testedProfile) return;
    setTesting(true);
    setLastTest(null);
    try {
      const result = await getApi().testAiConnection(selectedProfile.id);
      setLastTest({ profile: testedProfile, result });
    } catch (err) {
      setFormError(errorText(err));
    } finally {
      setTesting(false);
    }
  };

  return (
    <section className="card" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, flexWrap: 'wrap' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <BrainCircuit size={16} aria-hidden="true" style={{ color: 'var(--wackops-ai-icon)' }} />
          <h2 style={{ margin: 0, fontSize: '0.96rem' }}>Optional AI Assistant (OpenAI-Compatible)</h2>
          <span className={`status-pill ${settings.enabled && profiles.length > 0 ? 'ai' : 'stale'}`}>
            {settings.enabled && profiles.length > 0
              ? 'Enabled'
              : profiles.length > 0
                ? 'Disabled'
                : 'Not configured'}
          </span>
        </div>

        {profiles.length > 0 ? (
          <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: '0.83rem', fontWeight: 600 }}>
            <input
              type="checkbox"
              checked={settings.enabled}
              disabled={togglingEnabled}
              onChange={(e) => void handleToggleEnabled(e.target.checked)}
            />
            Enable AI Assistant
          </label>
        ) : (
          <button
            type="button"
            className="btn btn-ai"
            onClick={() => setShowSetup((v) => !v)}
          >
            <BrainCircuit size={14} aria-hidden="true" />
            {showSetup ? 'Hide AI setup' : 'Configure AI endpoint'}
          </button>
        )}
      </div>

      <p style={{ margin: 0, fontSize: '0.81rem', color: 'var(--wackops-ink-muted)' }}>
        Disabled by default with zero network traffic and zero AI chrome elsewhere in the app. Bring your own
        local (Ollama, LiteLLM, vLLM, llama.cpp) or cloud (OpenAI, OpenRouter) endpoint. API keys stay strictly
        in {KEY_STORE_NAME}, and AI never executes cluster writes or tool calls.
      </p>

      {showSetup && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 14, paddingTop: 4 }}>
          <fieldset
            disabled={savingProfile || savingKey || deletingProfile}
            style={{ display: 'contents' }}
          >
            {/* Profile selector bar */}
            <div className="toolbar-row" style={{ justifyContent: 'space-between' }}>
              <div className="toolbar-row">
                {profiles.map((p) => (
                  <button
                    key={p.id}
                    type="button"
                    className={selectedId === p.id ? 'btn btn-ai' : 'btn'}
                    onClick={() => {
                      setCreatingNew(false);
                      setSelectedId(p.id);
                      setDraft(profileToInput(p));
                      setTypedKey(null);
                      setReplacingKey(false);
                      setModels([]);
                      setFormError(null);
                    }}
                  >
                    {p.endpointClass === 'publicCloud' ? (
                      <Globe size={13} aria-hidden="true" />
                    ) : (
                      <HardDrive size={13} aria-hidden="true" />
                    )}
                    <span>{p.name}</span>
                    {p.isDefault && <span className="status-pill stale">Default</span>}
                  </button>
                ))}
                <button
                  type="button"
                  className={selectedId === '__new__' ? 'btn btn-ai' : 'btn btn-quiet'}
                  onClick={() => {
                    setCreatingNew(true);
                    setSelectedId('__new__');
                    setDraft(emptyDraft('ollama'));
                    setTypedKey(null);
                    setReplacingKey(false);
                    setModels([]);
                    setFormError(null);
                  }}
                >
                  <Plus size={13} aria-hidden="true" />
                  Add profile
                </button>
              </div>

              {selectedProfile && (
                <button
                  type="button"
                  className="btn btn-quiet"
                  style={{ color: 'var(--wackops-danger-text)' }}
                  onClick={() => void handleDeleteProfile()}
                >
                  <Trash2 size={13} aria-hidden="true" />
                  Delete profile
                </button>
              )}
            </div>

            {formError && (
              <div className="state-banner danger" role="alert">
                <span>{formError}</span>
              </div>
            )}

            {/* Profile Editor Form */}
            <div
              className="card"
              style={{ background: 'var(--wackops-bg-sunken)', padding: 12, display: 'flex', flexDirection: 'column', gap: 10 }}
            >
              <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(280px, 1fr))', gap: 10 }}>
                <label className="form-field">
                  <span className="form-label">Provider Preset</span>
                  <select
                    className="select"
                    value={draft.preset}
                    onChange={(e) => {
                      const nextPreset = e.target.value as AiProviderPreset;
                      const d = PRESET_DEFAULTS[nextPreset];
                      setDraft((prev) => ({
                        ...prev,
                        preset: nextPreset,
                        name: prev.id ? prev.name : d.name,
                        baseUrl: d.baseUrl,
                        model: d.model,
                        authMode: d.authMode,
                        proxyMode: d.proxyMode,
                        firstByteTimeoutSecs: d.timeoutSecs,
                      }));
                    }}
                  >
                    <option value="ollama">Ollama (Local)</option>
                    <option value="liteLlm">LiteLLM Proxy</option>
                    <option value="vllm">vLLM / llama.cpp</option>
                    <option value="openAi">OpenAI (Cloud)</option>
                    <option value="openRouter">OpenRouter (Cloud)</option>
                    <option value="custom">Custom OpenAI-Compatible</option>
                  </select>
                </label>

                <label className="form-field">
                  <span className="form-label">Profile Name</span>
                  <input
                    type="text"
                    className="input"
                    value={draft.name}
                    onChange={(e) => setDraft({ ...draft, name: e.target.value })}
                    placeholder="e.g. Local Ollama"
                  />
                </label>

                <label className="form-field" style={{ gridColumn: '1 / -1' }}>
                  <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
                    <span className="form-label">OpenAI-Compatible Base URL</span>
                    <span className={`status-pill ${urlClass.tone}`}>{urlClass.label}</span>
                  </div>
                  <input
                    type="url"
                    className="input mono"
                    value={draft.baseUrl}
                    onChange={(e) => setDraft({ ...draft, baseUrl: e.target.value })}
                    placeholder="http://127.0.0.1:11434/v1 or https://api.openai.com/v1"
                  />
                </label>

                <label className="form-field">
                  <span className="form-label">Model ID (manual override always supported)</span>
                  <div style={{ display: 'flex', gap: 6, minWidth: 0 }}>
                    <input
                      type="text"
                      className="input mono"
                      style={{ flex: 1, minWidth: 0 }}
                      value={draft.model}
                      onChange={(e) => setDraft({ ...draft, model: e.target.value })}
                      placeholder="e.g. qwen2.5:14b or gpt-4.1-mini"
                    />
                    {selectedProfile && (
                      <button
                        type="button"
                        className="btn"
                        style={{ flexShrink: 0, whiteSpace: 'nowrap' }}
                        disabled={fetchingModels}
                        onClick={() => void handleFetchModels()}
                      >
                        <RefreshCw size={13} aria-hidden="true" />
                        {fetchingModels ? 'Listing...' : 'Fetch Models'}
                      </button>
                    )}
                  </div>
                  {models.length > 0 && (
                    <select
                      className="select mono"
                      aria-label="Choose discovered model"
                      value={models.some((m) => m.id === draft.model) ? draft.model : ''}
                      onChange={(e) => {
                        if (e.target.value) setDraft({ ...draft, model: e.target.value });
                      }}
                    >
                      <option value="">Select discovered model ({models.length})...</option>
                      {models.map((m) => (
                        <option key={m.id} value={m.id}>
                          {m.id}
                        </option>
                      ))}
                    </select>
                  )}
                  {modelsNote && (
                    <span style={{ fontSize: '0.73rem', color: 'var(--wackops-ink-muted)' }}>{modelsNote}</span>
                  )}
                </label>

                <label className="form-field">
                  <span className="form-label">Authentication Mode</span>
                  <select
                    className="select"
                    value={draft.authMode.mode}
                    onChange={(e) => {
                      const mode = e.target.value as AiAuthMode['mode'];
                      if (mode === 'none') setDraft({ ...draft, authMode: { mode: 'none' } });
                      else if (mode === 'bearer') setDraft({ ...draft, authMode: { mode: 'bearer' } });
                      else setDraft({ ...draft, authMode: { mode: 'apiKeyHeader', headerName: 'X-Api-Key' } });
                    }}
                  >
                    <option value="none">None (Local Ollama / vLLM)</option>
                    <option value="bearer">Authorization: Bearer</option>
                    <option value="apiKeyHeader">Custom API Key Header</option>
                  </select>
                </label>

                {draft.authMode.mode === 'apiKeyHeader' && (
                  <label className="form-field">
                    <span className="form-label">Header Name</span>
                    <input
                      type="text"
                      className="input mono"
                      value={draft.authMode.headerName}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          authMode: { mode: 'apiKeyHeader', headerName: e.target.value },
                        })
                      }
                      placeholder="X-Api-Key"
                    />
                  </label>
                )}

                <label className="form-field">
                  <span className="form-label">First-Byte Timeout (seconds)</span>
                  <input
                    type="number"
                    className="input tabular"
                    min={5}
                    max={180}
                    value={draft.firstByteTimeoutSecs}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        firstByteTimeoutSecs: Math.max(5, Math.min(180, Number(e.target.value) || 30)),
                      })
                    }
                  />
                </label>

                <label className="form-field">
                  <span className="form-label">Max Output Tokens (includes reasoning)</span>
                  <input
                    type="number"
                    className="input tabular"
                    min={128}
                    max={16384}
                    step={128}
                    value={draft.maxOutputTokens || ''}
                    onChange={(e) => setDraft({ ...draft, maxOutputTokens: Number(e.target.value) })}
                    onBlur={() =>
                      setDraft({ ...draft, maxOutputTokens: clampOutputTokens(draft.maxOutputTokens) })
                    }
                  />
                </label>

                <label className="form-field">
                  <span className="form-label">Structured Output Mode</span>
                  <select
                    className="select"
                    value={draft.structuredOutputMode}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        structuredOutputMode: e.target.value as AiStructuredOutputMode,
                      })
                    }
                  >
                    <option value="auto">Auto (Markdown + Safe Draft Extraction)</option>
                    <option value="jsonSchema">JSON Schema (with fallback)</option>
                    <option value="jsonObject">JSON Object (with fallback)</option>
                    <option value="promptOnly">Prompt-Only Markdown</option>
                  </select>
                </label>

                <label className="form-field">
                  <span className="form-label">Custom CA Bundle PEM Path (optional)</span>
                  <input
                    type="text"
                    className="input mono"
                    value={draft.caCertPath ?? ''}
                    onChange={(e) => setDraft({ ...draft, caCertPath: e.target.value || null })}
                    placeholder="Optional corporate root CA .pem path"
                  />
                </label>
              </div>

              <div className="toolbar-row">
                <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: '0.8rem' }}>
                  <input
                    type="checkbox"
                    checked={draft.isDefault}
                    onChange={(e) => setDraft({ ...draft, isDefault: e.target.checked })}
                  />
                  Default AI profile
                </label>
                <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: '0.8rem' }}>
                  <input
                    type="checkbox"
                    checked={draft.allowInsecureLanHttp}
                    onChange={(e) => setDraft({ ...draft, allowInsecureLanHttp: e.target.checked })}
                  />
                  Allow plaintext HTTP on private LAN / Tailscale (never permitted for Public Cloud)
                </label>
              </div>

              {/* Write-only API Key control */}
              {keyWillBeRemoved && (
                <p style={{ margin: 0, fontSize: '0.78rem', color: 'var(--wackops-warning-text)' }}>
                  The saved API key will be removed when you update this profile, because it belongs to{' '}
                  {originOf(selectedProfile.baseUrl)}. Enter a key for the new server if it needs one.
                </p>
              )}

              {draft.authMode.mode !== 'none' && (
                <div
                  style={{
                    padding: 10,
                    borderRadius: 6,
                    border: '1px solid var(--wackops-border-subtle)',
                    background: 'var(--wackops-bg-surface)',
                    display: 'flex',
                    flexDirection: 'column',
                    gap: 6,
                  }}
                >
                  <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
                    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: '0.8rem', fontWeight: 600 }}>
                      <KeyRound size={14} aria-hidden="true" />
                      API Key (write-only, stored in {KEY_STORE_NAME})
                    </span>
                    {selectedProfile?.hasApiKey && (
                      <span className="status-pill healthy mono">
                        Configured{selectedProfile.keyLast4 ? ` (••••${selectedProfile.keyLast4})` : ''}
                      </span>
                    )}
                  </div>

                  {selectedProfile?.hasApiKey && !replacingKey && !keyWillBeRemoved ? (
                    <div className="toolbar-row">
                      <button
                        type="button"
                        className="btn"
                        onClick={() => setReplacingKey(true)}
                      >
                        Replace API key
                      </button>
                      <button
                        type="button"
                        className="btn btn-quiet"
                        disabled={savingKey}
                        onClick={() => void handleClearApiKey()}
                      >
                        Clear API key
                      </button>
                    </div>
                  ) : (
                    <div className="toolbar-row">
                      <input
                        type="password"
                        className="input mono"
                        style={{ flex: 1, minWidth: 220 }}
                        autoComplete="off"
                        aria-label="API key"
                        value={apiKeyInput}
                        onChange={(e) =>
                          setTypedKey({ value: e.target.value, profileId: selectedId, origin: draftOrigin })
                        }
                        placeholder="Paste API key (cleared from memory immediately after save)"
                      />
                      {selectedProfile && !serverChanged && (
                        <button
                          type="button"
                          className="btn"
                          disabled={savingKey || !apiKeyInput.trim()}
                          onClick={() => void handleSaveApiKeyOnly()}
                        >
                          {savingKey ? 'Storing...' : 'Store key'}
                        </button>
                      )}
                      {replacingKey && !keyWillBeRemoved && (
                        <button
                          type="button"
                          className="btn btn-quiet"
                          onClick={() => {
                            setTypedKey(null);
                            setReplacingKey(false);
                          }}
                        >
                          Cancel
                        </button>
                      )}
                    </div>
                  )}
                </div>
              )}

              <div className="toolbar-row" style={{ justifyContent: 'space-between' }}>
                <div className="toolbar-row">
                  <button
                    type="button"
                    className="btn btn-action"
                    disabled={savingProfile}
                    onClick={() => void handleSaveProfile()}
                  >
                    <Save size={14} aria-hidden="true" />
                    {savingProfile ? 'Saving...' : selectedProfile ? 'Update profile' : 'Save profile'}
                  </button>
                  {selectedProfile && (
                    <button
                      type="button"
                      className="btn btn-ai"
                      disabled={testing || serverChanged}
                      title={serverChanged ? 'Save the profile to test the new server' : undefined}
                      onClick={() => void handleTestConnection()}
                    >
                      <BrainCircuit size={14} aria-hidden="true" />
                      {testing ? 'Testing...' : 'Test Connection'}
                    </button>
                  )}
                </div>
              </div>

              {profiles.length > 0 && !settings.enabled && (
                <div
                  className="state-banner info"
                  role="status"
                  style={{
                    fontSize: '0.8rem',
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: 10,
                    flexWrap: 'wrap',
                  }}
                >
                  <span style={{ flex: '1 1 260px', minWidth: 0 }}>
                    <strong>
                      {selectedProfile
                        ? 'AI profile saved, but AI Assistant is still disabled.'
                        : 'AI Assistant is currently disabled.'}
                    </strong>{' '}
                    Enable it to show AI triage tabs and Explain actions across the app.
                  </span>
                  <button
                    type="button"
                    className="btn btn-ai"
                    style={{ flexShrink: 0 }}
                    disabled={togglingEnabled}
                    onClick={() => void handleToggleEnabled(true)}
                  >
                    <BrainCircuit size={14} aria-hidden="true" />
                    {togglingEnabled ? 'Enabling...' : 'Enable AI Assistant now'}
                  </button>
                </div>
              )}

              {testResult && (
                <div
                  className={`state-banner ${testResult.state === 'live' ? 'info' : 'danger'}`}
                  role="status"
                  style={{ fontSize: '0.8rem' }}
                >
                  <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8 }}>
                    {testResult.state === 'live' ? (
                      <CheckCircle2 size={15} aria-hidden="true" style={{ marginTop: 2 }} />
                    ) : testResult.state === 'offline' ? (
                      <WifiOff size={15} aria-hidden="true" style={{ marginTop: 2 }} />
                    ) : (
                      <AlertTriangle size={15} aria-hidden="true" style={{ marginTop: 2 }} />
                    )}
                    <div>
                      <strong>{testResult.state === 'live' ? 'Connection verified' : `Test failed (${testResult.state})`}</strong>
                      {' · '}
                      <span className="tabular">{testResult.latencyMs}ms</span> - {testResult.message}
                    </div>
                  </div>
                </div>
              )}
            </div>
          </fieldset>

          {/* Per-Context Egress Policy Matrix */}
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
              <h3 style={{ margin: 0, fontSize: '0.88rem' }}>Per-Context Egress Policy</h3>
              <label style={{ fontSize: '0.79rem', display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                Default policy for new contexts
                <select
                  className="select"
                  value={settings.defaultContextPolicy}
                  onChange={(e) =>
                    void handleSaveSettingsPatch({
                      defaultContextPolicy: e.target.value as AiContextEgressPolicy,
                    })
                  }
                >
                  <option value="ask">Ask (review Context Manifest first)</option>
                  <option value="allow">Allow (sends right away, without a review)</option>
                  <option value="block">Block (no AI egress)</option>
                </select>
              </label>
            </div>

            {contexts.length > 0 && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                {contexts.map((ctx) => {
                  const entry = policyMap.get(ctx.id);
                  const currentPolicy = entry?.policy ?? settings.defaultContextPolicy;
                  return (
                    <div
                      key={ctx.id}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: 10,
                        flexWrap: 'wrap',
                        padding: '6px 10px',
                        borderRadius: 6,
                        background: 'var(--wackops-bg-sunken)',
                        fontSize: '0.8rem',
                      }}
                    >
                      <span className="mono" style={{ fontWeight: 600 }}>
                        {ctx.name}
                      </span>
                      <div className="segmented-group" role="group" aria-label={`AI egress policy for ${ctx.name}`}>
                        {(['allow', 'ask', 'block'] as const).map((pol) => (
                          <button
                            key={pol}
                            type="button"
                            className="segmented-btn"
                            aria-pressed={currentPolicy === pol}
                            onClick={async () => {
                              await getApi().setAiContextPolicy(
                                ctx.id,
                                pol,
                                entry?.scrubNetworkAndPiiOverride ?? null,
                              );
                              await onRefreshAiState();
                            }}
                          >
                            {pol[0]!.toUpperCase() + pol.slice(1)}
                          </button>
                        ))}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>

          {/* Always-on Redaction & Context Caps */}
          <div
            style={{
              padding: 10,
              borderRadius: 6,
              background: 'var(--wackops-bg-sunken)',
              display: 'flex',
              flexDirection: 'column',
              gap: 8,
              fontSize: '0.8rem',
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontWeight: 600 }}>
              <ShieldCheck size={15} aria-hidden="true" style={{ color: 'var(--wackops-healthy-icon)' }} />
              <span>Always-On Pre-Egress Redaction &amp; Context Bounds</span>
            </div>
            <p style={{ margin: 0, fontSize: '0.77rem', color: 'var(--wackops-ink-muted)' }}>
              Kubernetes Secret values, revealed Secrets, kubeconfig credentials, managedFields,
              last-applied-configuration, ConfigMap binaryData, Helm Secret manifests, JWTs, PEM/PGP private
              keys, vendor API keys, and Pod Exec transcripts are always blocked or scrubbed in Rust before any
              payload leaves your machine.
            </p>
            <div className="toolbar-row">
              <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                <input
                  type="checkbox"
                  checked={settings.scrubNetworkAndPii}
                  aria-describedby="ai-masking-note"
                  onChange={(e) =>
                    void handleSaveSettingsPatch({ scrubNetworkAndPii: e.target.checked })
                  }
                />
                Pseudonymize {PSEUDONYMIZED} in new requests
              </label>
            </div>
            <p id="ai-masking-note" style={{ margin: 0, fontSize: '0.77rem', color: 'var(--wackops-ink-muted)' }}>
              The AI server gets placeholders, and WackOps shows you the real values. {STILL_VISIBLE} are not
              masked. If a context is set to Ask, you can turn masking on or off for each
              request before you send it. If it is set to Allow, requests are sent right away with this setting.
            </p>
            <div className="toolbar-row">
              <label>
                Max context tokens
                <input
                  type="number"
                  className="input tabular"
                  style={{ width: 92, marginLeft: 6 }}
                  min={1024}
                  max={32768}
                  step={512}
                  value={maxTokensText}
                  onChange={(e) => setMaxTokensText(e.target.value)}
                  onBlur={() => {
                    const parsed = Number(maxTokensText);
                    const next = Number.isFinite(parsed)
                      ? Math.max(1024, Math.min(32768, Math.round(parsed)))
                      : settings.maxContextTokens;
                    setMaxTokensText(String(next));
                    if (next !== settings.maxContextTokens) {
                      void handleSaveSettingsPatch({ maxContextTokens: next });
                    }
                  }}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') (e.currentTarget as HTMLInputElement).blur();
                  }}
                />
              </label>
              <label>
                Default log tail lines
                <input
                  type="number"
                  className="input tabular"
                  style={{ width: 80, marginLeft: 6 }}
                  min={20}
                  max={400}
                  value={logLinesText}
                  onChange={(e) => setLogLinesText(e.target.value)}
                  onBlur={() => {
                    const parsed = Number(logLinesText);
                    const next = Number.isFinite(parsed)
                      ? Math.max(20, Math.min(400, Math.round(parsed)))
                      : settings.defaultLogTailLines;
                    setLogLinesText(String(next));
                    if (next !== settings.defaultLogTailLines) {
                      void handleSaveSettingsPatch({ defaultLogTailLines: next });
                    }
                  }}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') (e.currentTarget as HTMLInputElement).blur();
                  }}
                />
              </label>
              <label>
                Max events
                <input
                  type="number"
                  className="input tabular"
                  style={{ width: 72, marginLeft: 6 }}
                  min={5}
                  max={100}
                  value={maxEventsText}
                  onChange={(e) => setMaxEventsText(e.target.value)}
                  onBlur={() => {
                    const parsed = Number(maxEventsText);
                    const next = Number.isFinite(parsed)
                      ? Math.max(5, Math.min(100, Math.round(parsed)))
                      : settings.defaultMaxEvents;
                    setMaxEventsText(String(next));
                    if (next !== settings.defaultMaxEvents) {
                      void handleSaveSettingsPatch({ defaultMaxEvents: next });
                    }
                  }}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') (e.currentTarget as HTMLInputElement).blur();
                  }}
                />
              </label>
            </div>
            <label className="form-field">
              <span className="form-label">Extra custom secret prefixes to redact (comma-separated, min 3 chars)</span>
              <input
                type="text"
                className="input mono"
                value={extraPrefixesText}
                onChange={(e) => setExtraPrefixesText(e.target.value)}
                onBlur={() =>
                  void handleSaveSettingsPatch({
                    extraRedactedPrefixes: extraPrefixesText
                      .split(',')
                      .map((s) => s.trim())
                      .filter((s) => s.length >= 3),
                  })
                }
                placeholder="e.g. corp_tok_, internal_key_"
              />
            </label>
          </div>
        </div>
      )}
    </section>
  );
}
