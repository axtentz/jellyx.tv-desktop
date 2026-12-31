import { invoke } from '@tauri-apps/api/core';
import { listen, type EventCallback, type UnlistenFn } from '@tauri-apps/api/event';
import { JellyfinHttpError } from '@jellyx/jellyfin';

interface RustHttpErrorPayload {
  readonly status: number;
  readonly statusText?: string;
  readonly status_text?: string;
  readonly url?: string;
  readonly body?: string;
  readonly message?: string;
}

function tryParseJson(raw: string): unknown {
  const trimmed = raw.trim();
  if (!trimmed.startsWith('{')) return null;
  try {
    return JSON.parse(trimmed) as unknown;
  } catch {
    return null;
  }
}

function toHttpError(candidate: unknown): JellyfinHttpError | null {
  if (!candidate || typeof candidate !== 'object') return null;
  const rec = candidate as Partial<RustHttpErrorPayload>;
  if (typeof rec.status !== 'number' || !Number.isFinite(rec.status) || rec.status < 100) {
    return null;
  }
  const statusText =
    typeof rec.statusText === 'string'
      ? rec.statusText
      : typeof rec.status_text === 'string'
        ? rec.status_text
        : '';
  const url = typeof rec.url === 'string' ? rec.url : '';
  const body =
    typeof rec.body === 'string'
      ? rec.body
      : typeof rec.message === 'string'
        ? rec.message
        : '';
  return new JellyfinHttpError(rec.status, statusText, url, body);
}

export function normalizeIpcError(error: unknown): Error {
  if (error instanceof JellyfinHttpError) {
    return error;
  }

  const directHttp = toHttpError(error);
  if (directHttp) {
    return directHttp;
  }

  if (typeof error === 'string') {
    const parsed = tryParseJson(error);
    const parsedHttp = toHttpError(parsed);
    if (parsedHttp) {
      return parsedHttp;
    }
    if (parsed && typeof parsed === 'object' && 'message' in parsed) {
      const msg = (parsed as { message?: unknown }).message;
      if (typeof msg === 'string' && msg.length > 0) {
        return new Error(msg);
      }
    }
    return new Error(error);
  }

  if (error instanceof Error) {
    const parsed = tryParseJson(error.message);
    const parsedHttp = toHttpError(parsed);
    if (parsedHttp) {
      return parsedHttp;
    }
    return error;
  }

  if (error && typeof error === 'object' && 'message' in error) {
    const msg = (error as { message?: unknown }).message;
    if (typeof msg === 'string') {
      const parsedHttp = toHttpError(tryParseJson(msg));
      if (parsedHttp) {
        return parsedHttp;
      }
      return new Error(msg);
    }
  }

  return new Error(String(error));
}

export async function invokeRust<T>(
  command: string,
  args?: Record<string, unknown>,
): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (error) {
    throw normalizeIpcError(error);
  }
}

export function invokeRustSilently(
  command: string,
  args?: Record<string, unknown>,
): void {
  void invoke<unknown>(command, args).catch(() => undefined);
}

export async function listenRust<T>(
  event: string,
  handler: EventCallback<T>,
): Promise<UnlistenFn> {
  return listen<T>(event, handler);
}
