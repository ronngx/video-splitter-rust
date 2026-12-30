//! Video splitting core library.
//!
//! The library provides recursive video discovery, FFprobe/FFmpeg based
//! lossless segmentation, recursive splitting of oversized segments, safe
//! publishing with collision avoidance and rollback, logging, and a
//! batch-task report.

pub mod config;
pub mod logger;
pub mod media;
pub mod naming;
pub mod planning;
pub mod publish;
pub mod scan;
pub mod task;

pub use config::{
    mib_to_bytes, RawConfig, SizeError, ValidatedConfig, DEFAULT_TARGET_MIB, MAX_TARGET_MIB,
    MIN_TARGET_MIB,
};
pub use task::{
    run_task, run_task_with_log_callback, run_validated_task, run_validated_task_with, FailureKind,
    FailureRecord, TaskError, TaskReport,
};
