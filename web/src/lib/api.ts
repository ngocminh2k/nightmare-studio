"use client";

import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";

/** Same-origin proxy path to the FastAPI service (see `web/src/app/api/[...path]/route.ts`). */
export function apiPath(path = ""): string {
  return `/api/${path.replace(/^\/+/, "")}`;
}

export class ApiError extends Error {
  status: number;

  constructor(message: string, status: number) {
    super(message);
    this.status = status;
    this.name = "ApiError";
  }
}

async function readError(response: Response): Promise<string> {
  const body = (await response.json().catch(() => ({}))) as { detail?: unknown };
  if (typeof body.detail === "string") return body.detail;
  if (Array.isArray(body.detail)) return JSON.stringify(body.detail);
  return `Yêu cầu thất bại (HTTP ${response.status})`;
}

export async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(apiPath(path), {
    ...init,
    headers: { "content-type": "application/json", ...(init?.headers ?? {}) },
    cache: "no-store",
  });
  if (!response.ok) throw new ApiError(await readError(response), response.status);
  return (await response.json()) as T;
}

/** Multipart upload: the browser must set the boundary itself, so no JSON header here. */
export async function upload<T>(path: string, body: FormData): Promise<T> {
  const response = await fetch(apiPath(path), { method: "POST", body });
  if (!response.ok) throw new ApiError(await readError(response), response.status);
  return (await response.json()) as T;
}

export type Resource<T> = {
  data: T | undefined;
  error: string;
  loading: boolean;
  loadedAt: string;
  refresh: () => Promise<void>;
};

/**
 * One fetch-and-refresh hook for server data (UI spec U-1): no ad-hoc per-field state.
 * `pollMs` implements U-3 (5s monitor, 30s control, no polling for analytics).
 */
export function useResource<T>(path: string | null, options: { pollMs?: number } = {}): Resource<T> {
  const { pollMs } = options;
  const [data, setData] = useState<T>();
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(Boolean(path));
  const [loadedAt, setLoadedAt] = useState("");
  const mounted = useRef(true);
  const currentPath = useRef(path);

  const refresh = useCallback(async () => {
    const target = currentPath.current;
    if (!target) {
      setLoading(false);
      return;
    }
    try {
      const value = await request<T>(target);
      if (!mounted.current || currentPath.current !== target) return;
      setData(value);
      setError("");
      setLoadedAt(new Date().toISOString());
    } catch (reason) {
      if (!mounted.current || currentPath.current !== target) return;
      setError(reason instanceof Error ? reason.message : "Không gọi được API");
    } finally {
      if (mounted.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    mounted.current = true;
    currentPath.current = path;
    let active = true;
    void Promise.resolve().then(() => {
      if (!active || !mounted.current) return;
      setLoading(Boolean(path));
      setData(undefined);
      void refresh();
    });
    if (!pollMs || !path) {
      return () => {
        active = false;
        mounted.current = false;
      };
    }
    const timer = setInterval(() => void refresh(), pollMs);
    return () => {
      active = false;
      mounted.current = false;
      clearInterval(timer);
    };
  }, [path, pollMs, refresh]);

  return { data, error, loading, loadedAt, refresh };
}

export function messageOf(reason: unknown, fallback = "Không rõ lỗi"): string {
  return reason instanceof Error ? reason.message : fallback;
}

/**
 * Reads a query parameter after mount. Kept out of `useSearchParams` so a client view
 * can be rendered without a Suspense boundary and without an SSR/client mismatch.
 */
export function useQueryParam(name: string): string {
  return useSyncExternalStore(
    (onStoreChange) => {
      window.addEventListener("popstate", onStoreChange);
      return () => window.removeEventListener("popstate", onStoreChange);
    },
    () => new URLSearchParams(window.location.search).get(name) ?? "",
    () => "",
  );
}
