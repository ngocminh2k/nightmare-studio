/**
 * Shapes returned by the FastAPI service. Only fields the UI reads are declared;
 * every "not implemented yet" block is modelled as `Unavailable` so the screens can
 * render an explicit empty state instead of inventing a number (UI spec §7.1).
 */

export type Unavailable = {
  state: "unavailable" | "empty" | "ok";
  detail?: string;
  items?: unknown[];
  next_step?: string;
};

export type Scene = {
  number: number;
  narration?: string;
  shot?: string;
  prompt?: string;
  motion_prompt?: string;
  target_duration_seconds?: number;
  asset_path?: string | null;
  video_path?: string | null;
  asset_status?: string;
  video_status?: string;
};

export type Episode = {
  id: string;
  project_id: string;
  title: string;
  source_url?: string;
  source_text?: string;
  status: string;
  script_draft?: string;
  script_final?: string;
  storyboard?: Scene[];
  output_path?: string;
  cost_total?: number;
  updated_at?: string;
  created_at?: string;
};

export type Job = {
  id: string;
  episode_id?: string;
  episode_title?: string;
  episode_status?: string;
  kind: string;
  status: string;
  progress?: number;
  error?: string;
  created_at?: string;
  started_at?: string | null;
  finished_at?: string | null;
  claimed_by?: string | null;
  resource?: string | null;
  attempts?: number;
};

export type JobEvent = {
  seq: number;
  id: string;
  job_id: string;
  level: string;
  message: string;
  created_at: string;
  episode_id?: string | null;
};

export type ProviderState = {
  configured?: boolean;
  mode?: string;
  warning?: string;
  voice?: string;
  model?: string;
  language?: string;
  speed?: number;
  num_step?: number;
  guidance_scale?: number;
};

export type Providers = Record<string, ProviderState>;

export type EpisodeBrief = {
  id: string;
  project_id: string;
  title: string;
  status: string;
  updated_at: string;
  source_url: string;
  scene_count: number;
  cost_total: number;
  open_jobs: number;
  latest_job: Pick<Job, "id" | "kind" | "status" | "progress" | "created_at" | "finished_at"> | null;
  blocked_reason: string;
  production_mode?: string;
  thumbnail_url?: string | null;
  master_video_url?: string | null;
  duration_seconds?: number | null;
  size_mb?: number | null;
  youtube?: {
    youtube_video_id?: string;
    watch_url?: string;
    studio_url?: string;
    privacy?: string;
    publish_at?: string | null;
  } | null;
  qc_overall?: number | null;
};

export type ControlPayload = {
  generated_at: string;
  episodes: EpisodeBrief[];
  queue: Record<string, number>;
  active_jobs: Array<Pick<Job, "id" | "episode_id" | "episode_title" | "kind" | "status" | "progress">>;
  blocked: EpisodeBrief[];
  providers: Providers;
  counts: { projects: number; episodes: number; published: number; rendered_masters?: number };
  studio_assets?: {
    templates_total: number;
    action_templates: number;
    bgm_tracks: number;
    mode_b_gpu: boolean;
    agent_roles: number;
  };
  credit: Unavailable;
  metrics_30d: Unavailable & { published_count?: number };
  schedule: Unavailable & { publish_hour_vn?: number; production_cron_local?: string };
};

export type Review = {
  id: string;
  gate: string;
  decision: string;
  note: string;
  created_at: string;
};

export type Decision = {
  id: string;
  decision_type: string;
  rationale: string;
  evidence: Record<string, unknown>;
  evidence_strength: string;
  episode_id?: string | null;
  project_id?: string | null;
  created_at: string;
  scope?: string;
};

export type QcVerdict = {
  id?: string;
  episode_id?: string;
  overall?: number;
  verdict?: string;
  scores?: Record<string, number>;
  failing_scenes?: Array<Record<string, unknown>>;
  evidence?: string[];
  created_at?: string;
  updated_at?: string;
  state?: Unavailable["state"];
  detail?: string;
};

export type EpisodeMediaSummary = {
  master_video_url?: string | null;
  thumbnail_url?: string | null;
  backup_thumbnail_url?: string | null;
  qc_frames: string[];
  youtube?: {
    youtube_video_id?: string;
    watch_url?: string;
    studio_url?: string;
    privacy?: string;
    publish_at?: string | null;
    title?: string;
  } | null;
  scene_count?: number;
  duration_seconds?: number | null;
  size_mb?: number | null;
};

export type ReviewPayload = {
  generated_at: string;
  episode: Episode;
  media?: EpisodeMediaSummary;
  acting_direction?: {
    summary: string;
    scene_count: number;
    rig_counts: Record<string, number>;
  } | null;
  packaging_review?: {
    verdict: string;
    score: number;
    critique_notes: string;
    violations?: Array<{ code: string; message: string }>;
    warnings?: string[];
  } | null;
  checkpoints?: Array<{
    id: string;
    video_id: string;
    checkpoint_hours: number;
    metrics: Record<string, unknown>;
    diagnosis: { health?: string; recommended_action?: string; learning_summary?: string };
    captured_at: string;
  }>;
  agent_tasks?: Array<{
    id: string;
    role: string;
    kind: string;
    status: string;
    updated_at: string;
  }>;
  verdict: QcVerdict;
  decisions: Decision[];
  reviews: Review[];
  jobs: Job[];
  activity: Array<{ id: string; level: string; message: string; created_at: string }>;
  feedback: { endpoint: string; method: string; available: boolean; detail?: string };
  agent_replies: Unavailable & { count?: number };
};

export type Character = {
  id: string;
  project_id: string;
  name: string;
  profile?: string;
  role?: string;
  relationships?: Record<string, string>;
  relationships_json?: string;
  is_protagonist?: number | boolean;
  is_primary_antagonist?: number | boolean;
  appearance?: string;
  personality?: string;
  voice_profile?: string;
  reference_asset_path?: string;
};

export type DigestEntry = {
  id: string;
  character_id: string;
  episode_id: string;
  status: string;
  event?: string;
  cause?: string;
  met?: string;
  why?: string;
  outcome?: string;
  where?: string;
  where_text?: string;
  source_scene_numbers?: number[];
  created_at: string;
};

export type BiblePayload = {
  generated_at: string;
  project: { id: string; name: string; description: string; brand_bible: string; created_at: string; updated_at: string };
  roster: { total: number; protagonists: number; antagonists: number; supporting: number; target_total: number; meets_target: boolean };
  characters: Character[];
  relationships?: Array<{ source: string; target: string; relation: string }>;
  digest: { current: DigestEntry[]; superseded_count: number };
  environments: Unavailable & {
    locations?: Array<{ name: string; file: string; episode_id: string; episode_title: string; image_url: string }>;
    props?: Array<{ name: string; file: string; episode_id: string; episode_title: string; image_url: string }>;
  };
  art_direction: Unavailable & {
    mode_a_flow?: { summary: string; video_model: string; image_model: string; resolution: string };
    mode_b_code?: { summary: string; rig_modes: string[] };
    thumbnail_style?: Record<string, unknown>;
    narrator_voice?: { preset: string; speed: number; perspective: string; stages: unknown[] };
  };
};

export type AgentTask = {
  id: string;
  role: string;
  kind: string;
  status: string;
  episode_id?: string | null;
  project_id?: string | null;
  created_at: string;
  error?: string;
};

export type AgentTasksPayload = {
  roles: string[];
  pending: AgentTask[];
  pending_total: number;
  by_role: Record<string, number>;
  detail: string;
};

/**
 * One LLM call recorded by Mode C (`llm_call_traces`). The three payload columns
 * are JSON **strings** as stored by the API; secret-ish values are already masked
 * server-side (D-134).
 */
export type LlmCallTrace = {
  id: string;
  episode_id: string;
  project_id: string;
  step: string;
  provider: string;
  model: string;
  modality: "text" | "image";
  request_json: string;
  response_json: string;
  parsed_json: string;
  error: string;
  duration_ms: number;
  created_at: string;
};

export type LlmCallTraces = LlmCallTrace[];

export type YouTubePackageMeta = {
  title_a?: string;
  title_b?: string;
  description?: string;
  tags?: string[];
  schedule_utc?: string;
  schedule_vn?: string;
  thumb_a_hook_lines?: string[];
  thumb_b_hook_lines?: string[];
  seo_evidence_generated_at?: string;
};

export type ScheduleItem = {
  id: string;
  title: string;
  original_title?: string;
  status: string;
  updated_at: string;
  youtube_video_id?: string | null;
  watch_url?: string | null;
  studio_url?: string | null;
  privacy?: string | null;
  publish_at?: string | null;
  thumbnail_url?: string | null;
  backup_thumbnail_url?: string | null;
  master_video_url?: string | null;
  subtitles_url?: string | null;
  duration_seconds?: number | null;
  size_mb?: number | null;
  youtube_package?: YouTubePackageMeta | null;
  active_task?: {
    state?: string;
    started_at?: string;
    finished_at?: string;
    error?: string;
    youtube_video_id?: string;
    studio_url?: string;
  } | null;
};

export type SchedulePayload = {
  generated_at: string;
  cadence?: {
    enabled?: boolean;
    cadence?: string;
    publish_hour_vn?: number;
    timezone?: string;
    production_cron_local?: string;
  };
  seo_evidence?: {
    available: boolean;
    generated_at?: string | null;
    videos_analyzed: number;
    top_tags_count: number;
  };
  ready?: Unavailable & { items?: ScheduleItem[] };
  due: Unavailable & { items?: ScheduleItem[] };
  published: {
    state: Unavailable["state"];
    detail?: string;
    items: ScheduleItem[];
  };
  planned: Unavailable & { cadence?: Record<string, unknown> };
};

export type BenchmarkVideo = {
  video_id: string;
  title: string;
  views: number;
  published_at?: string;
  thumbnail_url?: string;
  watch_url?: string;
};

export type BenchmarkChannel = {
  handle: string;
  focus: string;
  channel_url?: string;
  title?: string;
  subscribers?: number;
  total_views?: number;
  video_count?: number;
  top_videos?: BenchmarkVideo[];
};

export type AnalyticsPayload = {
  generated_at: string;
  metrics: Array<{ id: string; episode_id: string; platform: string; video_id: string; metrics: Record<string, unknown>; captured_at: string }>;
  metrics_state: Unavailable["state"];
  published_videos?: Array<{
    episode_id: string;
    episode_title: string;
    youtube_video_id?: string;
    watch_url?: string;
    studio_url?: string;
    privacy?: string;
    publish_at?: string | null;
    title?: string;
    thumbnail_url?: string | null;
  }>;
  checkpoints?: Array<{
    id: string;
    episode_id: string;
    episode_title?: string;
    video_id: string;
    checkpoint_hours: number;
    metrics: Record<string, unknown>;
    diagnosis: { health?: string; recommended_action?: string; learning_summary?: string };
    captured_at: string;
  }>;
  learnings?: Array<{
    id: string;
    episode_id: string;
    category: string;
    lesson: string;
    created_at: string;
  }>;
  packaging_reviews?: Array<{
    episode_id: string;
    episode_title: string;
    verdict: string;
    score: number;
    critique_notes: string;
  }>;
  benchmarks?: BenchmarkChannel[];
  benchmarks_generated_at?: string | null;
  strategy?: Record<string, unknown> | null;
  strategy_loop_wired?: boolean;
  watchdog?: {
    auto_enabled?: boolean;
    interval_minutes?: number;
    last_scan_at?: string | null;
    last_checked_count?: number;
    last_error?: string;
  };
  retention: Unavailable & {
    feedback?: {
      last_episode_id?: string;
      last_video_id?: string;
      hook_30s_retention?: number | null;
      drop_scenes?: Array<{ scene_number: number; timestamp_seconds: number; drop_pct: number; template: string }>;
      content_directives?: Array<{ target_role: string; priority: string; instruction: string }>;
    } | null;
  };
  competitors: Unavailable & { channels?: BenchmarkChannel[] };
  decisions: Decision[];
  youtube: ProviderState;
};

export type EditableSettingsConfig = {
  project_id: string;
  default_production_mode: "code" | "flow" | "gemini";
  mode_b_gpu: boolean;
  mode_a_video_model: string;
  mode_a_image_model: string;
  mode_a_video_duration: number;
  bgm_volume: number;
  daily_publish_enabled: boolean;
  publish_hour_vn: number;
  production_cron_local: string;
  min_ctr_pct: number;
  min_avg_view_pct: number;
};

export type SettingsPayload = {
  generated_at: string;
  providers: Providers & { audio: ProviderState };
  editable_config?: EditableSettingsConfig;
  flow_accounts?: {
    state: string;
    active_account?: number | string | null;
    total?: number;
    accounts?: Array<{ index: number | string; label: string; project_id?: string; status?: string }>;
  };
  media_config: {
    image_model: string;
    video_model: string;
    video_duration_seconds: number;
    aspect_ratio: string;
    resolution: string;
    video_input_mode: string;
    runner_backend: string;
    timeout_seconds: number;
  };
  strategy: ({ state?: undefined } & Record<string, unknown>) | Unavailable;
  budget: Unavailable;
  safety: Unavailable & { kill_switch?: { active: boolean; reason?: string; updated_at?: string } };
  system: { database_path: string; output_root: string; log_files: string };
};

export type LibraryPayload = Unavailable & {
  generated_at?: string;
  music_dir?: string;
  templates?: Array<{
    template: string;
    is_action: boolean;
    asset_placeholders: string[];
    variable_placeholders: string[];
  }>;
  music_tracks?: Array<{
    name: string;
    size_kb: number;
    audio_url: string;
  }>;
  rendered_episodes?: Array<
    EpisodeMediaSummary & {
      id: string;
      title: string;
      status: string;
      updated_at: string;
    }
  >;
};
