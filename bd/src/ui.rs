//! Progress reporting: macOS notifications (osascript, works everywhere,
//! no helper app) plus a status file and a log the user can read.
use crate::store::DataDir;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Instant;

/// True if a `BD_QUIET` value asks for no banners (set and not empty or "0").
fn quiet_value(v: Option<&str>) -> bool {
    v.is_some_and(|v| !v.is_empty() && v != "0")
}

/// Record `title: message` in the status file and, unless `BD_QUIET` is set, show a notification.
pub fn notify(data: &DataDir, title: &str, message: &str) {
    let _ = std::fs::write(data.file("progress.txt"), format!("{title}: {message}\n"));
    if cfg!(test) || quiet_value(std::env::var("BD_QUIET").ok().as_deref()) {
        return;
    }
    let clean = |s: &str| {
        s.replace(['"', '\\'], "'")
            .chars()
            .take(120)
            .collect::<String>()
    };
    let _ = Command::new("osascript")
        .args([
            "-e",
            &format!(
                "display notification \"{}\" with title \"BetterDict\" subtitle \"{}\"",
                clean(message),
                clean(title)
            ),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Reports a long job as notifications at each tenth of progress, with an ETA.
#[derive(Debug)]
pub struct Progress {
    data: DataDir,
    title: String,
    start: Instant,
    last_decile: i64,
}

impl Progress {
    /// Announce the start of the job `title`.
    pub fn new(data: &DataDir, title: &str) -> Self {
        notify(data, title, "started");
        Progress {
            data: data.clone(),
            title: title.into(),
            start: Instant::now(),
            last_decile: -1,
        }
    }
    /// Report `done` of `total` units, if that crosses a tenth.
    pub fn update(&mut self, done: usize, total: usize, msg: &str) {
        let pct = if total == 0 {
            100.0
        } else {
            done as f64 * 100.0 / total as f64
        };
        let decile = (pct as i64) / 10;
        if decile <= self.last_decile {
            return;
        }
        self.last_decile = decile;
        let el = self.start.elapsed().as_secs_f64();
        let rem = (el * 100.0 / pct.max(0.01) - el) as u64;
        notify(
            &self.data,
            &self.title,
            &format!(
                "{}%  [ETA {:02}:{:02}] {}",
                pct as i64,
                rem / 60,
                rem % 60,
                msg
            ),
        );
    }
    /// Announce completion.
    pub fn done(&self) {
        notify(&self.data, &self.title, "done");
    }
}

/// Append `line` to `import.log`.
pub fn log_line(data: &DataDir, line: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data.file("import.log"))
    {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::quiet_value;

    #[test]
    fn quiet_env_values() {
        assert!(!quiet_value(None));
        assert!(!quiet_value(Some("")));
        assert!(!quiet_value(Some("0")));
        assert!(quiet_value(Some("1")));
        assert!(quiet_value(Some("yes")));
    }
}
