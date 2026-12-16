"use client";

import { ReactNode, useEffect, useRef } from "react";

export function Panel({
  children,
  className = "",
  id,
  ariaLabel,
}: {
  children: ReactNode;
  className?: string;
  id?: string;
  ariaLabel?: string;
}) {
  return (
    <section className={`panel ${className}`} id={id} aria-label={ariaLabel}>
      {children}
    </section>
  );
}

export function PanelHead({
  eyebrow,
  title,
  actions,
  level = 2,
}: {
  eyebrow?: string;
  title: ReactNode;
  actions?: ReactNode;
  level?: 2 | 3 | 4;
}) {
  const Heading = (`h${level}` as const);
  return (
    <div className="panel-head">
      <div>
        {eyebrow ? <p className="eyebrow">{eyebrow}</p> : null}
        <Heading>{title}</Heading>
      </div>
      {actions ? <div className="panel-actions">{actions}</div> : null}
    </div>
  );
}

/** Card with a heading + body; the shared "one fact per card" unit used by every screen. */
export function Card({
  eyebrow,
  title,
  value,
  detail,
  actions,
  tone = "",
  as = "section",
}: {
  eyebrow?: string;
  title: ReactNode;
  value?: ReactNode;
  detail?: ReactNode;
  actions?: ReactNode;
  tone?: "warn" | "bad" | "";
  as?: "section" | "article" | "div";
}) {
  const Tag = as;
  return (
    <Tag className={`card ${tone}`}>
      {eyebrow ? <p className="eyebrow">{eyebrow}</p> : null}
      <h3>{title}</h3>
      {value !== undefined && value !== null ? <p className="card-value">{value}</p> : null}
      {detail ? <div className="card-detail">{detail}</div> : null}
      {actions ? <div className="card-actions">{actions}</div> : null}
    </Tag>
  );
}

export function Field({ label, hint, children }: { label: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <label className="field">
      <span>{label}</span>
      {children}
      {hint ? <small>{hint}</small> : null}
    </label>
  );
}

export function Modal({
  title,
  children,
  onClose,
}: {
  title: string;
  children: ReactNode;
  onClose: () => void;
}) {
  const ref = useRef<HTMLElement | null>(null);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
        return;
      }
      if (event.key !== "Tab" || !ref.current) return;
      const focusable = ref.current.querySelectorAll<HTMLElement>(
        "button, [href], input, select, textarea, [tabindex]:not([tabindex='-1'])",
      );
      if (!focusable.length) return;
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", onKey);
    ref.current?.querySelector<HTMLElement>("input, textarea, select, button")?.focus();
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  return (
    <div className="modal-backdrop">
      <section className="modal" role="dialog" aria-modal="true" aria-label={title} ref={ref}>
        <div className="row">
          <h2>{title}</h2>
          <button className="icon" onClick={onClose} aria-label="Đóng">
            ×
          </button>
        </div>
        {children}
      </section>
    </div>
  );
}
