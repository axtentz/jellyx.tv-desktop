import type {
  AuthResult,
  BaseItemDto,
  DeviceCapabilities,
  DirectStreamUrlOptions,
  GetLiveTvProgramsOptions,
  GetPlaybackInfoOptions,
  ImageUrlOptions,
  ItemsFilterOptions,
  JellyfinClient,
  JellyfinHttpError,
  JellyfinSystemInfo,
  JellyfinUserDto,
  LiveTvChannelDto,
  LiveTvProgramDto,
  MediaSegment,
  PlatformId,
  PlaybackInfoResponse,
  PlaybackProgressInfoDto,
  PlaybackStartInfoDto,
  PlaybackStopInfoDto,
  QuickConnectResult,
  RamTier,
  SyncPlayCommand,
  SyncPlayGroupInfo,
} from '@jellyx/jellyfin';
import { invokeRust, invokeRustSilently } from './tauriInvoke';

const DEFAULT_CLIENT_NAME = 'Jellyx Desktop';
const DEFAULT_APP_VERSION = '0.1.7';

const RAM_IMAGE_BUDGETS: Readonly<
  Record<RamTier, { readonly posterWidth: number; readonly posterQuality: number }>
> = {
  LOW: { posterWidth: 260, posterQuality: 80 },
  MEDIUM: { posterWidth: 340, posterQuality: 85 },
  HIGH: { posterWidth: 420, posterQuality: 90 },
};

function sanitizeHeaderValue(value: string): string {
  return value.replace(/["\r\n]/g, '').trim();
}

function normalizeBaseUrl(url: string): string {
  return url.trim().replace(/\/+$/, '');
}

function buildQueryString(
  params: Record<string, string | number | boolean | string[] | undefined>,
): string {
  const parts: string[] = [];
  const keys = Object.keys(params);
  for (let i = 0; i < keys.length; i += 1) {
    const key = keys[i];
    if (!key) continue;
    const val = params[key];
    if (val === undefined) continue;
    if (Array.isArray(val)) {
      if (val.length === 0) continue;
      parts.push(`${encodeURIComponent(key)}=${encodeURIComponent(val.join(','))}`);
    } else {
      parts.push(`${encodeURIComponent(key)}=${encodeURIComponent(String(val))}`);
    }
  }
  return parts.length > 0 ? `?${parts.join('&')}` : '';
}

export interface RustJellyfinProxyInit {
  baseUrl?: string;
  accessToken?: string;
  userId?: string;
  clientName?: string;
  deviceName?: string;
  deviceId?: string;
  version?: string;
  platformId?: PlatformId;
  ramTier?: RamTier;
}

export interface RustJellyfinProxy extends JellyfinClient {
  getCurrentUser(): Promise<JellyfinUserDto | null>;
  syncLocalState(patch: {
    baseUrl?: string;
    accessToken?: string | undefined;
    userId?: string | undefined;
    deviceId?: string;
    deviceName?: string;
    ramTier?: RamTier;
  }): void;
}

export function createRustJellyfinProxy(init: RustJellyfinProxyInit = {}): RustJellyfinProxy {
  let baseUrl = init.baseUrl ? normalizeBaseUrl(init.baseUrl) : '';
  let accessToken: string | undefined = init.accessToken;
  let userId: string | undefined = init.userId;
  const clientName = init.clientName ?? DEFAULT_CLIENT_NAME;
  let deviceName = init.deviceName ?? 'Jellyx Desktop';
  let deviceId = init.deviceId ?? 'desktop-pending';
  const version = init.version ?? DEFAULT_APP_VERSION;
  let ramTier: RamTier = init.ramTier ?? 'HIGH';
  let unauthorizedHandler: ((error: JellyfinHttpError) => void) | undefined;

  const requireBaseUrl = (): string => {
    if (!baseUrl) {
      throw new Error('Jellyfin baseUrl is not configured.');
    }
    return baseUrl;
  };

  const handlePossible401 = (err: unknown, skipUnauthorized = false): never => {
    if (
      !skipUnauthorized &&
      unauthorizedHandler &&
      err &&
      typeof err === 'object' &&
      (err as { status?: unknown }).status === 401
    ) {
      try {
        unauthorizedHandler(err as JellyfinHttpError);
      } catch {
        // Preserve original HTTP error.
      }
    }
    throw err;
  };

  const invokeJf = async <T>(
    command: string,
    args?: Record<string, unknown>,
    skipUnauthorized = false,
  ): Promise<T> => {
    try {
      return await invokeRust<T>(command, args);
    } catch (err) {
      return handlePossible401(err, skipUnauthorized);
    }
  };

  const syncLocalState: RustJellyfinProxy['syncLocalState'] = (patch) => {
    if (patch.baseUrl !== undefined) {
      baseUrl = patch.baseUrl ? normalizeBaseUrl(patch.baseUrl) : '';
    }
    if ('accessToken' in patch) {
      accessToken = patch.accessToken;
      if (accessToken === undefined && !('userId' in patch)) {
        userId = undefined;
      }
    }
    if ('userId' in patch) {
      userId = patch.userId;
    }
    if (patch.deviceId !== undefined) {
      deviceId = patch.deviceId;
    }
    if (patch.deviceName !== undefined) {
      deviceName = patch.deviceName;
    }
    if (patch.ramTier !== undefined) {
      ramTier = patch.ramTier;
    }
  };

  const proxy = {
    syncLocalState,

    getBaseUrl(): string {
      return baseUrl;
    },

    setBaseUrl(nextBaseUrl: string): void {
      baseUrl = normalizeBaseUrl(nextBaseUrl);
      invokeRustSilently('jf_set_base_url', { baseUrl });
    },

    getAccessToken(): string | undefined {
      return accessToken;
    },

    getUserId(): string | undefined {
      return userId;
    },

    setAuth(nextAccessToken: string | undefined, nextUserId?: string): void {
      accessToken = nextAccessToken;
      if (nextUserId !== undefined) {
        userId = nextUserId;
      } else if (nextAccessToken === undefined) {
        userId = undefined;
      }
      invokeRustSilently('jf_set_auth', {
        accessToken: accessToken ?? null,
        userId: userId ?? null,
      });
    },

    setUnauthorizedHandler(handler?: (error: JellyfinHttpError) => void): void {
      unauthorizedHandler = handler;
    },

    setPlatformProfile(
      _platformId: PlatformId,
      _capabilities?: DeviceCapabilities,
      nextRamTier?: RamTier,
    ): void {
      if (nextRamTier !== undefined) {
        ramTier = nextRamTier;
      }
    },

    buildAuthorizationHeader(): string {
      const parts = [
        `Client="${sanitizeHeaderValue(clientName)}"`,
        `Device="${sanitizeHeaderValue(deviceName)}"`,
        `DeviceId="${sanitizeHeaderValue(deviceId)}"`,
        `Version="${sanitizeHeaderValue(version)}"`,
      ];
      if (accessToken) {
        parts.push(`Token="${sanitizeHeaderValue(accessToken)}"`);
      }
      return `MediaBrowser ${parts.join(', ')}`;
    },

    // --- System & Authentication ---

    async getPublicSystemInfo(baseUrlOverride?: string): Promise<JellyfinSystemInfo> {
      return invokeJf<JellyfinSystemInfo>('jf_get_public_system_info', {
        baseUrlOverride: baseUrlOverride ?? null,
      });
    },

    async getCurrentUser(): Promise<JellyfinUserDto | null> {
      return invokeJf<JellyfinUserDto | null>('jf_get_current_user');
    },

    async authenticateByName(username: string, password: string): Promise<AuthResult> {
      const result = await invokeJf<AuthResult>(
        'jf_authenticate_by_name',
        { username, password },
        true,
      );
      if (result.AccessToken) {
        accessToken = result.AccessToken;
      }
      if (result.User?.Id) {
        userId = result.User.Id;
      }
      return result;
    },

    async isQuickConnectEnabled(): Promise<boolean> {
      return invokeJf<boolean>('jf_is_quick_connect_enabled');
    },

    async initiateQuickConnect(): Promise<QuickConnectResult> {
      return invokeJf<QuickConnectResult>('jf_initiate_quick_connect');
    },

    async getQuickConnectState(secret: string): Promise<QuickConnectResult> {
      return invokeJf<QuickConnectResult>('jf_get_quick_connect_state', { secret });
    },

    async authenticateWithQuickConnect(secret: string): Promise<AuthResult> {
      const result = await invokeJf<AuthResult>('jf_authenticate_with_quick_connect', {
        secret,
      });
      if (result.AccessToken) {
        accessToken = result.AccessToken;
      }
      if (result.User?.Id) {
        userId = result.User.Id;
      }
      return result;
    },

    async postCapabilities(): Promise<void> {
      if (!accessToken) return;
      await invokeJf<void>('jf_post_capabilities');
    },

    // --- Library & Discovery ---

    async getViews(userIdOverride?: string): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_views', {
        userIdOverride: userIdOverride ?? null,
      });
      return Array.isArray(items) ? items : [];
    },

    async getResumeItems(
      options: {
        userId?: string;
        limit?: number;
        includeItemTypes?: string[];
        fields?: string[];
      } = {},
    ): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_resume_items', { options });
      return Array.isArray(items) ? items : [];
    },

    async getNextUp(
      options: {
        userId?: string;
        seriesId?: string;
        limit?: number;
        enableResumable?: boolean;
        fields?: string[];
      } = {},
    ): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_next_up', { options });
      return Array.isArray(items) ? items : [];
    },

    async getLatestMedia(
      parentId?: string,
      options: { userId?: string; limit?: number; fields?: string[] } = {},
    ): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_latest_media', {
        options: {
          ...options,
          parentId,
        },
      });
      return Array.isArray(items) ? items : [];
    },

    async getGenres(options: { userId?: string; parentId?: string } = {}): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_genres', { options });
      return Array.isArray(items) ? items : [];
    },

    async getStudios(
      options: {
        userId?: string;
        parentId?: string;
        startIndex?: number;
        limit?: number;
        maxPages?: number;
      } = {},
    ): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_studios', { options });
      return Array.isArray(items) ? items : [];
    },

    async getSuggestions(
      options: {
        userId?: string;
        limit?: number;
        type?: string[];
        fields?: string[];
      } = {},
    ): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_suggestions', { options });
      return Array.isArray(items) ? items : [];
    },

    async getFavoriteItems(
      options: {
        userId?: string;
        limit?: number;
        includeItemTypes?: string[];
        fields?: string[];
      } = {},
    ): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_favorite_items', { options });
      return Array.isArray(items) ? items : [];
    },

    async getPerson(personId: string, userIdOverride?: string): Promise<BaseItemDto> {
      return invokeJf<BaseItemDto>('jf_get_person', {
        personId,
        userIdOverride: userIdOverride ?? null,
      });
    },

    async getPersonItems(
      personIds: string | string[],
      options: Omit<ItemsFilterOptions, 'personIds'> = {},
    ): Promise<BaseItemDto[]> {
      const ids = Array.isArray(personIds) ? personIds : [personIds];
      const items = await invokeJf<BaseItemDto[]>('jf_get_person_items', {
        options: {
          ...options,
          personIds: ids,
        },
      });
      return Array.isArray(items) ? items : [];
    },

    async searchItems(
      queryTerm: string,
      options: Omit<ItemsFilterOptions, 'searchTerm'> = {},
    ): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_search_items', {
        options: {
          ...options,
          searchTerm: queryTerm,
        },
      });
      return Array.isArray(items) ? items : [];
    },

    async getItemsByFilter(filter: ItemsFilterOptions = {}): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_items_by_filter', { filter });
      return Array.isArray(items) ? items : [];
    },

    async getQueryFilters(
      parentIdOrOptions?: string | { userId?: string; parentId?: string },
    ): Promise<{ Genres?: string[]; Tags?: string[]; OfficialRatings?: string[]; Years?: number[] }> {
      const parentId =
        typeof parentIdOrOptions === 'string'
          ? parentIdOrOptions
          : parentIdOrOptions?.parentId;
      return invokeJf('jf_get_query_filters', { parentId: parentId ?? null });
    },

    async getItem(itemId: string, userIdOverride?: string): Promise<BaseItemDto> {
      return invokeJf<BaseItemDto>('jf_get_item', {
        itemId,
        userIdOverride: userIdOverride ?? null,
      });
    },

    async getSeasons(seriesId: string, userIdOverride?: string): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_seasons', {
        seriesId,
        userIdOverride: userIdOverride ?? null,
      });
      return Array.isArray(items) ? items : [];
    },

    async getEpisodes(
      seriesId: string,
      seasonId?: string,
      options: {
        userId?: string;
        fields?: string[];
        startItemId?: string;
        limit?: number;
      } = {},
    ): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_episodes', {
        options: {
          ...options,
          seriesId,
          seasonId,
        },
      });
      return Array.isArray(items) ? items : [];
    },

    async getSimilarItems(
      itemId: string,
      limit = 12,
      userIdOverride?: string,
    ): Promise<BaseItemDto[]> {
      const items = await invokeJf<BaseItemDto[]>('jf_get_similar_items', {
        options: {
          itemId,
          limit,
          userId: userIdOverride,
        },
      });
      return Array.isArray(items) ? items : [];
    },

    async markPlayed(itemId: string, played = true, userIdOverride?: string): Promise<void> {
      await invokeJf<void>('jf_mark_played', {
        itemId,
        played,
        userIdOverride: userIdOverride ?? null,
      });
    },

    async setFavorite(itemId: string, favorite = true, userIdOverride?: string): Promise<void> {
      await invokeJf<void>('jf_set_favorite', {
        itemId,
        favorite,
        userIdOverride: userIdOverride ?? null,
      });
    },

    // --- Live TV & EPG ---

    async getLiveTvChannel(
      channelId: string,
      userIdOverride?: string,
    ): Promise<LiveTvChannelDto> {
      return invokeJf<LiveTvChannelDto>('jf_get_live_tv_channel', {
        channelId,
        userIdOverride: userIdOverride ?? null,
      });
    },

    async getLiveTvChannels(
      options: { userId?: string; fields?: string[]; sort?: boolean } = {},
    ): Promise<LiveTvChannelDto[]> {
      const items = await invokeJf<LiveTvChannelDto[]>('jf_get_live_tv_channels', { options });
      return Array.isArray(items) ? items : [];
    },

    async getLiveTvPrograms(
      options: GetLiveTvProgramsOptions = {},
    ): Promise<LiveTvProgramDto[]> {
      const serialized = {
        ...options,
        minEndDate:
          options.minEndDate instanceof Date
            ? options.minEndDate.toISOString()
            : options.minEndDate,
        maxStartDate:
          options.maxStartDate instanceof Date
            ? options.maxStartDate.toISOString()
            : options.maxStartDate,
      };
      const items = await invokeJf<LiveTvProgramDto[]>('jf_get_live_tv_programs', {
        options: serialized,
      });
      return Array.isArray(items) ? items : [];
    },

    async closeLiveStream(liveStreamId: string): Promise<void> {
      await invokeJf<void>('jf_close_live_stream', { liveStreamId });
    },

    // --- Playback & Media URLs ---

    async getPlaybackInfo(
      itemId: string,
      options: GetPlaybackInfoOptions = {},
    ): Promise<PlaybackInfoResponse> {
      return invokeJf<PlaybackInfoResponse>('jf_get_playback_info', {
        options: {
          ...options,
          itemId,
        },
      });
    },

    async reportPlaybackStart(info: PlaybackStartInfoDto): Promise<void> {
      await invokeJf<void>('jf_report_playback_start', { info });
    },

    async reportPlaybackProgress(info: PlaybackProgressInfoDto): Promise<void> {
      await invokeJf<void>('jf_report_playback_progress', { info });
    },

    async reportPlaybackStopped(info: PlaybackStopInfoDto): Promise<void> {
      await invokeJf<void>('jf_report_playback_stopped', { info });
    },

    getDirectStreamUrl(
      itemId: string,
      mediaSourceId: string,
      options: DirectStreamUrlOptions = {},
    ): string {
      const base = requireBaseUrl();
      const query = buildQueryString({
        Static: true,
        MediaSourceId: mediaSourceId,
        Container: options.container,
        PlaySessionId: options.playSessionId,
        LiveStreamId: options.liveStreamId,
        Tag: options.tag,
        api_key: accessToken,
      });
      return `${base}/Videos/${encodeURIComponent(itemId)}/stream${query}`;
    },

    getImageUrl(itemId: string, options: ImageUrlOptions = {}): string {
      const base = requireBaseUrl();
      const tier = options.ramTier ?? ramTier;
      const budget = RAM_IMAGE_BUDGETS[tier];
      const imageType = options.imageType ?? 'Primary';
      const maxWidth = options.maxWidth ?? options.fillWidth ?? budget.posterWidth;
      const quality = options.quality ?? budget.posterQuality;

      const query = buildQueryString({
        maxWidth,
        fillHeight: options.fillHeight,
        quality,
        format: options.format,
        tag: options.tag,
      });

      const imagePath =
        imageType === 'Backdrop' ? 'Backdrop/0' : encodeURIComponent(imageType);

      return `${base}/Items/${encodeURIComponent(itemId)}/Images/${imagePath}${query}`;
    },

    // --- Segments ---

    async getMediaSegments(itemId: string): Promise<MediaSegment[]> {
      try {
        const items = await invokeJf<MediaSegment[]>('jf_get_media_segments', { itemId });
        return Array.isArray(items) ? items : [];
      } catch {
        return [];
      }
    },

    async getIntroSkipperTimestamps(itemId: string): Promise<MediaSegment[]> {
      try {
        const items = await invokeJf<MediaSegment[]>('jf_get_intro_skipper_timestamps', {
          itemId,
        });
        return Array.isArray(items) ? items : [];
      } catch {
        return [];
      }
    },

    // --- SyncPlay ---

    async createSyncPlayGroup(groupName: string): Promise<void> {
      await invokeJf<void>('jf_syncplay_create_group', { groupName });
    },

    async joinSyncPlayGroup(groupId: string): Promise<void> {
      await invokeJf<void>('jf_syncplay_join_group', { groupId });
    },

    async leaveSyncPlayGroup(): Promise<void> {
      await invokeJf<void>('jf_syncplay_leave_group');
    },

    async listSyncPlayGroups(): Promise<SyncPlayGroupInfo[]> {
      try {
        const groups = await invokeJf<SyncPlayGroupInfo[]>('jf_syncplay_list_groups');
        return Array.isArray(groups) ? groups : [];
      } catch {
        return [];
      }
    },

    async sendSyncPlayCommand(command: SyncPlayCommand): Promise<void> {
      await invokeJf<void>('jf_syncplay_send_command', { command });
    },
  };

  return proxy as unknown as RustJellyfinProxy;
}
