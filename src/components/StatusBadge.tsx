import {
  AlertTriangle,
  CheckCircle2,
  CircleDot,
  ClockAlert,
  FileQuestion,
  Info,
  Loader2,
  OctagonAlert,
  RefreshCw,
  ShieldBan,
  Sparkles,
  WifiOff,
} from 'lucide-react';
import type { HealthStatus, RequestState } from '@/types/ipc';

interface HealthBadgeProps {
  health: HealthStatus | 'hygiene';
  label: string;
  title?: string;
}

export function HealthBadge({ health, label, title }: HealthBadgeProps) {
  const Icon =
    health === 'healthy'
      ? CheckCircle2
      : health === 'warning'
        ? AlertTriangle
        : health === 'danger'
          ? OctagonAlert
          : health === 'hygiene'
            ? Sparkles
            : health === 'info'
              ? Info
              : CircleDot;

  return (
    <span className={`status-pill ${health}`} title={title}>
      <Icon size={13} aria-hidden="true" />
      <span>{label}</span>
    </span>
  );
}

interface RequestStatePillProps {
  state: RequestState;
  lastContactAt?: string | null;
}

export function RequestStatePill({ state, lastContactAt }: RequestStatePillProps) {
  const map: Record<RequestState, { cls: string; label: string; Icon: typeof CheckCircle2 }> = {
    idle: { cls: 'stale', label: 'Idle', Icon: CircleDot },
    loading: { cls: 'info', label: 'Loading', Icon: Loader2 },
    live: { cls: 'healthy', label: 'Verified', Icon: CheckCircle2 },
    refreshing: { cls: 'info', label: 'Refreshing', Icon: RefreshCw },
    stale: { cls: 'stale', label: 'Stale cache', Icon: ClockAlert },
    offline: { cls: 'danger', label: 'Offline', Icon: WifiOff },
    unauthorized: { cls: 'warning', label: 'No access', Icon: ShieldBan },
    not_found: { cls: 'warning', label: 'Not found', Icon: FileQuestion },
    error: { cls: 'danger', label: 'Sync error', Icon: OctagonAlert },
  };
  const cfg = map[state];
  const Icon = cfg.Icon;
  const suffix =
    (state === 'live' || state === 'stale') && lastContactAt
      ? ` · ${new Date(lastContactAt).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false })}`
      : '';

  return (
    <span
      className={`status-pill ${cfg.cls}`}
      title={
        lastContactAt
          ? state === 'live'
            ? `Last verified against Kubernetes API at ${new Date(lastContactAt).toLocaleString()}`
            : `Last successful contact: ${new Date(lastContactAt).toLocaleString()}`
          : undefined
      }
    >
      <Icon size={13} aria-hidden="true" />
      <span>
        {cfg.label}
        {suffix}
      </span>
    </span>
  );
}
