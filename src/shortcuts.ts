// App-wide keyboard shortcuts: Cmd on macOS, Ctrl everywhere else.

export const isMac =
  typeof navigator !== "undefined" &&
  /Mac|iPhone|iPad/.test((navigator as { userAgentData?: { platform?: string } }).userAgentData?.platform ?? navigator.platform ?? navigator.userAgent);

/** The shortcut's modifier is down, and no other modifier but Shift. */
export const hasMod = (e: KeyboardEvent | React.KeyboardEvent) =>
  (isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey) && !e.altKey;

/** "⌘K" on a Mac, "Ctrl+K" elsewhere. */
export const keyLabel = (key: string) => (isMac ? `⌘${key.toUpperCase()}` : `Ctrl+${key.toUpperCase()}`);
