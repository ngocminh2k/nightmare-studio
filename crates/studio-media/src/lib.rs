//! Pure-Rust image ops, FFmpeg/FFprobe toolkit, audio sync, and Mode B HTML/HyperFrames renderer.

pub mod audio_sync;
pub mod bgm;
pub mod error;
pub mod ffmpeg;
pub mod google_flow_logo;
pub mod image_ops;
pub mod mode_b;
pub mod mode_b_contract;

pub use error::MediaError;
pub use mode_b::{
    build_chapter_composition, quantize_batch_slots, render_clips_batched, resolve_batch_scenes,
    resolve_hyperframes_workers, resolve_mode_b_quality, slice_chapter_clip, BatchSceneInput,
    BatchSlot, DEFAULT_BATCH_SCENES, DEFAULT_HYPERFRAMES_WORKERS,
};
