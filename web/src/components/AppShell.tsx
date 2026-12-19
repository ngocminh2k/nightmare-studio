"use client";

import Link from "next/link";
import { usePathname, useRouter } from "next/navigation";
import { ReactNode, useEffect } from "react";

import { useResource } from "../lib/api";
import type { Providers } from "../lib/types";
import { StateBadge } from "./ui/State";

export const routes = [
  { href: "/", label: "Control", hint: "Tạo tập mới · tổng quan" },
  { href: "/studio", label: "Agent Runtime", hint: "Mode B · Orchestrator ACP" },
  { href: "/monitor", label: "Monitor", hint: "Tiến trình realtime" },
  { href: "/review", label: "Review", hint: "Hậu kiểm + góp ý" },
  { href: "/bible", label: "Bible", hint: "Lore · nhân vật · art direction" },
  { href: "/library", label: "Library", hint: "Thư viện asset dùng chung" },
  { href: "/schedule", label: "Schedule", hint: "Tới hạn · đã đăng · kế hoạch" },
  { href: "/analytics", label: "Analytics", hint: "Metrics · đối thủ · quyết định" },
  { href: "/settings", label: "Settings", hint: "Provider · credit · ngân sách" },
];

export function AppShell({ children }: { children: ReactNode }) {
  const pathname = usePathname();
  const router = useRouter();
  const providers = useResource<Providers>("providers", { pollMs: 30_000 });

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      const target = event.target as HTMLElement | null;
      if (target && ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName)) return;
      if (event.key === "m") router.push("/monitor");
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [router]);

  const media = providers.data?.media;
  const llm = providers.data?.llm;
  const apiOnline = !providers.error && Boolean(providers.data);

  return (
    <div className="app-shell">
      <a className="skip" href="#main">
        Tới nội dung chính
      </a>
      <header className="app-header">
        <div className="brand">
          <p className="eyebrow">Nightmare Studio</p>
          <h1>Agent dựng tập, người xem lại.</h1>
        </div>
        <div className="header-status">
          <StateBadge tone={apiOnline ? "ok" : "bad"}>
            {apiOnline ? "API studio hoạt động" : "API studio không phản hồi"}
          </StateBadge>
          <span className="header-meta">
            Media: {media?.mode ?? "chưa rõ"} · LLM: {llm?.mode ?? "chưa rõ"}
          </span>
        </div>
      </header>
      <nav className="route-nav" aria-label="Các màn hình">
        {routes.map((route) => {
          const active = route.href === "/" ? pathname === "/" : pathname.startsWith(route.href);
          return (
            <Link key={route.href} href={route.href} aria-current={active ? "page" : undefined} title={route.hint}>
              {route.label}
            </Link>
          );
        })}
      </nav>
      <main id="main">{children}</main>
    </div>
  );
}
