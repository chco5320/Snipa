import type { Settings } from './types';

/** Apply theme + accent from settings to this webview's root element. */
export function applyTheme(settings: Pick<Settings, 'theme' | 'accent'>, systemDark: boolean): void {
  const root = document.documentElement;
  const light = settings.theme === 'light' || (settings.theme === 'system' && !systemDark);
  if (light) root.dataset.theme = 'light';
  else delete root.dataset.theme;
  root.style.setProperty('--accent', settings.accent);
}
