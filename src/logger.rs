use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::task::TaskError;

/// Simple task-scoped logger. Every physical log line begins with the task id
/// so logs can be searched/associated by task identifier.
pub type LogCallback = Box<dyn FnMut(&str) + Send + 'static>;

pub struct Logger {
    task_id: String,
    path: PathBuf,
    file: File,
    started: Instant,
    callback: Option<LogCallback>,
}

impl Logger {
    pub fn new(log_dir: &Path, task_id: &str) -> Result<Self, TaskError> {
        Self::new_with_callback(log_dir, task_id, None)
    }

    pub fn new_with_callback(
        log_dir: &Path,
        task_id: &str,
        callback: Option<LogCallback>,
    ) -> Result<Self, TaskError> {
        fs::create_dir_all(log_dir).map_err(|e| {
            TaskError::Logging(format!("无法创建日志目录 {}: {}", log_dir.display(), e))
        })?;
        let path = log_dir.join(format!("{}.log", task_id));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| TaskError::Logging(format!("无法创建日志文件 {}: {}", path.display(), e)))?;
        Ok(Self {
            task_id: task_id.to_string(),
            path,
            file,
            started: Instant::now(),
            callback,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn log(&mut self, level: &str, message: impl AsRef<str>) {
        let elapsed = self.started.elapsed().as_millis();
        let msg = message.as_ref();
        let mut out = String::new();
        let mut any = false;
        for line in msg.lines() {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            out.push_str(&format!(
                "[{}] [{}] [+{}ms] {}\n",
                self.task_id, level, elapsed, line
            ));
            any = true;
        }
        if !any {
            out.push_str(&format!(
                "[{}] [{}] [+{}ms] \n",
                self.task_id, level, elapsed
            ));
        }
        if let Err(e) = self.file.write_all(out.as_bytes()) {
            eprintln!("警告: 写入日志文件失败: {}", e);
        }
        let _ = self.file.flush();
        if let Some(callback) = self.callback.as_mut() {
            callback(&out);
        }
    }

    pub fn info(&mut self, message: impl AsRef<str>) {
        self.log("INFO", message);
    }

    pub fn warn(&mut self, message: impl AsRef<str>) {
        self.log("WARN", message);
    }

    pub fn error(&mut self, message: impl AsRef<str>) {
        self.log("ERROR", message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn every_log_line_contains_task_id() {
        let base = std::env::temp_dir().join(format!(
            "video-splitter-logger-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut logger = Logger::new(&base, "task-abc").unwrap();
        logger.info("line one\nline two");
        let content = fs::read_to_string(logger.path()).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.contains("[task-abc]")));
        assert!(lines[0].contains("line one"));
        assert!(lines[1].contains("line two"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn callback_receives_streamed_log_chunks() {
        use std::sync::{Arc, Mutex};

        let base = std::env::temp_dir().join(format!(
            "video-splitter-logger-cb-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let collected = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&collected);
        let mut logger = Logger::new_with_callback(
            &base,
            "task-cb",
            Some(Box::new(move |chunk| {
                sink.lock().unwrap().push(chunk.to_string());
            })),
        )
        .unwrap();
        logger.info("streamed message");
        let chunks = collected.lock().unwrap();
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].contains("[task-cb]"));
        assert!(chunks[0].contains("streamed message"));
        drop(chunks);
        let _ = fs::remove_dir_all(&base);
    }
}
