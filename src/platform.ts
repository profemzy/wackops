const agent = typeof navigator === 'undefined' ? '' : navigator.userAgent;

/** Where API keys are stored, as in "in ..." */
export const KEY_STORE_NAME = /Windows/.test(agent)
  ? 'Windows Credential Manager'
  : /Macintosh/.test(agent)
    ? 'macOS Keychain'
    : 'the system keyring';
