"use client";

import { useEffect, useState } from "react";

import { messageOf, request, useResource } from "../lib/api";
import { stamp } from "../lib/format";
import type { EditableSettingsConfig, SettingsPayload } from "../lib/types";
import { KeyValue } from "./ui/DataTable";
import { Field, Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, StateBadge } from "./ui/State";

/** Settings (`/settings`): live editable studio configuration for Mode A (Flow) + Mode B (GPU) + Mode C (Gemini) + Schedule + Kill Switch. */
export function SettingsView() {
  const settings = useResource<SettingsPayload>("settings", { pollMs: 30_000 });
  const data = settings.data;

  const [form, setForm] = useState<EditableSettingsConfig | null>(null);
  const [saving, setSaving] = useState(false);
  const [saveMsg, setSaveMsg] = useState("");
  const [saveErr, setSaveErr] = useState("");
  const [togglingKill, setTogglingKill] = useState(false);

  useEffect(() => {
    if (data?.editable_config && !form) {
      setForm(data.editable_config);
    }
  }, [data?.editable_config, form]);

  const saveConfig = async () => {
    if (!form) return;
    setSaving(true);
    setSaveMsg("");
    setSaveErr("");
    try {
      const updated = await request<SettingsPayload>("settings/config", {
        method: "PATCH",
        body: JSON.stringify(form),
      });
      if (updated.editable_config) setForm(updated.editable_config);
      setSaveMsg("Đã lưu cấu hình vào channel_manager.yaml & studio.db.");
      await settings.refresh();
    } catch (reason) {
      setSaveErr(messageOf(reason, "Không lưu được cấu hình"));
    } finally {
      setSaving(false);
    }
  };

  const toggleKillSwitch = async () => {
    const currentlyActive = Boolean(data?.safety?.kill_switch?.active);
    setTogglingKill(true);
    setSaveErr("");
    try {
      await request("kill", {
        method: "POST",
        body: JSON.stringify({
          active: !currentlyActive,
          reason: !currentlyActive ? "Tạm dừng thủ công từ màn Settings" : "",
        }),
      });
      await settings.refresh();
    } catch (reason) {
      setSaveErr(messageOf(reason, "Không đổi được trạng thái Kill switch"));
    } finally {
      setTogglingKill(false);
    }
  };

  const killActive = Boolean(data?.safety?.kill_switch?.active);
  const flowAcc = data?.flow_accounts;

  return (
    <>
      <ErrorNote message={settings.error || saveErr} />

      {/* 1. Editable Studio Configuration (Mode A + Mode B + Mode C + Schedule + Thresholds) */}
      <Panel className="block" ariaLabel="Cấu hình trực tiếp">
        <div className="panel-head" style={{ alignItems: "center", flexWrap: "wrap" }}>
          <div>
            <p className="eyebrow">Cấu hình vận hành (Ghi thẳng YAML &amp; studio.db)</p>
            <h2>Chế độ sản xuất Mode A / Mode B / Mode C · Lịch đăng · Ngưỡng Channel Manager</h2>
          </div>
          <div className="row wrap">
            {saveMsg ? <span className="notice">{saveMsg}</span> : null}
            <button type="button" className="button primary" disabled={saving || !form} onClick={() => void saveConfig()}>
              {saving ? "Đang lưu…" : "Lưu cấu hình"}
            </button>
          </div>
        </div>

        {form ? (
          <div className="columns-2">
            <div className="stack">
              <Field label="Chế độ sản xuất mặc định (Cả Mode A, Mode B & Mode C đều hoạt động)">
                <select
                  value={form.default_production_mode}
                  onChange={(e) =>
                    setForm({ ...form, default_production_mode: e.target.value as "code" | "flow" | "gemini" })
                  }
                >
                  <option value="code">Mode B — HyperFrames GPU + 8-Agent (0 Flow credit)</option>
                  <option value="flow">Mode A — Google Flow / FlowKit (AI Video điện ảnh)</option>
                  <option value="gemini">Mode C — Gemini API trực tiếp (code + LLM, 0 Flow credit)</option>
                </select>
              </Field>

              <div className="columns-2">
                <Field label="Mode A · Model Video">
                  <input
                    value={form.mode_a_video_model}
                    onChange={(e) => setForm({ ...form, mode_a_video_model: e.target.value })}
                  />
                </Field>
                <Field label="Mode A · Model Ảnh">
                  <input
                    value={form.mode_a_image_model}
                    onChange={(e) => setForm({ ...form, mode_a_image_model: e.target.value })}
                  />
                </Field>
              </div>

              <div className="columns-2">
                <Field label="Độ dài clip tối đa (4–10s, D-97)">
                  <input
                    type="number"
                    min={4}
                    max={10}
                    value={form.mode_a_video_duration}
                    onChange={(e) => setForm({ ...form, mode_a_video_duration: Number(e.target.value) })}
                  />
                </Field>
                <Field label="Âm lượng nhạc nền Horror BGM (0.05–0.80)">
                  <input
                    type="number"
                    step={0.02}
                    min={0.05}
                    max={0.8}
                    value={form.bgm_volume}
                    onChange={(e) => setForm({ ...form, bgm_volume: Number(e.target.value) })}
                  />
                </Field>
              </div>

              <label className="row" style={{ cursor: "pointer", paddingTop: "4px" }}>
                <input
                  type="checkbox"
                  checked={form.mode_b_gpu}
                  onChange={(e) => setForm({ ...form, mode_b_gpu: e.target.checked })}
                  style={{ width: "16px", height: "16px" }}
                />
                <span>Bật GPU NVENC &amp; Chrome GPU cho Mode B (`--gpu --browser-gpu`)</span>
              </label>
            </div>

            <div className="stack">
              <div className="columns-2">
                <Field label="Giờ tự động Public hàng ngày (GMT+7)">
                  <input
                    type="number"
                    min={0}
                    max={23}
                    value={form.publish_hour_vn}
                    onChange={(e) => setForm({ ...form, publish_hour_vn: Number(e.target.value) })}
                  />
                </Field>
                <Field label="Cron sản xuất sáng (Local)">
                  <input
                    value={form.production_cron_local}
                    onChange={(e) => setForm({ ...form, production_cron_local: e.target.value })}
                  />
                </Field>
              </div>

              <div className="columns-2">
                <Field label="Ngưỡng cảnh báo CTR thấp (%)">
                  <input
                    type="number"
                    step={0.5}
                    min={1}
                    max={25}
                    value={form.min_ctr_pct}
                    onChange={(e) => setForm({ ...form, min_ctr_pct: Number(e.target.value) })}
                  />
                </Field>
                <Field label="Ngưỡng cảnh báo Retention thấp (%)">
                  <input
                    type="number"
                    step={1}
                    min={10}
                    max={90}
                    value={form.min_avg_view_pct}
                    onChange={(e) => setForm({ ...form, min_avg_view_pct: Number(e.target.value) })}
                  />
                </Field>
              </div>

              <label className="row" style={{ cursor: "pointer", paddingTop: "4px" }}>
                <input
                  type="checkbox"
                  checked={form.daily_publish_enabled}
                  onChange={(e) => setForm({ ...form, daily_publish_enabled: e.target.checked })}
                  style={{ width: "16px", height: "16px" }}
                />
                <span>Bật lịch xuất bản tự động 1 tập/ngày</span>
              </label>
            </div>
          </div>
        ) : (
          <EmptyState title="Đang tải cấu hình…" reason="Đang đọc /api/settings." />
        )}
      </Panel>

      {/* 2. Mode A Google Flow Accounts + Kill Switch + Providers */}
      <div className="columns-2">
        <Panel className="block" ariaLabel="Tài khoản Google Flow (Mode A)">
          <PanelHead eyebrow="Mode A · Google Flow Registry" title={`Tài khoản Flow (${flowAcc?.total ?? 0})`} level={3} />
          {flowAcc?.accounts?.length ? (
            <div className="stack">
              <div className="row wrap">
                <StateBadge tone="ok">Account đang active: #{String(flowAcc.active_account ?? "—")}</StateBadge>
                <span className="muted" style={{ fontSize: "12px" }}>Đọc trực tiếp từ data/flow-accounts.json</span>
              </div>
              <ul className="queue-list" style={{ maxHeight: "220px", overflowY: "auto" }}>
                {flowAcc.accounts.map((acc) => (
                  <li key={String(acc.index)}>
                    <span>
                      <strong>#{acc.index}</strong> · {acc.label}
                    </span>
                    <StateBadge tone={String(acc.index) === String(flowAcc.active_account) ? "ok" : "idle"}>
                      {String(acc.index) === String(flowAcc.active_account) ? "active" : (acc.status ?? "ready")}
                    </StateBadge>
                  </li>
                ))}
              </ul>
            </div>
          ) : (
            <EmptyState title="Chưa có flow-accounts.json" reason="Không tìm thấy danh sách tài khoản Google Flow." />
          )}
        </Panel>

        <Panel className="block" ariaLabel="Kill Switch & Provider">
          <PanelHead eyebrow="An toàn & Kết nối" title="Kill Switch · Providers" level={3} />
          <div className="verdict" style={{ marginBottom: "12px" }}>
            <div className="row wrap" style={{ justifyContent: "space-between" }}>
              <div>
                <strong>Global Kill Switch</strong>
                <p className="muted" style={{ margin: "2px 0 0", fontSize: "12px" }}>
                  {killActive ? "ĐANG DỪNG — mọi worker sẽ ngừng ở ranh giới job kế tiếp." : "Đang mở — hệ thống chạy tự động bình thường."}
                </p>
              </div>
              <button
                type="button"
                className={`button ${killActive ? "primary" : "danger"}`}
                disabled={togglingKill}
                onClick={() => void toggleKillSwitch()}
              >
                {killActive ? "Mở lại hệ thống" : "Dừng khẩn cấp"}
              </button>
            </div>
          </div>

          {data ? (
            <ul className="provider-list">
              {Object.entries(data.providers).map(([name, state]) => (
                <li key={name}>
                  <span>{name}</span>
                  <StateBadge tone={state.configured ? "ok" : "warn"}>
                    {state.configured ? "đã cấu hình" : "chưa cấu hình"}
                  </StateBadge>
                  <small className="muted">{state.mode ?? state.model ?? "—"}</small>
                </li>
              ))}
            </ul>
          ) : null}
        </Panel>
      </div>

      {/* 3. System Info */}
      <Panel className="block" ariaLabel="Hệ thống">
        <PanelHead eyebrow="System" title="Đường dẫn & Database" level={3} />
        {data ? (
          <KeyValue
            items={[
              { label: "Database", value: <code>{data.system.database_path}</code> },
              { label: "Output root", value: <code>{data.system.output_root}</code> },
              { label: "Cập nhật", value: stamp(data.generated_at) },
            ]}
          />
        ) : null}
      </Panel>
    </>
  );
}
