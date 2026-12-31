import type { UnlistenFn } from '@tauri-apps/api/event';
import type {
  AuthResult,
  EnrichedRatingsRequest,
  RatingSummary,
  RatingsRepository,
  RottenTomatoesStatus,
  ServerRecord,
  SessionAlert,
  SessionEventManager,
  SetupRepository,
  SyncPlayEvent,
} from '@jellyx/jellyfin';
import type {
  DeepLinkIntent,
  KeyValueStore,
  LifecycleCallbacks,
  MagicRemoteCursorListener,
  PlatformAdapter,
  PlatformCapabilities,
  RemoteKeyAction,
} from '@jellyx/platform';
import type {
  UiLifecycleService,
  UiPreferencesService,
  UiSyncPlayService,
  UiTelemetryPlaybackErrorDetails,
  UiTelemetryReportResult,
  UiTelemetryService,
  UiTelemetryStatus,
  UserPreferences,
} from '@jellyx/ui';
import type { RustJellyfinProxy } from './rustJellyfinProxy';
import { invokeRust, invokeRustSilently, listenRust } from './tauriInvoke';

const RT_FRESH_THRESHOLD = 60;
const SYNCPLAY_TICKS_PER_MS = 10_000;

const DESKTOP_KEY_CODES: Readonly<Record<number, RemoteKeyAction>> = {
  37: 'LEFT',
  38: 'UP',
  39: 'RIGHT',
  40: 'DOWN',
  13: 'SELECT',
  27: 'BACK',
  8: 'BACK',
  32: 'PLAY_PAUSE',
  179: 'PLAY_PAUSE',
  415: 'PLAY',
  19: 'PAUSE',
  413: 'STOP',
  178: 'STOP',
  412: 'REWIND',
  417: 'FAST_FORWARD',
  33: 'CHANNEL_UP',
  34: 'CHANNEL_DOWN',
  73: 'INFO',
  457: 'INFO',
};

const DESKTOP_KEY_NAMES: Readonly<Record<string, RemoteKeyAction>> = {
  ArrowLeft: 'LEFT',
  ArrowUp: 'UP',
  ArrowRight: 'RIGHT',
  ArrowDown: 'DOWN',
  Enter: 'SELECT',
  NumpadEnter: 'SELECT',
  Escape: 'BACK',
  Backspace: 'BACK',
  ' ': 'PLAY_PAUSE',
  Space: 'PLAY_PAUSE',
  Spacebar: 'PLAY_PAUSE',
  MediaPlay: 'PLAY',
  MediaPause: 'PAUSE',
  MediaPlayPause: 'PLAY_PAUSE',
  MediaStop: 'STOP',
  MediaRewind: 'REWIND',
  MediaFastForward: 'FAST_FORWARD',
  MediaTrackPrevious: 'REWIND',
  MediaTrackNext: 'FAST_FORWARD',
  PageUp: 'CHANNEL_UP',
  PageDown: 'CHANNEL_DOWN',
  i: 'INFO',
  I: 'INFO',
  KeyI: 'INFO',
  f: 'NONE',
  F: 'NONE',
  F11: 'NONE',
  m: 'NONE',
  M: 'NONE',
};

function mapDesktopKey(keyCode: number, key?: string): RemoteKeyAction {
  if (typeof key === 'string' && key.length > 0) {
    const byName = DESKTOP_KEY_NAMES[key];
    if (byName !== undefined) {
      return byName;
    }
  }
  if (typeof keyCode === 'number' && keyCode > 0) {
    const byCode = DESKTOP_KEY_CODES[keyCode];
    if (byCode !== undefined) {
      return byCode;
    }
  }
  return 'NONE';
}

export interface RustPlatformAdapter extends PlatformAdapter {
  toggleFullscreen(): Promise<void>;
  setFullscreen(fullscreen: boolean): Promise<void>;
}

export function createRustStorage(): KeyValueStore {
  return {
    async get<T = unknown>(key: string): Promise<T | null> {
      const value = await invokeRust<T | null>('storage_get', { key });
      return value === undefined ? null : value;
    },
    async set<T = unknown>(key: string, value: T, ttlMs?: number): Promise<void> {
      await invokeRust<void>('storage_set', {
        key,
        value,
        ttlMs: ttlMs ?? null,
      });
    },
    async remove(key: string): Promise<void> {
      await invokeRust<void>('storage_remove', { key });
    },
    async clear(): Promise<void> {
      await invokeRust<void>('storage_clear');
    },
  };
}

export function createRustPlatformAdapter(initial?: {
  capabilities?: PlatformCapabilities;
  deviceId?: string;
  deviceName?: string;
}): RustPlatformAdapter {
  const storage = createRustStorage();

  return {
    id: 'browser',
    displayName: 'Jellyx.tv Desktop',

    async getCapabilities(): Promise<PlatformCapabilities> {
      const caps = await invokeRust<PlatformCapabilities>('os_get_capabilities').catch(
        () => initial?.capabilities,
      );
      if (caps) return caps;
      return {
        supportsDolbyVision: false,
        supportsHdr10Plus: false,
        supportsHdr10: true,
        supports4kHevcHw: true,
        isLowRamDevice: false,
        totalRamMb: 8192,
        supportsTrueHd: true,
        supportsDts: true,
        supportsAtmos: true,
        requiresMp4ForDolbyVision: false,
      };
    },

    async getDeviceId(): Promise<string> {
      return invokeRust<string>('os_get_device_id').catch(
        () => initial?.deviceId ?? 'jellyx-desktop',
      );
    },

    async getDeviceName(): Promise<string> {
      return invokeRust<string>('os_get_device_name').catch(
        () => initial?.deviceName ?? 'Jellyx.tv Desktop',
      );
    },

    mapKey: mapDesktopKey,

    async registerRemoteKeys() {
      return { registered: [], failed: [] };
    },

    parseDeepLink(_input?: unknown): DeepLinkIntent | null {
      return null;
    },

    async getLaunchDeepLink(): Promise<DeepLinkIntent | null> {
      return null;
    },

    createStorage(): KeyValueStore {
      return storage;
    },

    bindLifecycle(callbacks: LifecycleCallbacks): () => void {
      const cleanups: Array<() => void> = [];

      if (typeof document !== 'undefined') {
        const onVisibility = (): void => {
          if (document.visibilityState === 'hidden') {
            void callbacks.onSuspend?.();
          } else if (document.visibilityState === 'visible') {
            void callbacks.onResume?.(null);
          }
        };
        document.addEventListener('visibilitychange', onVisibility);
        cleanups.push(() =>
          document.removeEventListener('visibilitychange', onVisibility),
        );
      }

      if (typeof window !== 'undefined') {
        const onBeforeUnload = (): void => {
          void callbacks.onExit?.();
        };
        window.addEventListener('beforeunload', onBeforeUnload);
        cleanups.push(() => window.removeEventListener('beforeunload', onBeforeUnload));
      }

      return () => {
        for (let i = 0; i < cleanups.length; i += 1) {
          cleanups[i]?.();
        }
      };
    },

    async exitApp(): Promise<void> {
      await invokeRust<void>('os_exit_app');
    },

    async toggleFullscreen(): Promise<void> {
      await invokeRust<void>('os_toggle_fullscreen');
    },

    async setFullscreen(fullscreen: boolean): Promise<void> {
      await invokeRust<void>('os_set_fullscreen', { fullscreen });
    },

    onMagicRemoteCursorChange(listener: MagicRemoteCursorListener): () => void {
      listener(true);
      return () => undefined;
    },
  };
}

export function createRustSetupRepository(
  jellyfin: RustJellyfinProxy,
): SetupRepository {
  const syncFromServer = (server: ServerRecord | null): void => {
    if (!server) return;
    jellyfin.syncLocalState({
      baseUrl: server.activeAddress,
      accessToken: server.user?.accessToken,
      userId: server.user?.id,
    });
  };

  const repo = {
    async getServers(): Promise<ServerRecord[]> {
      const list = await invokeRust<ServerRecord[]>('setup_get_servers');
      return Array.isArray(list) ? list : [];
    },

    async getCurrentServerId(): Promise<string | null> {
      return invokeRust<string | null>('setup_get_current_server_id');
    },

    async getCurrentServer(): Promise<ServerRecord | null> {
      const server = await invokeRust<ServerRecord | null>('setup_get_current_server');
      syncFromServer(server);
      return server;
    },

    async setCurrentServer(serverId: string): Promise<ServerRecord | null> {
      const server = await invokeRust<ServerRecord | null>('setup_set_current_server', {
        serverId,
      });
      syncFromServer(server);
      return server;
    },

    async removeServer(serverId: string): Promise<void> {
      await invokeRust<void>('setup_remove_server', { serverId });
      const next = await invokeRust<ServerRecord | null>('setup_get_current_server').catch(
        () => null,
      );
      if (next) {
        syncFromServer(next);
      } else {
        jellyfin.syncLocalState({ accessToken: undefined, userId: undefined });
      }
    },

    async clearUserCredentials(serverId?: string): Promise<void> {
      await invokeRust<void>('setup_clear_user_credentials', {
        serverId: serverId ?? null,
      });
      jellyfin.syncLocalState({ accessToken: undefined, userId: undefined });
    },

    async seedDefaultServer(): Promise<boolean> {
      return invokeRust<boolean>('setup_seed_default_server');
    },

    async addServer(candidateUrls: string | string[]): Promise<ServerRecord> {
      const urls = Array.isArray(candidateUrls) ? candidateUrls : [candidateUrls];
      const server = await invokeRust<ServerRecord>('setup_add_server', {
        candidateUrls: urls,
      });
      syncFromServer(server);
      return server;
    },

    async connectWithFailover(serverId?: string): Promise<ServerRecord> {
      const server = await invokeRust<ServerRecord>('setup_connect_with_failover', {
        serverId: serverId ?? null,
      });
      syncFromServer(server);
      return server;
    },

    async login(username: string, password: string): Promise<ServerRecord> {
      const server = await invokeRust<ServerRecord>('setup_login', {
        username,
        password,
      });
      syncFromServer(server);
      return server;
    },

    async loginWithQuickConnect(secret: string): Promise<ServerRecord> {
      const server = await invokeRust<ServerRecord>('setup_login_quick_connect', {
        secret,
      });
      syncFromServer(server);
      return server;
    },

    async reconcileAuthResult(_auth: AuthResult): Promise<ServerRecord> {
      const server = await invokeRust<ServerRecord | null>('setup_get_current_server');
      if (!server) {
        throw new Error('No current server available after authentication.');
      }
      syncFromServer(server);
      return server;
    },
  };

  return repo as unknown as SetupRepository;
}

function clampPercentage(value: number): number {
  return Math.max(0, Math.min(100, Math.round(value)));
}

function computeRtStatus(percentage: number | null): RottenTomatoesStatus | null {
  if (percentage === null) return null;
  return percentage >= RT_FRESH_THRESHOLD ? 'FRESH' : 'ROTTEN';
}

export function createRustRatingsRepository(): RatingsRepository {
  const repo = {
    extractNativeRatings(
      communityRating?: number | null,
      criticRating?: number | null,
    ): RatingSummary {
      const imdbRating =
        typeof communityRating === 'number' && Number.isFinite(communityRating)
          ? communityRating
          : null;
      const rtCriticPercentage =
        typeof criticRating === 'number' && Number.isFinite(criticRating)
          ? clampPercentage(criticRating)
          : null;
      return {
        imdbRating,
        tmdbPercentage: null,
        rtCriticPercentage,
        rtCriticStatus: computeRtStatus(rtCriticPercentage),
        rtAudiencePercentage: null,
      };
    },

    async getEnrichedRatings(request: EnrichedRatingsRequest): Promise<RatingSummary> {
      return invokeRust<RatingSummary>('ratings_get_enriched', { request });
    },
  };

  return repo as unknown as RatingsRepository;
}

export interface RustSessionEventManagerHandle {
  readonly manager: SessionEventManager;
  readonly dispose: () => void;
}

export function createRustSessionEventManager(): RustSessionEventManagerHandle {
  const alertListeners = new Set<(event: SessionAlert) => void>();
  const syncPlayListeners = new Set<(event: SyncPlayEvent) => void>();
  let listening = false;
  let suspended = false;
  let disposed = false;
  let unlistenAlert: UnlistenFn | null = null;
  let unlistenSyncPlay: UnlistenFn | null = null;

  void listenRust<SessionAlert>('session:alert', (event) => {
    if (disposed || !event.payload) return;
    alertListeners.forEach((listener) => {
      listener(event.payload);
    });
  })
    .then((unlisten) => {
      if (disposed) {
        unlisten();
      } else {
        unlistenAlert = unlisten;
      }
    })
    .catch(() => undefined);

  void listenRust<SyncPlayEvent>('session:syncplay', (event) => {
    if (disposed || !event.payload) return;
    syncPlayListeners.forEach((listener) => {
      listener(event.payload);
    });
  })
    .then((unlisten) => {
      if (disposed) {
        unlisten();
      } else {
        unlistenSyncPlay = unlisten;
      }
    })
    .catch(() => undefined);

  const manager = {
    setCredentials(baseUrl: string, accessToken: string | undefined): void {
      invokeRustSilently('session_set_credentials', {
        baseUrl,
        accessToken: accessToken ?? null,
      });
    },

    setOnOpenHandler(_handler?: () => void): void {
      // Rust owns the WebSocket lifecycle and capability posting.
    },

    onAlert(listener: (event: SessionAlert) => void): () => void {
      alertListeners.add(listener);
      return () => {
        alertListeners.delete(listener);
      };
    },

    onSyncPlay(listener: (event: SyncPlayEvent) => void): () => void {
      syncPlayListeners.add(listener);
      return () => {
        syncPlayListeners.delete(listener);
      };
    },

    isListening(): boolean {
      return listening;
    },

    isSuspended(): boolean {
      return suspended;
    },

    getCurrentBackoffMs(): number {
      return 0;
    },

    start(): void {
      listening = true;
      suspended = false;
      invokeRustSilently('session_start');
    },

    stop(): void {
      listening = false;
      suspended = false;
      invokeRustSilently('session_stop');
    },

    suspend(): void {
      if (!listening || suspended) return;
      suspended = true;
      invokeRustSilently('session_suspend');
    },

    resume(): void {
      if (!listening || !suspended) return;
      suspended = false;
      invokeRustSilently('session_resume');
    },

    emitSessionRevoked(
      reason = 'Tu sesión fue cerrada o tu acceso fue restringido por un administrador.',
    ): void {
      const alert: SessionAlert = { kind: 'SessionRevoked', reason };
      alertListeners.forEach((listener) => {
        listener(alert);
      });
    },
  };

  return {
    manager: manager as unknown as SessionEventManager,
    dispose: () => {
      disposed = true;
      if (unlistenAlert) {
        unlistenAlert();
        unlistenAlert = null;
      }
      if (unlistenSyncPlay) {
        unlistenSyncPlay();
        unlistenSyncPlay = null;
      }
      alertListeners.clear();
      syncPlayListeners.clear();
    },
  };
}

export function createRustPreferencesService(): UiPreferencesService {
  return {
    async load(): Promise<Partial<UserPreferences>> {
      const prefs = await invokeRust<Partial<UserPreferences> | null>('prefs_load');
      return prefs && typeof prefs === 'object' ? prefs : {};
    },
    async save(patch: Partial<UserPreferences>): Promise<void> {
      await invokeRust<void>('prefs_save', { patch });
    },
  };
}

export function createRustSyncPlayService(
  jellyfin: RustJellyfinProxy,
): UiSyncPlayService {
  return {
    listGroups: () => jellyfin.listSyncPlayGroups(),
    createGroup: async (name: string) => {
      await jellyfin.createSyncPlayGroup(name);
      const groups = await jellyfin.listSyncPlayGroups().catch(() => []);
      return groups.find((g) => g.GroupName === name) ?? groups[0] ?? null;
    },
    joinGroup: async (groupId: string) => {
      await jellyfin.joinSyncPlayGroup(groupId);
      const groups = await jellyfin.listSyncPlayGroups().catch(() => []);
      return groups.find((g) => g.GroupId === groupId) ?? null;
    },
    leaveGroup: () => jellyfin.leaveSyncPlayGroup(),
    sendPause: () => jellyfin.sendSyncPlayCommand({ command: 'Pause' }),
    sendUnpause: () => jellyfin.sendSyncPlayCommand({ command: 'Unpause' }),
    sendSeek: (positionMs: number) =>
      jellyfin.sendSyncPlayCommand({
        command: 'Seek',
        positionTicks: Math.max(0, Math.round(positionMs * SYNCPLAY_TICKS_PER_MS)),
      }),
  };
}

export function createRustLifecycleService(
  platform: PlatformAdapter,
): UiLifecycleService {
  return {
    bind(callbacks): () => void {
      return platform.bindLifecycle(callbacks);
    },
  };
}

function normalizeTelemetryStatus(raw: unknown): UiTelemetryStatus {
  if (!raw || typeof raw !== 'object') {
    return { enabled: false };
  }
  const rec = raw as Record<string, unknown>;
  const endpoint =
    typeof rec.endpoint === 'string'
      ? rec.endpoint
      : typeof rec.endpointUrl === 'string'
        ? rec.endpointUrl
        : typeof rec.endpoint_url === 'string'
          ? rec.endpoint_url
          : null;
  const lastSentAt =
    typeof rec.lastSentAt === 'string'
      ? rec.lastSentAt
      : typeof rec.last_sent_at === 'string'
        ? rec.last_sent_at
        : null;
  const lastError =
    typeof rec.lastError === 'string'
      ? rec.lastError
      : typeof rec.last_error === 'string'
        ? rec.last_error
        : null;
  const queueSize =
    typeof rec.queueSize === 'number'
      ? rec.queueSize
      : typeof rec.queue_size === 'number'
        ? rec.queue_size
        : undefined;
  return {
    ...rec,
    enabled: Boolean(rec.enabled),
    endpoint,
    lastSentAt,
    lastError,
    queueSize,
  };
}

function normalizeTelemetryReportResult(raw: unknown): UiTelemetryReportResult {
  if (typeof raw === 'string') {
    return { ok: true, message: raw };
  }
  if (!raw || typeof raw !== 'object') {
    return { ok: true, message: 'Reporte debug enviado.' };
  }
  const rec = raw as Record<string, unknown>;
  const ok =
    typeof rec.ok === 'boolean'
      ? rec.ok
      : typeof rec.sent === 'boolean'
        ? rec.sent
        : typeof rec.success === 'boolean'
          ? rec.success
          : true;
  const message =
    typeof rec.message === 'string' && rec.message.trim().length > 0
      ? rec.message
      : typeof rec.status === 'string' && rec.status.trim().length > 0
        ? rec.status
        : ok
          ? 'Reporte debug enviado.'
          : 'No se pudo enviar el reporte debug.';
  return { ...rec, ok, message };
}

export function createRustTelemetryService(initialEnabled = false): UiTelemetryService {
  let enabled = initialEnabled;
  let currentUsername: string | null = null;

  return {
    isEnabled(): boolean {
      return enabled;
    },

    async getStatus(): Promise<UiTelemetryStatus> {
      try {
        const raw = await invokeRust<unknown>('telemetry_get_status');
        const status = normalizeTelemetryStatus(raw);
        enabled = status.enabled;
        return status;
      } catch (err) {
        return {
          enabled,
          lastError: err instanceof Error ? err.message : String(err),
        };
      }
    },

    async sendManualReport(note?: string): Promise<UiTelemetryReportResult> {
      try {
        const raw = await invokeRust<unknown>('telemetry_send_manual_report', {
          note: note ?? null,
        });
        return normalizeTelemetryReportResult(raw);
      } catch (err) {
        return {
          ok: false,
          message: err instanceof Error ? err.message : String(err),
        };
      }
    },

    notifyUserAuthenticated(username?: string): void {
      currentUsername = username?.trim() || null;
    },

    reportPlaybackError(details: UiTelemetryPlaybackErrorDetails): void {
      if (!enabled) return;
      invokeRustSilently('telemetry_report_error', {
        kind: 'playback_error',
        message: details.message,
        context: {
          itemId: details.itemId ?? null,
          itemKind: details.itemKind ?? null,
          sourceUrl: details.sourceUrl ?? null,
          engine: details.engine ?? null,
          username: currentUsername,
          ...(details.extra ?? {}),
        },
      });
    },

    reportError(
      error: string | Error,
      context?: Record<string, unknown>,
    ): void {
      if (!enabled) return;
      const message = error instanceof Error ? error.message : String(error);
      invokeRustSilently('telemetry_report_error', {
        kind: 'frontend_error',
        message,
        context: {
          username: currentUsername,
          stack: error instanceof Error ? error.stack ?? null : null,
          ...(context ?? {}),
        },
      });
    },
  };
}
