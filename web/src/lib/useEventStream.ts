"use client";

import { useEffect, useRef, useState } from "react";

import { apiPath } from "./api";
import type { Job, JobEvent } from "./types";

export type StreamStatus = "connecting" | "open" | "closed" | "unsupported";

export type EventStream = {
  status: StreamStatus;
  jobs: Job[];
  logs: JobEvent[];
  frames: number;
  error: string;
  clearLogs: () => void;
};

/**
 * Subscribes to `GET /api/events` (SSE over `job_events` + `jobs`).
 *
 * Reconnect is left to the browser: the server sets `id:` on every log frame, so a
 * reconnecting EventSource sends `Last-Event-ID` and resumes without gaps. Replayed
 * rows are de-duplicated by `seq`.
 */
export function useEventStream(options: { maxLogs?: number; episodeId?: string | null } = {}): EventStream {
  const { maxLogs = 300, episodeId = null } = options;
  const [status, setStatus] = useState<StreamStatus>(() =>
    typeof window !== "undefined" && typeof window.EventSource === "undefined" ? "unsupported" : "connecting",
  );
  const [jobs, setJobs] = useState<Job[]>([]);
  const [logs, setLogs] = useState<JobEvent[]>([]);
  const [frames, setFrames] = useState(0);
  const [error, setError] = useState("");
  const seen = useRef<Set<number>>(new Set());

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.EventSource === "undefined") {
      return;
    }
    let closed = false;
    seen.current = new Set();
    queueMicrotask(() => {
      if (closed) return;
      setLogs([]);
      setStatus("connecting");
    });
    const query = episodeId ? `?episode_id=${encodeURIComponent(episodeId)}` : "";
    const source = new EventSource(apiPath(`events${query}`));

    const onHello = (event: MessageEvent<string>) => {
      setStatus("open");
      setError("");
      setFrames((value) => value + 1);
      try {
        const payload = JSON.parse(event.data) as { poll_seconds?: number };
        if (!payload.poll_seconds) setError("Luồng sự kiện trả về dữ liệu không đúng dạng.");
      } catch {
        setError("Không đọc được khung hello từ /api/events.");
      }
    };

    const onJobs = (event: MessageEvent<string>) => {
      setFrames((value) => value + 1);
      try {
        const payload = JSON.parse(event.data) as { jobs?: Job[] };
        setJobs(Array.isArray(payload.jobs) ? payload.jobs : []);
      } catch {
        setError("Không đọc được khung jobs từ /api/events.");
      }
    };

    const onLog = (event: MessageEvent<string>) => {
      setFrames((value) => value + 1);
      try {
        const entry = JSON.parse(event.data) as JobEvent;
        if (typeof entry.seq === "number" && seen.current.has(entry.seq)) return;
        if (typeof entry.seq === "number") seen.current.add(entry.seq);
        setLogs((previous) => [...previous, entry].slice(-maxLogs));
      } catch {
        setError("Không đọc được một dòng log từ /api/events.");
      }
    };

    const onError = () => {
      setStatus("closed");
      setError("Mất kết nối tới /api/events — trình duyệt sẽ tự thử lại.");
    };

    source.addEventListener("hello", onHello as EventListener);
    source.addEventListener("jobs", onJobs as EventListener);
    source.addEventListener("log", onLog as EventListener);
    source.addEventListener("error", onError);

    return () => {
      closed = true;
      source.removeEventListener("hello", onHello as EventListener);
      source.removeEventListener("jobs", onJobs as EventListener);
      source.removeEventListener("log", onLog as EventListener);
      source.removeEventListener("error", onError);
      source.close();
      setStatus("closed");
    };
  }, [episodeId, maxLogs]);

  return { status, jobs, logs, frames, error, clearLogs: () => setLogs([]) };
}
