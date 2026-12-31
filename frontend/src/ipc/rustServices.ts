import type { RamTier, ServerRecord } from '@jellyx/jellyfin';
import type { PlatformCapabilities } from '@jellyx/platform';
import type { AppRoute, UiServices, UserPreferences } from '@jellyx/ui';
import { createRustJellyfinProxy } from './rustJellyfinProxy';
import {
  createRustLifecycleService,
  createRustPlatformAdapter,
  createRustPreferencesService,
  createRustRatingsRepository,
  createRustSessionEventManager,
  createRustSetupRepository,
  createRustSyncPlayService,
  createRustTelemetryService,
} from './rustPlatformProxy';
import { createRustPlayerProxy } from './rustPlayerProxy';
import { invokeRust } from './tauriInvoke';

const SYNCPLAY_TICKS_PER_MS = 10_000;

export interface AppBootstrapPayload {
  readonly initialRoute?: AppRoute;
  readonly initialPreferences?: Partial<UserPreferences>;
  readonly capabilities?: PlatformCapabilities;
  readonly deviceId?: string;
  readonly deviceName?: string;
  readonly ramTier?: RamTier;
  readonly currentServer?: ServerRecord | null;
  readonly baseUrl?: string;
  readonly accessToken?: string;
  readonly userId?: string;
}

export interface BootstrappedDesktopServices {
  readonly services: UiServices;
  readonly initialRoute: AppRoute;
  readonly initialPreferences: Partial<UserPreferences>;
  readonly dispose: () => void;
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== 'object') return false;
  const tagName = (target as { tagName?: string }).tagName;
  if (!tagName) return false;
  const upper = tagName.toUpperCase();
  if (upper === 'TEXTAREA' || upper === 'SELECT') return true;
  if (upper === 'INPUT') {
    const type = ((target as { type?: string }).type ?? 'text').toLowerCase();
    return type === 'text' || type === 'password' || type === 'url' || type === 'search';
  }
  return false;
}

export async function bootstrapDesktopServices(): Promise<BootstrappedDesktopServices> {
  const boot = await invokeRust<AppBootstrapPayload>('app_bootstrap').catch(
    (): AppBootstrapPayload => ({ initialRoute: { name: 'setup' } }),
  );

  const server = boot.currentServer ?? null;
  const jellyfin = createRustJellyfinProxy({
    baseUrl: boot.baseUrl ?? server?.activeAddress ?? undefined,
    accessToken: boot.accessToken ?? server?.user?.accessToken ?? undefined,
    userId: boot.userId ?? server?.user?.id ?? undefined,
    deviceId: boot.deviceId,
    deviceName: boot.deviceName,
    ramTier: boot.ramTier ?? 'HIGH',
  });

  const platform = createRustPlatformAdapter({
    capabilities: boot.capabilities,
    deviceId: boot.deviceId,
    deviceName: boot.deviceName,
  });

  const setup = createRustSetupRepository(jellyfin);
  const ratings = createRustRatingsRepository();
  const player = createRustPlayerProxy();
  const sessionHandle = createRustSessionEventManager();
  const preferences = createRustPreferencesService();
  const lifecycle = createRustLifecycleService(platform);
  const syncPlay = createRustSyncPlayService(jellyfin);
  const initialTelemetry = await invokeRust<{ enabled?: boolean }>('telemetry_get_status').catch(
    () => null,
  );
  const telemetry = createRustTelemetryService(Boolean(initialTelemetry?.enabled));

  const unsubscribeSyncPlay = sessionHandle.manager.onSyncPlay((event) => {
    if (event.kind !== 'Command') return;
    const cmd = event.command.trim().toLowerCase();
    const targetMs =
      event.positionTicks !== null && Number.isFinite(event.positionTicks)
        ? Math.max(0, Math.round(event.positionTicks / SYNCPLAY_TICKS_PER_MS))
        : null;

    if (cmd === 'pause') {
      if (targetMs !== null) {
        void player.seekTo(targetMs);
      }
      void player.pause();
    } else if (cmd === 'unpause' || cmd === 'play') {
      if (targetMs !== null) {
        void player.seekTo(targetMs);
      }
      void player.play();
    } else if (cmd === 'seek') {
      if (targetMs !== null) {
        void player.seekTo(targetMs);
      }
    }
  });

  // Desktop global shortcuts that do not conflict with PlayerScreen's own bindings.
  const onDesktopKeyDown = (event: KeyboardEvent): void => {
    if (event.key === 'F11') {
      event.preventDefault();
      void platform.toggleFullscreen().catch(() => undefined);
      return;
    }

    if (isEditableTarget(event.target)) {
      return;
    }

    const inPlayerView =
      typeof document !== 'undefined' &&
      document.querySelector('.jx-player-root') !== null;
    if (inPlayerView) {
      // PlayerScreen already handles F (fullscreen) and M (mute) while playing.
      return;
    }

    if ((event.key === 'f' || event.key === 'F') && !event.ctrlKey && !event.metaKey && !event.altKey) {
      event.preventDefault();
      void platform.toggleFullscreen().catch(() => undefined);
      return;
    }

    if ((event.key === 'm' || event.key === 'M') && !event.ctrlKey && !event.metaKey && !event.altKey) {
      event.preventDefault();
      const nextMuted = !player.getSnapshot().isMuted;
      player.setMuted?.(nextMuted);
    }
  };

  if (typeof window !== 'undefined') {
    window.addEventListener('keydown', onDesktopKeyDown);
  }

  const services: UiServices = {
    platform,
    jellyfin,
    setup,
    ratings,
    player,
    session: sessionHandle.manager,
    lifecycle,
    syncPlay,
    preferences,
    telemetry,
  };

  return {
    services,
    initialRoute: boot.initialRoute ?? { name: 'setup' },
    initialPreferences: boot.initialPreferences ?? {},
    dispose: () => {
      if (typeof window !== 'undefined') {
        window.removeEventListener('keydown', onDesktopKeyDown);
      }
      unsubscribeSyncPlay();
      sessionHandle.dispose();
      void player.dispose();
    },
  };
}
