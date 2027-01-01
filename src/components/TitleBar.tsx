import { useEffect, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { PanelLeftClose, PanelLeftOpen } from 'lucide-react';
import { isTauriRuntime } from '@/api/client';
import { BrandMark } from '@/components/BrandMark';
import { IS_MAC, shortcut } from '@/platform';

import type { RequestState } from '@/types/ipc';

interface TitleBarProps {
  contextName?: string | null;
  connectionState?: RequestState | null;
  writeModeActive?: boolean;
  isDemo?: boolean;
  railCollapsed?: boolean;
  railForcedCompact?: boolean;
  onToggleRail?: () => void;
  zoomPercent?: number;
}

export function TitleBar({
  contextName,
  connectionState = null,
  writeModeActive = false,
  isDemo = false,
  railCollapsed = false,
  railForcedCompact = false,
  onToggleRail,
  zoomPercent = 100,
}: TitleBarProps) {
  const [maximized, setMaximized] = useState(false);
  const [fullscreen, setFullscreen] = useState(false);
  const isMacApp = IS_MAC && isTauriRuntime();

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let active = true;
    let unlisten: (() => void) | undefined;
    const win = getCurrentWindow();

    const syncMax = async () => {
      try {
        const isMax = await win.isMaximized();
        if (active) setMaximized(isMax);
        if (!IS_MAC) return;
        const isFull = await win.isFullscreen();
        if (active) setFullscreen(isFull);
      } catch {
        // ignore if window unavailable
      }
    };

    void syncMax();
    void win
      .onResized(() => {
        void syncMax();
      })
      .then((fn) => {
        if (active) unlisten = fn;
        else fn();
      })
      .catch(() => {});

    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  const handleMinimize = () => {
    if (!isTauriRuntime()) return;
    void getCurrentWindow().minimize().catch(() => {});
  };

  const handleToggleMaximize = async () => {
    if (!isTauriRuntime()) return;
    try {
      const win = getCurrentWindow();
      await win.toggleMaximize();
      setMaximized(await win.isMaximized());
    } catch {
      // ignore
    }
  };

  const handleClose = () => {
    if (!isTauriRuntime()) return;
    void getCurrentWindow().close().catch(() => {});
  };

  return (
    <div
      className={`titlebar${writeModeActive ? ' write-armed' : ''}${isMacApp && !fullscreen ? ' native-controls' : ''}`}
      // The window buttons of macOS do not zoom with the page, so the bar around them must not either
      style={isMacApp ? { zoom: 100 / zoomPercent } : undefined}
      data-tauri-drag-region=""
      role="region"
      aria-label="Window title bar"
    >
      {onToggleRail && (
        <button
          type="button"
          className="titlebar-rail-btn"
          disabled={railForcedCompact}
          aria-controls="primary-nav-rail"
          aria-label={
            railForcedCompact
              ? 'Sidebar auto-folded on narrow window'
              : railCollapsed
                ? `Expand sidebar (${shortcut('Ctrl+B')})`
                : `Fold sidebar (${shortcut('Ctrl+B')})`
          }
          aria-expanded={!railCollapsed && !railForcedCompact}
          title={
            railForcedCompact
              ? 'Sidebar auto-folded on narrow window'
              : railCollapsed
                ? `Expand sidebar (${shortcut('Ctrl+B')})`
                : `Fold sidebar (${shortcut('Ctrl+B')})`
          }
          onMouseDown={(e) => e.stopPropagation()}
          onClick={onToggleRail}
        >
          {railCollapsed || railForcedCompact ? (
            <PanelLeftOpen size={16} aria-hidden="true" />
          ) : (
            <PanelLeftClose size={16} aria-hidden="true" />
          )}
        </button>
      )}
      <div className="titlebar-brand" data-tauri-drag-region="">
        <BrandMark size={22} />
        <span className="titlebar-name" data-tauri-drag-region="">
          WackOps
        </span>
        <span className="titlebar-sep" aria-hidden="true" data-tauri-drag-region="">
          |
        </span>
        <span className="titlebar-sub" data-tauri-drag-region="">
          Kubernetes &amp; AI Operations
        </span>
        {contextName && (
          <span
            className={`titlebar-ctx mono${
              connectionState === 'live'
                ? ' live'
                : connectionState === 'offline' || connectionState === 'error'
                  ? ' offline'
                  : ''
            }`}
            data-tauri-drag-region=""
          >
            {connectionState === 'live'
              ? `LIVE · ${contextName}`
              : connectionState === 'offline' || connectionState === 'error'
                ? `OFFLINE · ${contextName}`
                : contextName}
          </span>
        )}
        {isDemo && (
          <span className="titlebar-pill demo" data-tauri-drag-region="">
            Demo Fixture
          </span>
        )}
      </div>

      <div className="titlebar-spacer" data-tauri-drag-region="" />

      {!isMacApp && (
        <div className="titlebar-controls" role="group" aria-label="Window controls">
          <button
            type="button"
            className="titlebar-btn"
            aria-label="Minimize window"
            title="Minimize"
            onMouseDown={(e) => e.stopPropagation()}
            onClick={handleMinimize}
          >
            <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
              <rect x="1" y="6" width="10" height="1.2" fill="currentColor" />
            </svg>
          </button>

          <button
            type="button"
            className="titlebar-btn"
            aria-label={maximized ? 'Restore window' : 'Maximize window'}
            title={maximized ? 'Restore' : 'Maximize'}
            onMouseDown={(e) => e.stopPropagation()}
            onClick={() => void handleToggleMaximize()}
          >
            {maximized ? (
              <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
                <path
                  d="M3.5 3.5V1.5h7v7h-2M1.5 3.5h7v7h-7z"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.2"
                />
              </svg>
            ) : (
              <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
                <rect
                  x="1.5"
                  y="1.5"
                  width="9"
                  height="9"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.2"
                />
              </svg>
            )}
          </button>

          <button
            type="button"
            className="titlebar-btn close"
            aria-label="Close window"
            title="Close"
            onMouseDown={(e) => e.stopPropagation()}
            onClick={handleClose}
          >
            <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
              <path
                d="M2 2l8 8M10 2l-8 8"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.35"
                strokeLinecap="round"
              />
            </svg>
          </button>
        </div>
      )}
    </div>
  );
}
