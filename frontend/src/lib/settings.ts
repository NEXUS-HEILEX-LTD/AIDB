// Dashboard settings, kept in this browser's localStorage and shared by every page.
//
// - apiEndpoint: the AIDB server's origin, such as http://localhost:8080. Empty means the
//   origin this UI is served from. A server on another origin must allow this UI's origin
//   (AIDB_CORS_ORIGINS or --cors-origin).
// - autoRefresh / refreshInterval: how often live views (dashboard, audit log, status)
//   poll the server.
// - theme: the colour theme.

import { useEffect, useState } from 'react';

export type ThemeMode = 'dark' | 'light' | 'system';

export interface AppSettings {
  theme: ThemeMode;
  autoRefresh: boolean;
  refreshInterval: number;
  apiEndpoint: string;
}

const STORAGE_KEY = 'aidb-settings';
const CHANGE_EVENT = 'aidb-settings-changed';

export const DEFAULT_SETTINGS: AppSettings = {
  theme: 'dark',
  autoRefresh: true,
  refreshInterval: 5000,
  apiEndpoint: '',
};

export function loadSettings(): AppSettings {
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    if (!saved) return { ...DEFAULT_SETTINGS };
    const parsed = { ...DEFAULT_SETTINGS, ...JSON.parse(saved) } as AppSettings;
    // Older versions stored the page's own origin (or localhost:8080) as the default
    if (
      parsed.apiEndpoint === 'http://localhost:8080' ||
      (typeof window !== 'undefined' && parsed.apiEndpoint === window.location.origin)
    ) {
      parsed.apiEndpoint = '';
    }
    return parsed;
  } catch {
    return { ...DEFAULT_SETTINGS };
  }
}

export function saveSettings(settings: AppSettings): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(settings));
  } catch {
    // Storage blocked: the settings last until the page closes
  }
  window.dispatchEvent(new Event(CHANGE_EVENT));
}

/** The current settings, updated whenever any page saves them */
export function useSettings(): AppSettings {
  const [settings, setSettings] = useState<AppSettings>(loadSettings);
  useEffect(() => {
    const reload = () => setSettings(loadSettings());
    window.addEventListener(CHANGE_EVENT, reload);
    window.addEventListener('storage', reload);
    return () => {
      window.removeEventListener(CHANGE_EVENT, reload);
      window.removeEventListener('storage', reload);
    };
  }, []);
  return settings;
}

/** A react-query refetchInterval: the configured interval, or off when auto refresh is off */
export function useRefreshInterval(): number | false {
  const settings = useSettings();
  return settings.autoRefresh ? settings.refreshInterval : false;
}
