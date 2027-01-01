const agent = typeof navigator === 'undefined' ? '' : navigator.userAgent;

export const IS_MAC = /Macintosh/.test(agent);

/** Where API keys are stored, as in "in ..." */
export const KEY_STORE_NAME = /Windows/.test(agent)
  ? 'Windows Credential Manager'
  : IS_MAC
    ? 'macOS Keychain'
    : 'the system keyring';

/** How this system writes a shortcut such as "Ctrl+Shift+M". On a Mac, Cmd takes the place of Ctrl. */
export function shortcut(keys: string): string {
  if (!IS_MAC) return keys;
  return keys.replace('Ctrl+Shift+', '⇧⌘').replace('Ctrl+', '⌘');
}
