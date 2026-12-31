import { render } from 'solid-js/web';
import { JellyxSmartTvApp } from '@jellyx/ui';
import '../../../jellyx-smarttv/packages/ui/src/styles/theme.css';
import './desktop.css';
import { bootstrapDesktopServices } from './ipc/rustServices';

async function mountDesktopApp(): Promise<void> {
  const rootEl = document.getElementById('root');
  if (!rootEl) return;

  const boot = await bootstrapDesktopServices();

  render(
    () => (
      <JellyxSmartTvApp
        services={boot.services}
        initialRoute={boot.initialRoute}
      />
    ),
    rootEl,
  );
}

void mountDesktopApp();
