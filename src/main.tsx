import { lazy, StrictMode, Suspense } from 'react';
import { createRoot } from 'react-dom/client';
import './theme/base.css';
import { viewParams } from './lib/ipc';

// One bundle, many windows: each webview window picks its view from `?view=`.
const views = {
  island: lazy(() => import('./windows/IslandBar')),
  'quick-context': lazy(() => import('./windows/QuickContext')),
  chat: lazy(() => import('./windows/AgentChatPanel')),
  harness: lazy(() => import('./windows/HarnessWindow')),
  dialog: lazy(() => import('./windows/DialogWindow')),
  editor: lazy(() => import('./windows/ClassicEditor')),
  settings: lazy(() => import('./windows/SettingsModal')),
  toast: lazy(() => import('./windows/SnipToast')),
  pin: lazy(() => import('./windows/PinWindow')),
} as const;

const { view } = viewParams();
const View = views[view as keyof typeof views] ?? views.island;
document.documentElement.dataset.view = view;

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Suspense fallback={null}>
      <View />
    </Suspense>
  </StrictMode>,
);
