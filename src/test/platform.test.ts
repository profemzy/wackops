import { afterEach, expect, it, vi } from 'vitest';

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

it.each([
  ['Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36', 'Windows Credential Manager'],
  ['Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15', 'macOS Keychain'],
  ['Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15', 'the system keyring'],
])('names the key store for %s', async (userAgent, name) => {
  vi.stubGlobal('navigator', { userAgent });
  vi.resetModules();
  expect((await import('@/platform')).KEY_STORE_NAME).toBe(name);
});

it.each([
  ['Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15', ['⌘K', '⇧⌘M', '⌘+', '⌘Enter']],
  ['Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15', ['Ctrl+K', 'Ctrl+Shift+M', 'Ctrl++', 'Ctrl+Enter']],
])('names shortcuts for %s', async (userAgent, names) => {
  vi.stubGlobal('navigator', { userAgent });
  vi.resetModules();
  const { shortcut } = await import('@/platform');
  expect(['Ctrl+K', 'Ctrl+Shift+M', 'Ctrl++', 'Ctrl+Enter'].map(shortcut)).toEqual(names);
});
