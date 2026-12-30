//! Mode A/B/C job runner, production service, Mode C 8-step pipeline, resource scheduler, and worker.

pub mod cast_consistency;
pub mod error;
pub mod export;
pub mod jobs;
pub mod mode_c;
pub mod mode_c_pipeline;
pub mod multishot;
pub mod pipeline_branch;
pub mod production;
pub mod quota_wait;
pub mod scheduler;
pub mod stage_gate;
pub mod worker;

pub use cast_consistency::{
    ensure_companion_reference_images, extract_mode_a_cast_sheet, resolve_scene_cast_references,
    scene_depicts_protagonist_group, CastMember, EpisodeCastSheet, CAST_SHEET_FILENAME,
};
pub use error::{PipelineError, PipelineResult};
pub use export::{
    export_episode_package, resolve_episode_output_dir, write_image_prompt_csv,
    write_storyboard_html,
};
pub use jobs::{
    apply_director_pacing, build_storyboard_scenes, edit_script_markdown, parse_edit_decision_list,
    summary_quota_wait, JobRunner, MODE_B_SPEC_BLOCKED_REASON, MODE_C_CONTRACT_BLOCKED_REASON,
    MODE_C_MISSING_ASSET_BLOCKED_REASON, STARTING_FRAME_BLOCKED_REASON, SUPPORTED_KINDS,
};
pub use mode_c::{
    ascii_slug, asset_background_is_transparent, asset_filename, asset_key_map,
    load_mode_c_prompts, mode_c_prompts_from_json, normalize_asset_kind, scene_asset_key,
    write_png, GeminiBridge, ModeCPrompts, ModeCStepPrompt, ACTING_SCHEMA, ART_SET_SCHEMA,
    ASSET_KIND_BACKGROUND, ASSET_KIND_CHARACTER, ASSET_KIND_PROP, BEATS_SCHEMA, DEFAULT_IMAGE_SIZE,
    EDL_SCHEMA, EPISODE_CAST_SCHEMA, MODE_C_QUOTA_BLOCKED_REASON, SCENE_SPEC_SCHEMA, SCRIPT_SCHEMA,
    STORYBOARD_SCHEMA,
};
pub use mode_c_pipeline::{
    assemble_final, beats_text, build_edl, build_scene_assets, build_scene_spec_direct,
    build_storyboard, character_action_variants, character_states_from_acting, cluster_backgrounds,
    cluster_backgrounds_with_min, direct_acting, direct_acting_batched, extract_beats,
    extract_episode_cast, fold_text, infer_environment, infer_subject, infer_subjects,
    make_art_set, make_art_set_with_library, make_scene_specs, pace_scenes, plan_art_set_prompts,
    plan_art_set_prompts_with_library, prompts_by_label, recommended_min_backgrounds, render_clips, segment_script_sentences, write_script, HyperFramesRenderer,
    ModeBRenderer, DEFAULT_ASPECT_RATIO, DEFAULT_SCENE_TEMPLATE, REQUIRED_LAYERS,
    STORYBOARD_BATCH_SIZE, STORYBOARD_WORDS_PER_SCENE,
};
pub use multishot::{
    build_multishot_prompt, pack_multishot_groups, MultishotConfig, MultishotGroup, MultishotSlot,
    PendingVideoScene, MULTISHOT_MAX_SCENES_ENV, MULTISHOT_MAX_SECONDS_ENV,
};
pub use pipeline_branch::{PipelineBranch, ProductionBranch, VideoShotMode, VIDEO_SHOT_MODE_ENV};
pub use production::EpisodeProductionService;
pub use quota_wait::{
    build_blocked, encode, is_quota_wait, parse as parse_quota_wait, provider_wait, QuotaKind,
    QuotaWait, QUOTA_WAIT_PREFIX,
};
pub use scheduler::{
    enqueue_job, job_dedupe_key, ready_stages, stage_resource, video_concurrency, ClockFn,
    ResourceGate, ResourcePool, Scheduler, DEFAULT_LEASE_SECONDS, DEFAULT_PRIORITY,
    KILL_SWITCH_ENV, MODE_C_STAGE_RESOURCES, STAGE_RESOURCES, VIDEO_CONCURRENCY_ENV,
    YIELD_PRIORITY,
};
pub use worker::{JobExecutor, Worker, DEFAULT_POLL_INTERVAL_S};
