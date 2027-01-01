import { cleanup, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

const win = {
  fullscreen: false,
  isFullscreen: async () => win.fullscreen,
  isMaximized: async () => false,
  onResized: async () => () => {},
};
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => win }));

const MAC = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15';
const WINDOWS = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36';

async function renderOn(userAgent: string) {
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue(userAgent);
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  vi.resetModules();
  const { TitleBar } = await import('@/components/TitleBar');
  const { container } = render(<TitleBar zoomPercent={200} onToggleRail={() => {}} />);
  return container.querySelector<HTMLElement>('.titlebar')!;
}

afterEach(() => {
  cleanup();
  win.fullscreen = false;
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.resetModules();
});

it('leaves the window buttons to macOS and keeps the bar at their size when zoomed', async () => {
  const bar = await renderOn(MAC);
  expect(screen.queryByRole('button', { name: 'Close window' })).toBeNull();
  expect(screen.getByRole('button', { name: 'Fold sidebar (⌘B)' })).toBeInTheDocument();
  expect(bar).toHaveClass('native-controls');
  expect(bar.style.zoom).toBe('0.5');
});

it('uses the space of the window buttons in full screen, where macOS hides them', async () => {
  win.fullscreen = true;
  const bar = await renderOn(MAC);
  await waitFor(() => expect(bar).not.toHaveClass('native-controls'));
  expect(screen.queryByRole('button', { name: 'Close window' })).toBeNull();
});

it('draws its own window buttons elsewhere', async () => {
  const bar = await renderOn(WINDOWS);
  expect(screen.getByRole('button', { name: 'Close window' })).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Fold sidebar (Ctrl+B)' })).toBeInTheDocument();
  expect(bar).not.toHaveClass('native-controls');
  expect(bar.style.zoom).toBeFalsy();
});
