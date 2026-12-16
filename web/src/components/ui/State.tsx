"use client";

import { ReactNode } from "react";

import { labelFor, Tone, toneForLevel, toneForStatus } from "../../lib/format";
import type { Unavailable } from "../../lib/types";

const icons: Record<Tone, string> = { ok: "✓", warn: "▲", bad: "✕", idle: "•" };

/** Status chip: an icon plus text, never colour alone (UI spec U-6 / A11Y-2). */
export function StateBadge({ tone = "idle", children }: { tone?: Tone; children: ReactNode }) {
  return (
    <span className={`badge ${tone}`}>
      <span aria-hidden="true">{icons[tone]}</span>
      <span>{children}</span>
    </span>
  );
}

export function StatusBadge({ status, label }: { status: string | null | undefined; label?: string }) {
  return <StateBadge tone={toneForStatus(status)}>{label ?? labelFor(status)}</StateBadge>;
}

export function LevelBadge({ level }: { level: string }) {
  return <StateBadge tone={toneForLevel(level)}>{level}</StateBadge>;
}

/**
 * Explicit empty state. Every route that has no real data must render one of these
 * with the root cause and what would produce data — never a placeholder number.
 */
export function EmptyState({
  title,
  reason,
  nextStep,
  children,
}: {
  title: string;
  reason?: string;
  nextStep?: string;
  children?: ReactNode;
}) {
  return (
    <div className="empty-state" role="status">
      <p className="eyebrow">Chưa có dữ liệu</p>
      <h4>{title}</h4>
      <p>{reason ? `Chưa có dữ liệu — ${reason}` : "Chưa có dữ liệu."}</p>
      {nextStep ? <p className="caution">Để có dữ liệu: {nextStep}</p> : null}
      {children}
    </div>
  );
}

/** Renders an API block that reports `state: "unavailable" | "empty"` as an empty state. */
export function UnavailableBlock({
  label,
  block,
  nextStep,
}: {
  label: string;
  block: Unavailable | undefined;
  nextStep?: string;
}) {
  if (!block) {
    return <EmptyState title={label} reason="API không trả về khối dữ liệu này." />;
  }
  return (
    <EmptyState
      title={label}
      reason={block.detail ?? "API báo khối dữ liệu này chưa có nguồn."}
      nextStep={nextStep ?? block.next_step}
    />
  );
}

export function ErrorNote({ message }: { message: string }) {
  if (!message) return null;
  return (
    <p className="notice error" role="alert">
      {message}
    </p>
  );
}
