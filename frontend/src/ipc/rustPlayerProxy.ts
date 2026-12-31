import type { UnlistenFn } from '@tauri-apps/api/event';
import type {
  PlaybackRequest,
  PlayerController,
  PlayerControllerSnapshot,
  SubtitleRenderPreference,
} from '@jellyx/ui';
import { invokeRust, invokeRustSilently, listenRust } from './tauriInvoke';

function createInitialSnapshot(): PlayerControllerSnapshot {
  return {
    state: 'IDLE',
    isPlaying: false,
    isBuffering: false,
    isLiveTv: false,
    positionMs: 0,
    durationMs: 0,
    bufferedMs: 0,
    volume: 1,
    isMuted: false,
    playbackRate: 1,
    activeAudioTrackIndex: null,
    activeSubtitleTrackIndex: null,
    audioTracks: [],
    subtitleTracks: [],
    activeSubtitleCue: null,
    activeSegment: null,
    liveChannelEpg: null,
    telemetry: {
      engine: 'LIBMPV_DESKTOP',
      codecVideo: null,
      codecAudio: null,
      resolution: null,
      fps: null,
      audioChannels: null,
      container: null,
      videoBitrateBps: null,
      audioBitrateBps: null,
      bandwidthEstimateBps: null,
      droppedFrames: 0,
      decodedFrames: 0,
      bufferAheadSec: 0,
      liveLatencySec: null,
      isDirectPlay: true,
      subtitleRenderMode: 'NATIVE_TEXT',
      hdrMode: null,
      ramTier: 'HIGH',
      reconnectCount: 0,
    },
    errorMessage: null,
    isBlockedByConcurrentLimit: false,
  };
}

export function createRustPlayerProxy(): PlayerController {
  let snapshot: PlayerControllerSnapshot = createInitialSnapshot();
  const listeners = new Set<(next: PlayerControllerSnapshot) => void>();
  const activityListeners = new Set<() => void>();
  const floatingListeners = new Set<(active: boolean) => void>();
  let floatingMiniPlayer = false;
  let unlistenSnapshot: UnlistenFn | null = null;
  let unlistenSurfaceClick: UnlistenFn | null = null;
  let unlistenSurfaceActivity: UnlistenFn | null = null;
  let unlistenFloatingChanged: UnlistenFn | null = null;
  let unlistenFloatingExit: UnlistenFn | null = null;
  let disposed = false;

  const notify = (next: PlayerControllerSnapshot): void => {
    snapshot = next;
    listeners.forEach((listener) => {
      listener(snapshot);
    });
  };

  const notifySurfaceActivity = (): void => {
    if (disposed) return;
    activityListeners.forEach((listener) => {
      listener();
    });
  };

  const notifyFloatingChanged = (active: boolean): void => {
    floatingMiniPlayer = active;
    if (disposed) return;
    floatingListeners.forEach((listener) => {
      listener(active);
    });
  };

  const applyPatch = (patch: Partial<PlayerControllerSnapshot>): void => {
    notify({ ...snapshot, ...patch });
  };

  // Hydrate initial snapshot and bind live updates from Rust libmpv engine.
  void invokeRust<PlayerControllerSnapshot>('mpv_get_snapshot')
    .then((initial) => {
      if (!disposed && initial && typeof initial === 'object') {
        notify(initial);
      }
    })
    .catch(() => undefined);

  void listenRust<PlayerControllerSnapshot>('player:snapshot', (event) => {
    if (!disposed && event.payload && typeof event.payload === 'object') {
      notify(event.payload);
    }
  })
    .then((unlisten) => {
      if (disposed) {
        unlisten();
      } else {
        unlistenSnapshot = unlisten;
      }
    })
    .catch(() => undefined);

  void listenRust<null>('player:surface-click', () => {
    if (!disposed) {
      notifySurfaceActivity();
      invokeRustSilently('mpv_toggle_play_pause');
    }
  })
    .then((unlisten) => {
      if (disposed) {
        unlisten();
      } else {
        unlistenSurfaceClick = unlisten;
      }
    })
    .catch(() => undefined);

  void listenRust<null>('player:surface-activity', () => {
    if (!disposed) {
      notifySurfaceActivity();
    }
  })
    .then((unlisten) => {
      if (disposed) {
        unlisten();
      } else {
        unlistenSurfaceActivity = unlisten;
      }
    })
    .catch(() => undefined);

  void invokeRust<boolean>('os_is_floating_mini_player')
    .then((active) => {
      if (!disposed && typeof active === 'boolean') {
        notifyFloatingChanged(active);
      }
    })
    .catch(() => undefined);

  void listenRust<boolean | { active?: boolean; enabled?: boolean }>(
    'window:floating-changed',
    (event) => {
      if (disposed) return;
      const payload = event.payload;
      const active =
        typeof payload === 'boolean'
          ? payload
          : typeof payload?.active === 'boolean'
            ? payload.active
            : typeof payload?.enabled === 'boolean'
              ? payload.enabled
              : false;
      notifyFloatingChanged(active);
    },
  )
    .then((unlisten) => {
      if (disposed) {
        unlisten();
      } else {
        unlistenFloatingChanged = unlisten;
      }
    })
    .catch(() => undefined);

  void listenRust<null>('window:floating-exit-requested', () => {
    if (disposed) return;
    void invokeRust<boolean>('os_set_floating_mini_player', { enabled: false })
      .then((res) => {
        notifyFloatingChanged(typeof res === 'boolean' ? res : false);
      })
      .catch(() => {
        notifyFloatingChanged(false);
      });
  })
    .then((unlisten) => {
      if (disposed) {
        unlisten();
      } else {
        unlistenFloatingExit = unlisten;
      }
    })
    .catch(() => undefined);

  return {
    getSnapshot(): PlayerControllerSnapshot {
      return snapshot;
    },

    subscribe(listener: (next: PlayerControllerSnapshot) => void): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },

    // Native libmpv renders directly behind the transparent WebView surface.
    attachSurface(_element: HTMLElement | HTMLVideoElement | null): void {
      // No-op on desktop.
    },

    attachSubtitleCanvas(_canvas: HTMLCanvasElement | null): void {
      // No-op on desktop (ASS/SSA/PGS rendered natively by libmpv).
    },

    async load(request: PlaybackRequest): Promise<void> {
      try {
        await invokeRust<void>('mpv_load', { request });
      } catch (err) {
        applyPatch({
          state: 'ERROR',
          isPlaying: false,
          isBuffering: false,
          errorMessage: err instanceof Error ? err.message : String(err),
        });
        throw err;
      }
    },

    async play(): Promise<void> {
      await invokeRust<void>('mpv_play');
    },

    async pause(): Promise<void> {
      await invokeRust<void>('mpv_pause');
    },

    async togglePlayPause(): Promise<void> {
      await invokeRust<void>('mpv_toggle_play_pause');
    },

    async stop(): Promise<void> {
      await invokeRust<void>('mpv_stop');
    },

    async seekTo(positionMs: number): Promise<void> {
      await invokeRust<void>('mpv_seek_to', {
        positionMs: Math.max(0, Math.round(positionMs)),
      });
    },

    async seekBy(deltaMs: number): Promise<void> {
      await invokeRust<void>('mpv_seek_by', {
        deltaMs: Math.round(deltaMs),
      });
    },

    async selectAudioTrack(index: number): Promise<void> {
      await invokeRust<void>('mpv_select_audio_track', { index });
    },

    async selectSubtitleTrack(index: number | null): Promise<void> {
      await invokeRust<void>('mpv_select_subtitle_track', { index });
    },

    setMuted(muted: boolean): void {
      applyPatch({ isMuted: muted });
      invokeRustSilently('mpv_set_muted', { muted });
    },

    setVolume(volume: number): void {
      const clamped = Math.max(0, Math.min(1, volume));
      applyPatch({ volume: clamped });
      invokeRustSilently('mpv_set_volume', { volume: clamped });
    },

    setPlaybackRate(rate: number): void {
      const clamped = Math.max(0.25, Math.min(4, rate));
      applyPatch({ playbackRate: clamped });
      invokeRustSilently('mpv_set_playback_rate', { rate: clamped });
    },

    async setZoomMode(mode: 'contain' | 'fill' | 'zoom219'): Promise<void> {
      await invokeRust<void>('mpv_set_zoom_mode', { mode });
    },

    async toggleFullscreen(): Promise<void> {
      await invokeRust<void>('os_toggle_fullscreen');
    },

    setSubtitleRenderPreference(_mode: SubtitleRenderPreference): void {
      // Handled natively by libmpv on desktop.
    },

    async skipActiveSegment(): Promise<void> {
      await invokeRust<void>('mpv_skip_active_segment');
    },

    async suspend(): Promise<void> {
      await invokeRust<void>('mpv_suspend');
    },

    async forceStop(reason?: string): Promise<void> {
      await invokeRust<void>('mpv_force_stop', { reason: reason ?? null });
    },

    resetConcurrentBlock(): void {
      applyPatch({ isBlockedByConcurrentLimit: false, errorMessage: null });
      invokeRustSilently('mpv_reset_concurrent_block');
    },

    setOsdLayout(mode: 'hidden' | 'docked' | 'collapsed', controlsHeight?: number): void {
      invokeRustSilently('os_set_player_layout', {
        mode,
        controlsHeight: controlsHeight ?? null,
      });
    },

    onSurfaceActivity(listener: () => void): () => void {
      activityListeners.add(listener);
      return () => {
        activityListeners.delete(listener);
      };
    },

    async setFloatingMiniPlayer(enabled: boolean): Promise<boolean> {
      try {
        const res = await invokeRust<boolean>('os_set_floating_mini_player', {
          enabled,
        });
        const next = typeof res === 'boolean' ? res : enabled;
        notifyFloatingChanged(next);
        return next;
      } catch {
        notifyFloatingChanged(false);
        return false;
      }
    },

    isFloatingMiniPlayer(): boolean {
      return floatingMiniPlayer;
    },

    onFloatingMiniPlayerChange(listener: (active: boolean) => void): () => void {
      floatingListeners.add(listener);
      return () => {
        floatingListeners.delete(listener);
      };
    },

    startWindowDrag(): void {
      invokeRustSilently('os_start_dragging');
    },

    async dispose(): Promise<void> {
      disposed = true;
      if (unlistenSnapshot) {
        unlistenSnapshot();
        unlistenSnapshot = null;
      }
      if (unlistenSurfaceClick) {
        unlistenSurfaceClick();
        unlistenSurfaceClick = null;
      }
      if (unlistenSurfaceActivity) {
        unlistenSurfaceActivity();
        unlistenSurfaceActivity = null;
      }
      if (unlistenFloatingChanged) {
        unlistenFloatingChanged();
        unlistenFloatingChanged = null;
      }
      if (unlistenFloatingExit) {
        unlistenFloatingExit();
        unlistenFloatingExit = null;
      }
      floatingListeners.clear();
      activityListeners.clear();
      listeners.clear();
      await invokeRust<void>('mpv_dispose').catch(() => undefined);
    },
  };
}
