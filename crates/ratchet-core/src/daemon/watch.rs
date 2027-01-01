use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::workspace::resolve_local_or_path_tool;

use super::protocol::{DaemonState, diff_snapshots, prewarm_affected_gates_for_gen, snapshot_tree};

const IGNORED_PREFIXES: &[&str] = &[
    ".git/",
    "target/",
    "node_modules/",
    ".ratchet/",
    ".ruff_cache/",
    ".mypy_cache/",
    ".pytest_cache/",
    "__pycache__/",
    "dist/",
    "build/",
    ".next/",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchBackend {
    InotifyWait,
    FsWatch,
    Poll,
}

#[must_use]
pub fn detect_watch_backend_with(
    os: &str,
    has_inotifywait: bool,
    has_fswatch: bool,
) -> WatchBackend {
    if os == "linux" && has_inotifywait {
        WatchBackend::InotifyWait
    } else if os == "macos" && has_fswatch {
        WatchBackend::FsWatch
    } else {
        WatchBackend::Poll
    }
}

#[must_use]
pub fn detect_watch_backend() -> WatchBackend {
    let cwd = Path::new(".");
    let has_inotify = resolve_local_or_path_tool(cwd, "inotifywait").is_some();
    let has_fswatch = resolve_local_or_path_tool(cwd, "fswatch").is_some();
    detect_watch_backend_with(std::env::consts::OS, has_inotify, has_fswatch)
}

#[must_use]
pub fn parse_watch_event_path(repo_root: &Path, raw_line: &str) -> Option<String> {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    let rel = path
        .strip_prefix(repo_root)
        .unwrap_or(&path)
        .to_string_lossy()
        .replace('\\', "/");
    let norm = rel.trim_start_matches("./").to_owned();
    if norm.is_empty() || norm.starts_with('/') {
        return None;
    }
    if IGNORED_PREFIXES
        .iter()
        .any(|prefix| norm.starts_with(prefix) || norm == prefix.trim_end_matches('/'))
    {
        return None;
    }
    Some(norm)
}

#[must_use]
pub fn os_watcher_args(
    backend: WatchBackend,
    repo_root: &Path,
) -> Option<(&'static str, Vec<String>)> {
    let root_s = repo_root.to_string_lossy().into_owned();
    match backend {
        WatchBackend::InotifyWait => Some((
            "inotifywait",
            vec![
                String::from("-mrq"),
                String::from("--format"),
                String::from("%w%f"),
                String::from("-e"),
                String::from("close_write,create,delete,move"),
                String::from("--exclude"),
                String::from("/(\\.git|target|node_modules|\\.ratchet|\\.ruff_cache)/"),
                root_s,
            ],
        )),
        WatchBackend::FsWatch => Some((
            "fswatch",
            vec![
                String::from("-r"),
                String::from("--exclude"),
                String::from("(\\.git|target|node_modules|\\.ratchet|\\.ruff_cache)"),
                root_s,
            ],
        )),
        WatchBackend::Poll => None,
    }
}

#[derive(Default)]
struct PendingEdits {
    paths: BTreeSet<String>,
    last_edit_at: Option<Instant>,
}

pub(super) struct DebounceState {
    pub(super) generation: AtomicU64,
    is_prewarming: AtomicBool,
    prewarm_seq: AtomicU64,
    pending: Mutex<PendingEdits>,
    cv: Condvar,
}

impl DebounceState {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            generation: AtomicU64::new(0),
            is_prewarming: AtomicBool::new(false),
            prewarm_seq: AtomicU64::new(0),
            pending: Mutex::new(PendingEdits::default()),
            cv: Condvar::new(),
        })
    }

    pub(super) fn record_edits(&self, paths: &[String]) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for p in paths {
            guard.paths.insert(p.clone());
        }
        guard.last_edit_at = Some(Instant::now());
        self.cv.notify_all();
        generation
    }

    pub(super) fn cancel_and_wake(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cv.notify_all();
    }

    fn take_ready(&self, debounce: Duration, running: &AtomicBool) -> Option<(u64, Vec<String>)> {
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if !running.load(Ordering::SeqCst) {
                return None;
            }
            let Some(last) = guard.last_edit_at else {
                let (next, _) = self
                    .cv
                    .wait_timeout(guard, Duration::from_millis(100))
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard = next;
                continue;
            };
            let elapsed = last.elapsed();
            if elapsed >= debounce {
                let generation = self.generation.load(Ordering::SeqCst);
                let paths: Vec<String> = std::mem::take(&mut guard.paths).into_iter().collect();
                guard.last_edit_at = None;
                return Some((generation, paths));
            }
            let wait = debounce.saturating_sub(elapsed);
            let (next, _) = self
                .cv
                .wait_timeout(guard, wait)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next;
        }
    }
}

pub(super) fn next_idle_wait_ms(current_wait_ms: u64, base_poll_ms: u64) -> u64 {
    let max_wait = base_poll_ms.saturating_mul(8).max(4_000);
    current_wait_ms.saturating_mul(2).min(max_wait)
}

fn run_watch_process(
    prog: &str,
    args: &[String],
    repo_root: &Path,
    debounce: &DebounceState,
    running: &AtomicBool,
) {
    let Ok(mut child) = Command::new(prog)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let (tx, rx) = mpsc::channel::<String>();
    let reader_handle = child.stdout.take().map(|stdout| {
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        })
    });
    while running.load(Ordering::SeqCst) {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => {
                if !debounce.is_prewarming.load(Ordering::SeqCst)
                    && let Some(rel) = parse_watch_event_path(repo_root, &line)
                {
                    debounce.record_edits(&[rel]);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    if !running.load(Ordering::SeqCst) {
        drop(reader_handle);
    } else if let Some(h) = reader_handle {
        let _ = h.join();
    }
}

fn spawn_os_watch_thread(
    backend: WatchBackend,
    repo_root: PathBuf,
    debounce: Arc<DebounceState>,
    running: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    let (prog, args) = os_watcher_args(backend, &repo_root)?;
    Some(thread::spawn(move || {
        run_watch_process(prog, &args, &repo_root, &debounce, &running);
    }))
}

fn spawn_poll_thread(
    repo_root: PathBuf,
    poll_ms: u64,
    debounce: Arc<DebounceState>,
    running: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let (mut prev_files, mut prev_git) = snapshot_tree(&repo_root);
        let mut seen_prewarm_seq = debounce.prewarm_seq.load(Ordering::SeqCst);
        let mut pending_resnap = false;
        let step_ms = 50u64;
        let mut wait_ms = poll_ms;
        while running.load(Ordering::SeqCst) {
            let mut slept = 0u64;
            while slept < wait_ms && running.load(Ordering::SeqCst) {
                let chunk = (wait_ms - slept).min(step_ms);
                thread::sleep(Duration::from_millis(chunk));
                slept = slept.saturating_add(chunk);
            }
            if !running.load(Ordering::SeqCst) {
                break;
            }
            let curr_seq = debounce.prewarm_seq.load(Ordering::SeqCst);
            if debounce.is_prewarming.load(Ordering::SeqCst) {
                pending_resnap = true;
                continue;
            }
            if pending_resnap || curr_seq != seen_prewarm_seq {
                let (post_files, post_git) = snapshot_tree(&repo_root);
                prev_files = post_files;
                prev_git = post_git;
                seen_prewarm_seq = curr_seq;
                pending_resnap = false;
                wait_ms = poll_ms;
                continue;
            }
            let (curr_files, curr_git) = snapshot_tree(&repo_root);
            let changed = diff_snapshots(&prev_files, &curr_files);
            if !changed.is_empty() || curr_git != prev_git {
                debounce.record_edits(&changed);
                pending_resnap = true;
                prev_files = curr_files;
                prev_git = curr_git;
                wait_ms = poll_ms;
            } else {
                wait_ms = next_idle_wait_ms(wait_ms, poll_ms);
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_watch_coordinator_with(
    backend: WatchBackend,
    repo_root: PathBuf,
    poll_ms: u64,
    debounce_ms: u64,
    watch_enabled: bool,
    state_arc: Arc<Mutex<DaemonState>>,
    debounce: Arc<DebounceState>,
    running: Arc<AtomicBool>,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    let deb_coord = Arc::clone(&debounce);
    let run_coord = Arc::clone(&running);
    let deb_dur = Duration::from_millis(debounce_ms);
    handles.push(thread::spawn(move || {
        while let Some((expected_gen, changed)) = deb_coord.take_ready(deb_dur, &run_coord) {
            deb_coord.is_prewarming.store(true, Ordering::SeqCst);
            prewarm_affected_gates_for_gen(
                &state_arc,
                &changed,
                &deb_coord.generation,
                expected_gen,
            );
            deb_coord.prewarm_seq.fetch_add(1, Ordering::SeqCst);
            deb_coord.is_prewarming.store(false, Ordering::SeqCst);
        }
    }));
    if watch_enabled {
        if let Some(os_handle) = spawn_os_watch_thread(
            backend,
            repo_root.clone(),
            Arc::clone(&debounce),
            Arc::clone(&running),
        ) {
            handles.push(os_handle);
        } else if poll_ms > 0 {
            handles.push(spawn_poll_thread(repo_root, poll_ms, debounce, running));
        }
    }
    handles
}

pub(super) fn spawn_watch_coordinator(
    repo_root: PathBuf,
    poll_ms: u64,
    debounce_ms: u64,
    watch_enabled: bool,
    state_arc: Arc<Mutex<DaemonState>>,
    debounce: Arc<DebounceState>,
    running: Arc<AtomicBool>,
) -> Vec<JoinHandle<()>> {
    spawn_watch_coordinator_with(
        detect_watch_backend(),
        repo_root,
        poll_ms,
        debounce_ms,
        watch_enabled,
        state_arc,
        debounce,
        running,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_detection_path_filtering_and_watcher_args() {
        assert_eq!(
            detect_watch_backend_with("linux", true, false),
            WatchBackend::InotifyWait
        );
        assert_eq!(
            detect_watch_backend_with("linux", false, true),
            WatchBackend::Poll
        );
        assert_eq!(
            detect_watch_backend_with("macos", false, true),
            WatchBackend::FsWatch
        );
        assert_eq!(
            detect_watch_backend_with("freebsd", true, true),
            WatchBackend::Poll
        );
        let _ = detect_watch_backend();

        let root = Path::new("/repo");
        assert_eq!(parse_watch_event_path(root, ""), None);
        assert_eq!(parse_watch_event_path(root, "/repo/.git/index"), None);
        assert_eq!(parse_watch_event_path(root, "/repo/target/debug/x"), None);
        assert_eq!(parse_watch_event_path(root, "/other/abs.rs"), None);
        assert_eq!(
            parse_watch_event_path(root, "/repo/src/lib.rs"),
            Some(String::from("src/lib.rs"))
        );
        assert_eq!(
            parse_watch_event_path(root, "./src/a.rs"),
            Some(String::from("src/a.rs"))
        );

        assert_eq!(
            os_watcher_args(WatchBackend::InotifyWait, root).map(|(p, _)| p),
            Some("inotifywait")
        );
        assert_eq!(
            os_watcher_args(WatchBackend::FsWatch, root).map(|(p, _)| p),
            Some("fswatch")
        );
        assert_eq!(os_watcher_args(WatchBackend::Poll, root), None);
        assert_eq!(next_idle_wait_ms(500, 500), 1000);
        assert_eq!(next_idle_wait_ms(3000, 500), 4000);
    }

    #[test]
    fn debounce_coalesces_rapid_edits_and_wakes_on_stop() {
        let deb = DebounceState::new();
        let running = AtomicBool::new(true);
        let g1 = deb.record_edits(&[String::from("src/a.rs")]);
        let g2 = deb.record_edits(&[String::from("src/b.rs")]);
        assert!(g2 > g1);
        let ready = deb.take_ready(Duration::from_millis(20), &running);
        assert_eq!(
            ready,
            Some((g2, vec![String::from("src/a.rs"), String::from("src/b.rs")]))
        );
        running.store(false, Ordering::SeqCst);
        deb.cancel_and_wake();
        assert_eq!(deb.take_ready(Duration::from_millis(20), &running), None);
    }

    #[test]
    fn run_watch_process_records_edits_filters_ignored_and_kills_on_stop() {
        let root = Path::new("/repo");
        let deb = DebounceState::new();
        let running = Arc::new(AtomicBool::new(true));
        let deb_t = Arc::clone(&deb);
        let run_t = Arc::clone(&running);
        let args = vec![
            String::from("-c"),
            String::from("echo /repo/src/a.rs; echo /repo/.git/index; sleep 5"),
        ];
        let handle = thread::spawn(move || {
            run_watch_process("sh", &args, root, &deb_t, &run_t);
        });
        let ready = deb.take_ready(Duration::from_millis(30), &running);
        assert_eq!(ready.map(|(_, p)| p), Some(vec![String::from("src/a.rs")]));
        running.store(false, Ordering::SeqCst);
        deb.cancel_and_wake();
        assert!(handle.join().is_ok());

        let running2 = AtomicBool::new(true);
        run_watch_process(
            "__ratchet_no_such_watcher__",
            &[],
            root,
            &DebounceState::new(),
            &running2,
        );

        let running3 = Arc::new(AtomicBool::new(true));
        let deb3 = DebounceState::new();
        let short_args = vec![String::from("-c"), String::from("echo /repo/src/b.rs")];
        run_watch_process("sh", &short_args, root, &deb3, &running3);
        let ready3 = deb3.take_ready(Duration::from_millis(5), &running3);
        assert_eq!(ready3.map(|(_, p)| p), Some(vec![String::from("src/b.rs")]));

        let state = Arc::new(Mutex::new(DaemonState::new(
            root.to_path_buf(),
            PathBuf::from("/tmp/none.sock"),
        )));
        let run4 = Arc::new(AtomicBool::new(false));
        let deb4 = DebounceState::new();
        let handles = spawn_watch_coordinator_with(
            WatchBackend::InotifyWait,
            root.to_path_buf(),
            0,
            10,
            true,
            state,
            deb4,
            run4,
        );
        for h in handles {
            assert!(h.join().is_ok());
        }
    }
}
