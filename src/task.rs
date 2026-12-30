use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::{validate_config, RawConfig, ValidatedConfig};
use crate::logger::{LogCallback, Logger};
use crate::media::{MediaEngine, SystemMediaEngine};
use crate::naming::naming_parts;
use crate::planning::{
    estimate_segment_duration, format_segment_duration, next_retry_duration, validate_duration,
    MAX_SPLIT_ATTEMPTS,
};
use crate::publish::{publish_final_parts, FsPublisher, Publisher};
use crate::scan::{scan_videos, TEMP_DIR_PREFIX};

/// Maximum recursive split depth below the initial segmentation.
pub const MAX_RECURSION_DEPTH: usize = 16;
/// Maximum number of split operations for one source file.
pub const MAX_SPLIT_OPERATIONS: usize = 512;

static TASK_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum TaskError {
    Config(String),
    Logging(String),
    Scan(String),
    Io(String),
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskError::Config(m) | TaskError::Logging(m) | TaskError::Scan(m) | TaskError::Io(m) => {
                write!(f, "{}", m)
            }
        }
    }
}

impl std::error::Error for TaskError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureKind {
    Io,
    Metadata,
    Split,
    RecursiveLimit,
    Publish,
    SourceCleanup,
    Temp,
}

impl FailureKind {
    pub fn label(&self) -> &'static str {
        match self {
            FailureKind::Io => "文件读取失败",
            FailureKind::Metadata => "元数据读取失败",
            FailureKind::Split => "分割失败",
            FailureKind::RecursiveLimit => "递归保护上限",
            FailureKind::Publish => "发布失败",
            FailureKind::SourceCleanup => "源文件清理失败",
            FailureKind::Temp => "临时文件错误",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FailureRecord {
    pub source: PathBuf,
    pub kind: FailureKind,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct TaskReport {
    pub task_id: String,
    pub log_file: PathBuf,
    pub input_dir: PathBuf,
    pub target_mib: u64,
    pub target_bytes: u64,
    pub discovered: usize,
    pub skipped: usize,
    pub succeeded: usize,
    pub failed: usize,
    /// Only successfully published final shards (never temp/intermediate files).
    pub outputs: Vec<PathBuf>,
    pub skipped_files: Vec<PathBuf>,
    pub failures: Vec<FailureRecord>,
}

#[derive(Debug)]
struct FileFailure {
    kind: FailureKind,
    reason: String,
}

impl FileFailure {
    fn new(kind: FailureKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
        }
    }
}

enum ProcessOutcome {
    Success {
        published: Vec<PathBuf>,
    },
    PublishedButCleanupFailed {
        published: Vec<PathBuf>,
        reason: String,
    },
}

fn generate_task_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let seq = TASK_COUNTER.fetch_add(1, Ordering::SeqCst);
    format!(
        "task-{}-{:09}-{}-{}",
        now.as_secs(),
        now.subsec_nanos(),
        std::process::id(),
        seq
    )
}

/// Validate configuration, validate tools, and run a batch split task.
pub fn run_task(raw: RawConfig) -> Result<TaskReport, TaskError> {
    run_task_with_log_callback(raw, |_| {})
}

/// Same as [`run_task`], but streams each log chunk (with task id and level)
/// to `callback` as it is written. Used by the desktop GUI for live feedback.
pub fn run_task_with_log_callback<F>(
    raw: RawConfig,
    callback: F,
) -> Result<TaskReport, TaskError>
where
    F: FnMut(&str) + Send + 'static,
{
    let validated = validate_config(&raw)?;
    let mut engine = SystemMediaEngine::new(validated.ffmpeg.clone(), validated.ffprobe.clone());
    let publisher = FsPublisher;
    run_validated_task_internal(
        &validated,
        &mut engine,
        &publisher,
        Some(Box::new(callback)),
    )
}

/// Run a task using a pre-validated configuration and the real filesystem
/// publisher.
pub fn run_validated_task(
    validated: &ValidatedConfig,
    engine: &mut dyn MediaEngine,
) -> Result<TaskReport, TaskError> {
    let publisher = FsPublisher;
    run_validated_task_with(validated, engine, &publisher)
}

/// Run a task with an injected media engine and publisher (used by tests and
/// custom integrations).
pub fn run_validated_task_with(
    validated: &ValidatedConfig,
    engine: &mut dyn MediaEngine,
    publisher: &dyn Publisher,
) -> Result<TaskReport, TaskError> {
    run_validated_task_internal(validated, engine, publisher, None)
}

fn run_validated_task_internal(
    validated: &ValidatedConfig,
    engine: &mut dyn MediaEngine,
    publisher: &dyn Publisher,
    callback: Option<LogCallback>,
) -> Result<TaskReport, TaskError> {
    let task_id = generate_task_id();
    let mut logger = Logger::new_with_callback(&validated.log_dir, &task_id, callback)?;
    let log_file = logger.path().to_path_buf();

    logger.info(format!("任务开始: task_id={}", task_id));
    logger.info(format!(
        "参数摘要: 输入目录={}; 目标分片大小={} MiB ({} 字节); FFmpeg={}; FFprobe={}; 日志目录={}",
        validated.input_dir.display(),
        validated.target_mib,
        validated.target_bytes,
        validated.ffmpeg.display(),
        validated.ffprobe.display(),
        validated.log_dir.display()
    ));

    let files = match scan_videos(&validated.input_dir, &mut logger) {
        Ok(f) => f,
        Err(e) => {
            logger.error(format!("扫描输入目录失败: {}", e));
            return Err(e);
        }
    };
    logger.info(format!("输入目录: {}", validated.input_dir.display()));
    logger.info(format!("发现受支持视频文件数量: {}", files.len()));
    for f in &files {
        logger.info(format!("发现视频文件: {}", f.display()));
    }

    let temp_root = validated
        .input_dir
        .join(format!("{}{}", TEMP_DIR_PREFIX, task_id));
    let mut temp_root_created = false;

    let mut report = TaskReport {
        task_id: task_id.clone(),
        log_file: log_file.clone(),
        input_dir: validated.input_dir.clone(),
        target_mib: validated.target_mib,
        target_bytes: validated.target_bytes,
        discovered: files.len(),
        skipped: 0,
        succeeded: 0,
        failed: 0,
        outputs: Vec::new(),
        skipped_files: Vec::new(),
        failures: Vec::new(),
    };

    for (idx, source) in files.iter().enumerate() {
        logger.info(format!(
            "处理文件 [{}/{}]: {}",
            idx + 1,
            files.len(),
            source.display()
        ));

        let meta = match fs::metadata(source) {
            Ok(m) => m,
            Err(e) => {
                let reason = format!("无法读取文件大小或文件已消失: {}", e);
                logger.error(format!("{}: {}", source.display(), reason));
                report.failed += 1;
                report.failures.push(FailureRecord {
                    source: source.clone(),
                    kind: FailureKind::Io,
                    reason,
                });
                continue;
            }
        };
        if !meta.is_file() {
            let reason = "源路径不再是普通文件".to_string();
            logger.error(format!("{}: {}", source.display(), reason));
            report.failed += 1;
            report.failures.push(FailureRecord {
                source: source.clone(),
                kind: FailureKind::Io,
                reason,
            });
            continue;
        }
        let source_size = meta.len();
        logger.info(format!(
            "文件大小: {} 字节; 目标分片大小: {} 字节",
            source_size, validated.target_bytes
        ));

        if source_size <= validated.target_bytes {
            logger.info(format!(
                "处理状态: 跳过 ({} 字节 <= 目标 {} 字节)",
                source_size, validated.target_bytes
            ));
            report.skipped += 1;
            report.skipped_files.push(source.clone());
            continue;
        }

        logger.info(format!(
            "处理状态: 需要分割 ({} 字节 > 目标 {} 字节)",
            source_size, validated.target_bytes
        ));

        if !temp_root_created {
            match fs::create_dir(&temp_root) {
                Ok(()) => {
                    temp_root_created = true;
                    logger.info(format!("创建任务临时目录: {}", temp_root.display()));
                }
                Err(e) => {
                    let reason = format!("无法创建任务临时目录 {}: {}", temp_root.display(), e);
                    logger.error(format!("{}: {}", source.display(), reason));
                    report.failed += 1;
                    report.failures.push(FailureRecord {
                        source: source.clone(),
                        kind: FailureKind::Temp,
                        reason,
                    });
                    continue;
                }
            }
        }

        match process_source(
            engine,
            &mut logger,
            publisher,
            source,
            source_size,
            validated.target_bytes,
            &temp_root,
            idx + 1,
        ) {
            Ok(ProcessOutcome::Success { published }) => {
                report.succeeded += 1;
                report.outputs.extend(published);
                logger.info(format!("源文件处理成功: {}", source.display()));
            }
            Ok(ProcessOutcome::PublishedButCleanupFailed { published, reason }) => {
                report.outputs.extend(published);
                report.failed += 1;
                report.failures.push(FailureRecord {
                    source: source.clone(),
                    kind: FailureKind::SourceCleanup,
                    reason: reason.clone(),
                });
                logger.error(format!(
                    "文件处理失败 (源文件清理失败，已发布分片保留): {}: {}",
                    source.display(),
                    reason
                ));
            }
            Err(f) => {
                let reason = format!("{}: {}", f.kind.label(), f.reason);
                report.failed += 1;
                logger.error(format!("文件处理失败: {}: {}", source.display(), reason));
                report.failures.push(FailureRecord {
                    source: source.clone(),
                    kind: f.kind,
                    reason,
                });
            }
        }
    }

    if temp_root_created {
        match fs::remove_dir_all(&temp_root) {
            Ok(()) => logger.info(format!("已清理任务临时目录: {}", temp_root.display())),
            Err(e) => logger.warn(format!(
                "清理任务临时目录失败 {}: {}",
                temp_root.display(),
                e
            )),
        }
    }

    logger.info(format!(
        "任务结束: 发现文件数={}, 跳过文件数={}, 成功处理数={}, 失败文件数={}, 最终分片数={}",
        report.discovered,
        report.skipped,
        report.succeeded,
        report.failed,
        report.outputs.len()
    ));
    for out in &report.outputs {
        logger.info(format!("最终输出: {}", out.display()));
    }
    for fail in &report.failures {
        logger.error(format!(
            "失败文件: {}; 类型: {}; 原因: {}",
            fail.source.display(),
            fail.kind.label(),
            fail.reason
        ));
    }

    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn process_source(
    engine: &mut dyn MediaEngine,
    logger: &mut Logger,
    publisher: &dyn Publisher,
    source: &Path,
    source_size: u64,
    target_bytes: u64,
    temp_root: &Path,
    source_index: usize,
) -> Result<ProcessOutcome, FileFailure> {
    let workdir = temp_root.join(format!("src_{:04}", source_index));
    fs::create_dir(&workdir).map_err(|e| {
        FileFailure::new(
            FailureKind::Temp,
            format!("无法创建源文件临时目录 {}: {}", workdir.display(), e),
        )
    })?;
    logger.info(format!("创建源文件临时工作目录: {}", workdir.display()));

    let result = process_source_inner(
        engine,
        logger,
        publisher,
        source,
        source_size,
        target_bytes,
        &workdir,
    );

    if workdir.exists() {
        match fs::remove_dir_all(&workdir) {
            Ok(()) => logger.info(format!("已清理源文件临时目录: {}", workdir.display())),
            Err(e) => logger.warn(format!(
                "清理源文件临时目录失败 {}: {}",
                workdir.display(),
                e
            )),
        }
    }
    result
}

fn process_source_inner(
    engine: &mut dyn MediaEngine,
    logger: &mut Logger,
    publisher: &dyn Publisher,
    source: &Path,
    source_size: u64,
    target_bytes: u64,
    workdir: &Path,
) -> Result<ProcessOutcome, FileFailure> {
    let duration = engine
        .probe_duration(source, logger)
        .map_err(|e| FileFailure::new(FailureKind::Metadata, format!("读取视频元数据失败: {}", e.message)))?;
    let duration = validate_duration(duration)
        .map_err(|e| FileFailure::new(FailureKind::Metadata, format!("读取视频元数据失败: {}", e)))?;
    logger.info(format!(
        "读取元数据成功: 时长={} 秒, 实际大小={} 字节",
        duration, source_size
    ));

    let (_, ext) = naming_parts(source);
    let mut ctx = SourceSplitter {
        engine,
        logger,
        target_bytes,
        ext,
        workdir: workdir.to_path_buf(),
        op_counter: 0,
    };

    let first_op_dir = ctx.next_op_dir()?;
    let initial_parts = ctx.split_input(source, source_size, duration, &first_op_dir)?;

    let mut final_parts: Vec<PathBuf> = Vec::new();
    for part in initial_parts {
        ctx.expand(part, 0, &mut final_parts)?;
    }
    if final_parts.is_empty() {
        return Err(FileFailure::new(
            FailureKind::Split,
            "未生成任何最终分片",
        ));
    }

    let published = publish_final_parts(&final_parts, source, target_bytes, publisher, ctx.logger)
        .map_err(|e| {
            FileFailure::new(
                FailureKind::Publish,
                format!("最终分片发布失败，已回滚本次已发布分片: {}", e),
            )
        })?;

    match fs::remove_file(source) {
        Ok(()) => {
            ctx.logger
                .info(format!("源文件删除成功: {}", source.display()));
            Ok(ProcessOutcome::Success { published })
        }
        Err(e) => {
            let reason = format!("源文件清理失败: {} ({})", source.display(), e);
            ctx.logger
                .error(format!("{}; 保留源文件及全部已发布分片", reason));
            Ok(ProcessOutcome::PublishedButCleanupFailed { published, reason })
        }
    }
}

struct SourceSplitter<'a> {
    engine: &'a mut dyn MediaEngine,
    logger: &'a mut Logger,
    target_bytes: u64,
    ext: String,
    workdir: PathBuf,
    op_counter: usize,
}

impl<'a> SourceSplitter<'a> {
    fn next_op_dir(&mut self) -> Result<PathBuf, FileFailure> {
        if self.op_counter >= MAX_SPLIT_OPERATIONS {
            return Err(FileFailure::new(
                FailureKind::RecursiveLimit,
                format!("拆分操作数超过保护上限 {} 次", MAX_SPLIT_OPERATIONS),
            ));
        }
        self.op_counter += 1;
        let dir = self.workdir.join(format!("op_{:04}", self.op_counter));
        fs::create_dir_all(&dir).map_err(|e| {
            FileFailure::new(
                FailureKind::Temp,
                format!("无法创建临时拆分目录 {}: {}", dir.display(), e),
            )
        })?;
        Ok(dir)
    }

    fn split_input(
        &mut self,
        input: &Path,
        input_size: u64,
        total_duration: f64,
        op_dir: &Path,
    ) -> Result<Vec<PathBuf>, FileFailure> {
        let initial_duration = estimate_segment_duration(total_duration, self.target_bytes, input_size)
            .ok_or_else(|| {
                FileFailure::new(
                    FailureKind::Split,
                    format!(
                        "无法估算分段时长 (时长={}, 大小={}, 目标={})",
                        total_duration, input_size, self.target_bytes
                    ),
                )
            })?;
        logger_plan(self.logger, input, total_duration, input_size, self.target_bytes, initial_duration);

        let ext = self.ext.clone();
        let engine = &mut *self.engine;
        let result = split_with_retries(
            op_dir,
            initial_duration,
            self.logger,
            |attempt_dir, duration, logger| {
                let pattern = attempt_dir.join(format!("seg_%05d{}", ext));
                let seconds = format_segment_duration(duration)
                    .ok_or_else(|| format!("无效的分段时长: {}", duration))?;
                logger.info(format!(
                    "执行无重新编码分割: 输入={}; 分段时长={} 秒; 输出模式={}",
                    input.display(),
                    seconds,
                    pattern.display()
                ));
                engine
                    .segment(input, &pattern, duration, logger)
                    .map_err(|e| e.message)?;
                collect_and_validate_parts(attempt_dir, &ext, input_size)
            },
        );

        match result {
            Ok(success) => {
                self.logger.info(format!(
                    "分割完成: 输入={}; 使用尝试次数={}; 分段时长={} 秒; 生成分片数={}",
                    input.display(),
                    success.attempts,
                    format_segment_duration(success.duration).unwrap_or_default(),
                    success.parts.len()
                ));
                Ok(success.parts)
            }
            Err(e) => Err(FileFailure::new(FailureKind::Split, e)),
        }
    }

    fn expand(
        &mut self,
        part: PathBuf,
        depth: usize,
        final_parts: &mut Vec<PathBuf>,
    ) -> Result<(), FileFailure> {
        let meta = fs::metadata(&part).map_err(|e| {
            FileFailure::new(
                FailureKind::Split,
                format!("无法读取分片大小 {}: {}", part.display(), e),
            )
        })?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(FileFailure::new(
                FailureKind::Split,
                format!("分片不是有效的普通非空文件: {}", part.display()),
            ));
        }
        let size = meta.len();
        if size <= self.target_bytes {
            self.logger.info(format!(
                "分片检查: {} 大小 {} 字节 <= 目标 {} 字节，标记为最终分片 (深度 {})",
                part.display(),
                size,
                self.target_bytes,
                depth
            ));
            final_parts.push(part);
            return Ok(());
        }

        self.logger.info(format!(
            "分片检查: {} 大小 {} 字节 > 目标 {} 字节，需要递归拆分 (深度 {})",
            part.display(),
            size,
            self.target_bytes,
            depth
        ));
        if depth >= MAX_RECURSION_DEPTH {
            return Err(FileFailure::new(
                FailureKind::RecursiveLimit,
                format!(
                    "递归拆分超过最大层级 {} (分片 {} 大小 {} 字节)",
                    MAX_RECURSION_DEPTH,
                    part.display(),
                    size
                ),
            ));
        }
        if self.op_counter >= MAX_SPLIT_OPERATIONS {
            return Err(FileFailure::new(
                FailureKind::RecursiveLimit,
                format!("拆分操作数超过保护上限 {} 次", MAX_SPLIT_OPERATIONS),
            ));
        }

        let duration = self
            .engine
            .probe_duration(&part, self.logger)
            .map_err(|e| {
                FileFailure::new(
                    FailureKind::Metadata,
                    format!("递归分片元数据读取失败 {}: {}", part.display(), e.message),
                )
            })?;
        let duration = validate_duration(duration).map_err(|e| {
            FileFailure::new(
                FailureKind::Metadata,
                format!("递归分片元数据读取失败 {}: {}", part.display(), e),
            )
        })?;
        self.logger.info(format!(
            "递归分片元数据: {} 时长={} 秒, 大小={} 字节",
            part.display(),
            duration,
            size
        ));

        let op_dir = self.next_op_dir()?;
        let children = self.split_input(&part, size, duration, &op_dir)?;

        // Children have been validated by split_input; now the intermediate
        // oversized part can be removed.
        match fs::remove_file(&part) {
            Ok(()) => self
                .logger
                .info(format!("已清理被替换的超限中间分片: {}", part.display())),
            Err(e) => {
                return Err(FileFailure::new(
                    FailureKind::Split,
                    format!("无法清理超限中间分片 {}: {}", part.display(), e),
                ))
            }
        }

        for child in children {
            self.expand(child, depth + 1, final_parts)?;
        }
        Ok(())
    }
}

fn logger_plan(
    logger: &mut Logger,
    input: &Path,
    total_duration: f64,
    input_size: u64,
    target_bytes: u64,
    initial_duration: f64,
) {
    logger.info(format!(
        "分割规划: 输入={}; 总时长={:.3} 秒; 源大小={} 字节; 目标={} 字节; 初始分段时长估算={:.3} 秒",
        input.display(),
        total_duration,
        input_size,
        target_bytes,
        initial_duration
    ));
}

struct SplitSuccess {
    parts: Vec<PathBuf>,
    attempts: usize,
    duration: f64,
}

/// Retry loop shared by all split operations: at most 8 attempts, halving the
/// segment duration (floor 1 second) after every failure.
fn split_with_retries<F>(
    work_dir: &Path,
    initial_duration: f64,
    logger: &mut Logger,
    mut attempt_fn: F,
) -> Result<SplitSuccess, String>
where
    F: FnMut(&Path, f64, &mut Logger) -> Result<Vec<PathBuf>, String>,
{
    let initial = validate_duration(initial_duration)
        .map_err(|e| format!("初始分段时长无效: {}", e))?;
    let mut duration = initial;
    let mut last_reason = String::new();

    for attempt_no in 1..=MAX_SPLIT_ATTEMPTS {
        let attempt_dir = work_dir.join(format!("attempt_{:02}", attempt_no));
        if attempt_dir.exists() {
            let _ = fs::remove_dir_all(&attempt_dir);
        }
        fs::create_dir_all(&attempt_dir).map_err(|e| {
            format!(
                "无法创建临时尝试目录 {}: {}",
                attempt_dir.display(),
                e
            )
        })?;
        let duration_text = format_segment_duration(duration).unwrap_or_else(|| duration.to_string());
        logger.info(format!(
            "分割尝试 {}/{}: 分段时长={} 秒; 临时目录={}",
            attempt_no,
            MAX_SPLIT_ATTEMPTS,
            duration_text,
            attempt_dir.display()
        ));

        let outcome = attempt_fn(&attempt_dir, duration, logger);
        match outcome {
            Ok(parts) if !parts.is_empty() => {
                logger.info(format!(
                    "分割尝试 {}/{} 成功: 生成 {} 个分片 (分段时长 {} 秒)",
                    attempt_no,
                    MAX_SPLIT_ATTEMPTS,
                    parts.len(),
                    duration_text
                ));
                return Ok(SplitSuccess {
                    parts,
                    attempts: attempt_no,
                    duration,
                });
            }
            Ok(_) => {
                last_reason = "FFmpeg 未生成任何分片".to_string();
            }
            Err(reason) => {
                last_reason = reason;
            }
        }

        logger.warn(format!(
            "分割尝试 {}/{} 失败 (分段时长 {} 秒): {}",
            attempt_no, MAX_SPLIT_ATTEMPTS, duration_text, last_reason
        ));
        let _ = fs::remove_dir_all(&attempt_dir);
        duration = next_retry_duration(duration);
    }

    Err(format!(
        "已达到最大尝试次数 {} 次; 最后错误: {}",
        MAX_SPLIT_ATTEMPTS, last_reason
    ))
}

fn collect_and_validate_parts(
    dir: &Path,
    ext: &str,
    input_size: u64,
) -> Result<Vec<PathBuf>, String> {
    let mut entries: Vec<(String, PathBuf, u64)> = Vec::new();
    let rd = fs::read_dir(dir).map_err(|e| format!("无法读取临时目录 {}: {}", dir.display(), e))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("读取临时目录项失败: {}", e))?;
        let path = entry.path();
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        if !name.starts_with("seg_") || !name.ends_with(ext) {
            continue;
        }
        let meta = fs::metadata(&path)
            .map_err(|e| format!("无法读取生成分片信息 {}: {}", path.display(), e))?;
        if !meta.is_file() {
            return Err(format!("生成的分片不是普通文件: {}", path.display()));
        }
        if meta.len() == 0 {
            return Err(format!("FFmpeg 生成了空分片: {}", path.display()));
        }
        entries.push((name, path, meta.len()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    if entries.is_empty() {
        return Err("FFmpeg 未生成任何分片".to_string());
    }
    if entries.len() == 1 && entries[0].2 >= input_size {
        return Err(format!(
            "无进展: 仅生成 1 个分片且大小 {} 字节 >= 输入大小 {} 字节",
            entries[0].2, input_size
        ));
    }
    Ok(entries.into_iter().map(|(_, p, _)| p).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaError;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicU64 as TestAtomicU64;

    static TEST_COUNTER: TestAtomicU64 = TestAtomicU64::new(0);

    fn unique_base(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "video-splitter-unit-{}-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
        ))
    }

    struct TestEnv {
        root: PathBuf,
        input: PathBuf,
        log_dir: PathBuf,
    }

    impl TestEnv {
        fn new(tag: &str) -> Self {
            let root = unique_base(tag);
            let input = root.join("input");
            let log_dir = root.join("logs");
            fs::create_dir_all(&input).unwrap();
            fs::create_dir_all(&log_dir).unwrap();
            Self {
                root,
                input,
                log_dir,
            }
        }

        fn validated(&self, target_mib: u64) -> ValidatedConfig {
            ValidatedConfig {
                input_dir: self.input.clone(),
                target_mib,
                target_bytes: crate::config::mib_to_bytes(target_mib).unwrap(),
                ffmpeg: PathBuf::from("ffmpeg"),
                ffprobe: PathBuf::from("ffprobe"),
                log_dir: self.log_dir.clone(),
            }
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// Fake engine driven by a plan:
    /// - probe returns duration from map by file name prefix, else default.
    /// - segment writes files based on the behavior map.
    struct FakeEngine {
        default_duration: f64,
        probe_fail_names: Vec<String>,
        /// For a given input basename, list of planned attempt behaviors.
        /// Each behavior is a list of (output_file_suffix, size) pairs, or Err.
        plans: HashMap<String, Vec<Result<Vec<(String, u64)>, String>>>,
        /// Fallback behavior when no plan entry remains: split input into two
        /// halves by size.
        calls: HashMap<String, usize>,
        probe_calls: usize,
    }

    impl FakeEngine {
        fn new() -> Self {
            Self {
                default_duration: 10.0,
                probe_fail_names: Vec::new(),
                plans: HashMap::new(),
                calls: HashMap::new(),
                probe_calls: 0,
            }
        }
    }

    impl MediaEngine for FakeEngine {
        fn probe_duration(&mut self, input: &Path, _logger: &mut Logger) -> Result<f64, MediaError> {
            self.probe_calls += 1;
            let name = input
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if self.probe_fail_names.iter().any(|n| name.contains(n)) {
                return Err(MediaError::new("fake probe failure"));
            }
            Ok(self.default_duration)
        }

        fn segment(
            &mut self,
            input: &Path,
            output_pattern: &Path,
            _segment_seconds: f64,
            _logger: &mut Logger,
        ) -> Result<(), MediaError> {
            let key = input
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let call_index = *self.calls.get(&key).unwrap_or(&0);
            self.calls.insert(key.clone(), call_index + 1);
            let dir = output_pattern.parent().unwrap();
            let ext = output_pattern
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();

            if let Some(plan) = self.plans.get(&key) {
                let behavior = plan.get(call_index).or_else(|| plan.last());
                if let Some(behavior) = behavior {
                    match behavior {
                        Ok(items) => {
                            for (suffix, size) in items {
                                let p = dir.join(format!("seg_{}{}", suffix, ext));
                                fs::write(&p, vec![0u8; *size as usize]).unwrap();
                            }
                            return Ok(());
                        }
                        Err(msg) => return Err(MediaError::new(msg.clone())),
                    }
                }
            }

            // Default: split into two halves, keeping each <= half input size.
            let size = fs::metadata(input).map(|m| m.len()).unwrap_or(2);
            let half = (size / 2).max(1);
            fs::write(dir.join(format!("seg_00000{}", ext)), vec![0u8; half as usize]).unwrap();
            fs::write(dir.join(format!("seg_00001{}", ext)), vec![0u8; half as usize]).unwrap();
            Ok(())
        }
    }

    fn make_file(path: &Path, size: usize) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, vec![b'x'; size]).unwrap();
    }

    #[test]
    fn split_success_publishes_parts_and_deletes_source() {
        let env = TestEnv::new("success");
        let v = env.validated(1); // 1 MiB
        let source = env.input.join("lecture.mp4");
        make_file(&source, v.target_bytes as usize + 100);

        let mut engine = FakeEngine::new();
        let report = run_validated_task(&v, &mut engine).unwrap();

        assert_eq!(report.discovered, 1);
        assert_eq!(report.skipped, 0);
        assert_eq!(report.succeeded, 1);
        assert_eq!(report.failed, 0);
        assert!(!source.exists());
        assert_eq!(report.outputs.len(), 2);
        assert!(report.outputs[0].ends_with("lecture_part0001.mp4"));
        assert!(report.outputs[1].ends_with("lecture_part0002.mp4"));
        for out in &report.outputs {
            assert!(out.exists());
            assert!(fs::metadata(out).unwrap().len() <= v.target_bytes);
        }
        // No temp dirs left behind.
        assert!(!env
            .input
            .read_dir()
            .unwrap()
            .any(|e| e.unwrap().file_name().to_string_lossy().starts_with(TEMP_DIR_PREFIX)));
    }

    #[test]
    fn file_equal_to_target_is_skipped_unchanged() {
        let env = TestEnv::new("equal");
        let v = env.validated(1);
        let source = env.input.join("small.mp4");
        make_file(&source, v.target_bytes as usize);

        let mut engine = FakeEngine::new();
        let report = run_validated_task(&v, &mut engine).unwrap();
        assert_eq!(report.discovered, 1);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.succeeded, 0);
        assert_eq!(report.failed, 0);
        assert!(report.outputs.is_empty());
        assert!(source.exists());
        assert_eq!(fs::metadata(&source).unwrap().len(), v.target_bytes);
        assert_eq!(engine.probe_calls, 0);
    }

    #[test]
    fn empty_file_is_skipped() {
        let env = TestEnv::new("empty");
        let v = env.validated(1);
        let source = env.input.join("empty.mp4");
        make_file(&source, 0);
        let mut engine = FakeEngine::new();
        let report = run_validated_task(&v, &mut engine).unwrap();
        assert_eq!(report.skipped, 1);
        assert_eq!(report.failed, 0);
        assert!(source.exists());
    }

    #[test]
    fn retry_halves_duration_and_stops_after_eight_attempts() {
        let env = TestEnv::new("retry");
        let mut logger = Logger::new(&env.log_dir, "retry-test").unwrap();
        let mut seen = Vec::new();
        let result = split_with_retries(
            &env.root.join("work"),
            16.0,
            &mut logger,
            |_dir, duration, _logger| {
                seen.push(duration);
                Err("boom".to_string())
            },
        );
        assert!(result.is_err());
        assert_eq!(seen.len(), MAX_SPLIT_ATTEMPTS);
        assert_eq!(seen, vec![16.0, 8.0, 4.0, 2.0, 1.0, 1.0, 1.0, 1.0]);
        let err = result.err().unwrap();
        assert!(err.contains("8"));
    }

    #[test]
    fn retry_succeeds_on_third_attempt() {
        let env = TestEnv::new("retry-ok");
        let mut logger = Logger::new(&env.log_dir, "retry-ok-test").unwrap();
        let mut count = 0;
        let mut seen = Vec::new();
        let res = split_with_retries(
            &env.root.join("work"),
            8.0,
            &mut logger,
            |dir, duration, _logger| {
                count += 1;
                seen.push(duration);
                if count < 3 {
                    Err("fail".to_string())
                } else {
                    let p = dir.join("seg_00000.mp4");
                    fs::write(&p, b"ok").unwrap();
                    Ok(vec![p])
                }
            },
        )
        .unwrap();
        assert_eq!(seen, vec![8.0, 4.0, 2.0]);
        assert_eq!(res.attempts, 3);
        assert_eq!(res.parts.len(), 1);
    }

    #[test]
    fn no_progress_is_retried_then_fails() {
        let env = TestEnv::new("noprogress");
        let v = env.validated(1);
        let source = env.input.join("stuck.mp4");
        let target = v.target_bytes as usize;
        make_file(&source, target + 100);

        let mut engine = FakeEngine::new();
        // Each attempt writes a single file equal to input size => no progress.
        engine.plans.insert(
            "stuck.mp4".to_string(),
            vec![Ok(vec![("00000".to_string(), (target + 100) as u64)])],
        );
        let report = run_validated_task(&v, &mut engine).unwrap();
        assert_eq!(report.failed, 1);
        assert_eq!(report.succeeded, 0);
        assert!(source.exists(), "source must be preserved on failure");
        assert!(report.outputs.is_empty());
        assert_eq!(*engine.calls.get("stuck.mp4").unwrap(), MAX_SPLIT_ATTEMPTS);
        assert!(report.failures[0].reason.contains("无进展"));
    }

    #[test]
    fn ffmpeg_no_output_is_retried_and_fails_cleanly() {
        let env = TestEnv::new("nooutput");
        let v = env.validated(1);
        let source = env.input.join("emptyout.mp4");
        make_file(&source, v.target_bytes as usize + 50);

        let mut engine = FakeEngine::new();
        engine
            .plans
            .insert("emptyout.mp4".to_string(), vec![Ok(vec![])]);
        let report = run_validated_task(&v, &mut engine).unwrap();
        assert_eq!(report.failed, 1);
        assert!(source.exists());
        assert!(report.outputs.is_empty());
        assert_eq!(*engine.calls.get("emptyout.mp4").unwrap(), MAX_SPLIT_ATTEMPTS);
    }

    #[test]
    fn ffmpeg_failure_is_isolated_to_single_file() {
        let env = TestEnv::new("isolation");
        let v = env.validated(1);
        let target = v.target_bytes as usize;
        let bad = env.input.join("bad.mp4");
        let good = env.input.join("good.mp4");
        let tray = env.input.join("small.mp4");
        make_file(&bad, target + 100);
        make_file(&good, target + 100);
        make_file(&tray, 10);

        let mut engine = FakeEngine::new();
        engine.plans.insert(
            "bad.mp4".to_string(),
            vec![Err("simulated ffmpeg failure".to_string())],
        );

        let report = run_validated_task(&v, &mut engine).unwrap();
        assert_eq!(report.discovered, 3);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.succeeded, 1);
        assert_eq!(report.failed, 1);
        assert!(bad.exists());
        assert!(!good.exists());
        assert!(tray.exists());
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].source, bad);
        assert!(report.failures[0].reason.contains("simulated ffmpeg failure"));
        assert!(report.outputs.iter().all(|p| p.exists()));
    }

    #[test]
    fn metadata_failure_preserves_source_and_continues() {
        let env = TestEnv::new("metadata");
        let v = env.validated(1);
        let target = v.target_bytes as usize;
        let bad = env.input.join("badmeta.mp4");
        let good = env.input.join("good.mp4");
        make_file(&bad, target + 10);
        make_file(&good, target + 10);

        let mut engine = FakeEngine::new();
        engine.probe_fail_names.push("badmeta".to_string());
        let report = run_validated_task(&v, &mut engine).unwrap();
        assert_eq!(report.failed, 1);
        assert_eq!(report.succeeded, 1);
        assert!(bad.exists());
        assert!(!good.exists());
        assert!(report.failures[0].reason.contains("元数据"));
    }

    #[test]
    fn recursive_split_handles_oversized_intermediate_parts() {
        let env = TestEnv::new("recursive");
        let v = env.validated(1); // 1 MiB
        let target = v.target_bytes as usize;
        let source = env.input.join("big.mp4");
        let source_size = target * 3;
        make_file(&source, source_size);

        // First call on big.mp4 returns one oversized part (2.5 MiB) and one
        // small part (0.2 MiB), causing recursion on the oversized part.
        // Recursive call splits oversized into 2 parts <= target.
        let mut engine = FakeEngine::new();
        engine.plans.insert(
            "big.mp4".to_string(),
            vec![Ok(vec![
                ("00000".to_string(), (target * 5 / 2) as u64),
                ("00001".to_string(), (target / 5) as u64),
            ])],
        );
        // The oversized intermediate file is named seg_00000.mp4; plan for it.
        engine.plans.insert(
            "seg_00000.mp4".to_string(),
            vec![Ok(vec![
                ("00000".to_string(), (target * 8 / 10) as u64),
                ("00001".to_string(), (target * 8 / 10) as u64),
            ])],
        );
        // Splitting 2.5 MiB into 0.8+0.8 MiB has no progress check issue (2 parts).

        let report = run_validated_task(&v, &mut engine).unwrap();
        assert_eq!(report.succeeded, 1, "failures: {:?}", report.failures);
        assert_eq!(report.outputs.len(), 3);
        for out in &report.outputs {
            assert!(fs::metadata(out).unwrap().len() <= v.target_bytes);
        }
        // Names remain based on original source and are contiguous.
        assert!(report.outputs[0].ends_with("big_part0001.mp4"));
        assert!(report.outputs[1].ends_with("big_part0002.mp4"));
        assert!(report.outputs[2].ends_with("big_part0003.mp4"));
        assert!(!source.exists());
    }

    #[test]
    fn recursion_limit_reports_failure_and_preserves_source() {
        let env = TestEnv::new("reclimit");
        let v = env.validated(1);
        let target = v.target_bytes as usize;
        let source = env.input.join("endless.mp4");
        make_file(&source, target * 2);

        // Each split produces one big part (99% size) + one tiny part; the big
        // part recurses until the recursion depth guard triggers.
        struct ShrinkEngine;
        impl MediaEngine for ShrinkEngine {
            fn probe_duration(&mut self, _i: &Path, _l: &mut Logger) -> Result<f64, MediaError> {
                Ok(100.0)
            }
            fn segment(
                &mut self,
                input: &Path,
                output_pattern: &Path,
                _s: f64,
                _l: &mut Logger,
            ) -> Result<(), MediaError> {
                let size = fs::metadata(input).map(|m| m.len()).unwrap_or(10);
                let dir = output_pattern.parent().unwrap();
                let ext = output_pattern
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy()))
                    .unwrap_or_default();
                // one large part (99%) + one tiny part; shrinks slowly
                // enough to hit the recursion depth guard.
                let large = ((size as f64) * 0.99) as u64;
                fs::write(dir.join(format!("seg_00000{}", ext)), vec![0u8; large as usize])
                    .unwrap();
                fs::write(dir.join(format!("seg_00001{}", ext)), vec![0u8; 1]).unwrap();
                Ok(())
            }
        }
        let report = run_validated_task(&v, &mut ShrinkEngine).unwrap();
        assert_eq!(report.failed, 1);
        assert!(source.exists());
        assert!(report.outputs.is_empty());
        assert!(report.failures[0].reason.contains("递归"));
    }

    #[test]
    fn collision_names_are_avoided_and_rollback_on_publish_failure() {
        use crate::publish::PublishOutcome;

        struct FailingPublisher {
            inner: FsPublisher,
            fail_on_call: usize,
            calls: std::cell::Cell<usize>,
        }
        impl Publisher for FailingPublisher {
            fn publish_new(&self, src: &Path, dest: &Path) -> Result<PublishOutcome, String> {
                let n = self.calls.get() + 1;
                self.calls.set(n);
                if n == self.fail_on_call {
                    return Err("simulated publish failure".to_string());
                }
                self.inner.publish_new(src, dest)
            }
            fn remove_published(&self, path: &Path) -> Result<(), String> {
                self.inner.remove_published(path)
            }
        }

        let env = TestEnv::new("rollback");
        let v = env.validated(1);
        let target = v.target_bytes as usize;
        let source = env.input.join("clip.mp4");
        make_file(&source, target + 100);

        let publisher = FailingPublisher {
            inner: FsPublisher,
            fail_on_call: 2,
            calls: std::cell::Cell::new(0),
        };
        let mut engine = FakeEngine::new();
        let report = run_validated_task_with(&v, &mut engine, &publisher).unwrap();
        assert_eq!(report.failed, 1);
        assert_eq!(report.succeeded, 0);
        assert!(source.exists(), "source must be preserved on publish failure");
        assert!(report.outputs.is_empty());
        // First published part must have been rolled back.
        assert!(!env.input.join("clip_part0001.mp4").exists());
        assert!(!env.input.join("clip_part0002.mp4").exists());
    }

    #[test]
    fn source_cleanup_failure_keeps_published_outputs_and_reports_failure() {
        use crate::publish::PublishOutcome;
        use std::cell::Cell;

        // Simulate an OS-level source deletion failure: after the second and
        // final part is published, swap the source path with a directory so
        // remove_file fails deterministically on every platform.
        struct SwapSourcePublisher {
            inner: FsPublisher,
            source: PathBuf,
            backup: PathBuf,
            published_count: Cell<usize>,
            expected_parts: usize,
        }
        impl Publisher for SwapSourcePublisher {
            fn publish_new(&self, src: &Path, dest: &Path) -> Result<PublishOutcome, String> {
                let outcome = self.inner.publish_new(src, dest)?;
                if outcome == PublishOutcome::Published {
                    let n = self.published_count.get() + 1;
                    self.published_count.set(n);
                    if n == self.expected_parts {
                        fs::rename(&self.source, &self.backup).unwrap();
                        fs::create_dir(&self.source).unwrap();
                    }
                }
                Ok(outcome)
            }
            fn remove_published(&self, path: &Path) -> Result<(), String> {
                self.inner.remove_published(path)
            }
        }

        let env = TestEnv::new("cleanupfail");
        let v = env.validated(1);
        let target = v.target_bytes as usize;
        let source = env.input.join("locked.mp4");
        make_file(&source, target + 100);

        let publisher = SwapSourcePublisher {
            inner: FsPublisher,
            source: source.clone(),
            backup: env.input.join("locked_backup.mp4"),
            published_count: Cell::new(0),
            expected_parts: 2,
        };
        let mut engine = FakeEngine::new();
        let report = run_validated_task_with(&v, &mut engine, &publisher).unwrap();

        assert_eq!(report.failed, 1);
        assert_eq!(report.succeeded, 0);
        assert_eq!(report.outputs.len(), 2);
        assert_eq!(report.failures[0].kind, FailureKind::SourceCleanup);
        assert!(report.failures[0].reason.contains("源文件清理失败"));
        assert!(report.outputs.iter().all(|p| p.exists()));
        assert!(env.input.join("locked_backup.mp4").exists());
    }
}
