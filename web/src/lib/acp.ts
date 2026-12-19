/** Client types and helpers for Nightmare Studio Mode B v2 + Orchestrator ACP Workspace. */

export type ApprovalPolicy = "trusted_studio" | "full_auto" | "strict";

export type AcpHealth = {
  agy_installed: boolean;
  agy_path: string;
  mcp_url: string;
  agents_discovered: string[];
  active_sessions: number;
  live_session_ids: string[];
};

export type AcpSession = {
  id: string;
  acp_session_id: string;
  project_id: string | null;
  episode_id: string | null;
  role: string;
  title: string;
  model: string;
  approval_policy: ApprovalPolicy;
  status: string;
  live?: boolean;
  created_at: string;
  updated_at: string;
};

export type AcpEvent = {
  seq: number;
  session_id: string;
  turn_id: string;
  ts: string;
  type: string;
  payload: Record<string, unknown>;
};

export type ModeBOverview = {
  episode: {
    id: string;
    project_id: string;
    title: string;
    status: string;
    production_mode: string;
    blocked_reason: string;
    has_beats: boolean;
    has_script: boolean;
    scene_count: number;
    clips_ready: number;
    output_path: string;
  };
  cast: Array<{ name: string; role?: string; profile?: string; aliases?: string[]; reused_from_roster?: boolean }>;
  acting: { summary?: string; scenes?: Array<Record<string, unknown>> };
  assets: Array<{
    id: string;
    kind: string;
    label: string;
    path: string;
    status: string;
    metadata?: Record<string, unknown>;
  }>;
  specs_count: number;
  specs_sample: Array<{ scene_number: number; template?: string; spec?: Record<string, unknown> }>;
  package: {
    title?: string;
    publish_status?: string;
    scheduled_for?: string;
    thumbnail_a_path?: string;
    thumbnail_b_path?: string;
  } | null;
  packaging_review: { verdict?: string; violations?: string[]; warnings?: string[] } | null;
  qc_verdict: { verdict?: string; overall?: number; failing_scenes?: Array<Record<string, unknown>> } | null;
  jobs: Array<{ id: string; kind: string; status: string; progress?: number; error?: string }>;
  pending_tasks: Array<{ id: string; role: string; status: string }>;
};

export type EpisodeBatch = {
  id: string;
  project_id: string;
  name: string;
  production_mode: string;
  series_mode: string;
  episode_ids: string[];
  status: string;
  created_at: string;
};

export const SUBAGENT_ROLES = [
  { id: "narrator", label: "Narrator" },
  { id: "director", label: "Director" },
  { id: "acting-director", label: "Acting" },
  { id: "artist", label: "Artist" },
  { id: "qc", label: "QC" },
  { id: "channel-manager", label: "ChannelMgr" },
  { id: "publisher", label: "Publisher" },
] as const;

export function deriveSubagentStatuses(events: AcpEvent[]): Record<string, string> {
  const map: Record<string, string> = {};
  for (const ev of events) {
    if (ev.type === "subagent.update") {
      const raw = String(ev.payload.role ?? "").toLowerCase().replace("_", "-");
      if (raw) map[raw] = String(ev.payload.status ?? "running");
    }
  }
  return map;
}

export function computeModeBSteps(overview: ModeBOverview | undefined): Array<{ label: string; done: boolean; active: boolean }> {
  if (!overview) {
    return [
      "Beats", "Script", "Storyboard", "Cast", "Acting", "Art Set",
      "Specs", "Render", "Audio/Mix", "QC", "Packaging", "Publish",
    ].map((label) => ({ label, done: false, active: false }));
  }
  const ep = overview.episode;
  const actingCount = overview.acting?.scenes?.length ?? 0;
  const hasVideo = ep.clips_ready > 0 || overview.jobs.some((j) => j.kind === "video" && j.status === "completed");
  const hasAssemble = Boolean(ep.output_path) || overview.jobs.some((j) => j.kind === "assemble" && j.status === "completed");
  const hasQc = Boolean(overview.qc_verdict?.verdict);
  const hasPack = Boolean(overview.packaging_review?.verdict || overview.package?.title);
  const hasPub = overview.package?.publish_status === "scheduled" || ep.status === "published";

  const raw = [
    { label: "Beats", done: ep.has_beats },
    { label: "Script", done: ep.has_script },
    { label: "Storyboard", done: ep.scene_count > 0 },
    { label: "Cast", done: overview.cast.length > 0 },
    { label: "Acting", done: actingCount > 0 },
    { label: "Art Set", done: overview.assets.length > 0 },
    { label: "Specs", done: overview.specs_count > 0 },
    { label: "Render", done: hasVideo },
    { label: "Audio/Mix", done: hasAssemble },
    { label: "QC", done: hasQc },
    { label: "Packaging", done: hasPack },
    { label: "Publish", done: hasPub },
  ];
  let markedActive = false;
  return raw.map((item) => {
    if (!item.done && !markedActive) {
      markedActive = true;
      return { ...item, active: true };
    }
    return { ...item, active: false };
  });
}
