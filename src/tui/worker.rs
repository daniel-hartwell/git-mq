//! Dedicated background worker thread for `git mq ui`.
//!
//! Keeps 100% of `git` subprocesses (`load_state`, `wt_dag`, `git status` across
//! worktrees, `git show` commit/diff lookups) and filesystem scans (`flywheel`,
//! `activity.jsonl`) off the UI thread so arrow-key navigation, mouse clicks,
//! and hover effects stay sub-millisecond even on large monorepos.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::core::state::{ItemState, QueueState};
use crate::engine::git::GitRepo;
use crate::engine::lock::MqPaths;
use crate::engine::store::load_state;
use crate::engine::wt::{self, DagReport, LeaseState};

use super::activity;
use super::swimlanes::{load_flywheel_snapshot, FlywheelSnapshot};
use super::{ExtraKind, ExtraWorktree};

const REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const EXTRAS_INTERVAL: Duration = Duration::from_secs(3);

pub(super) enum BgRequest {
    RefreshNow,
    Inspect { rev: String, need_diff: bool },
    Activity { name: String, path: PathBuf },
}

pub(super) struct BgSnapshot {
    pub queue: QueueState,
    pub dag: DagReport,
    pub flywheel: FlywheelSnapshot,
    pub blocked: Vec<(String, String)>,
    pub extras: Option<Vec<ExtraWorktree>>,
    pub lease_dirty: Option<HashMap<String, usize>>,
}

pub(super) enum BgUpdate {
    Snapshot(Box<BgSnapshot>),
    Inspector {
        rev: String,
        commit: Option<(Option<String>, String)>,
        diff: Option<String>,
    },
    Activity {
        name: String,
        activity: Option<activity::Activity>,
    },
}

pub(super) struct BgWorker {
    req_tx: Option<Sender<BgRequest>>,
    upd_rx: Receiver<BgUpdate>,
    handle: Option<JoinHandle<()>>,
}

impl BgWorker {
    pub fn spawn(
        repo: GitRepo,
        paths: MqPaths,
        target_branch: String,
        batch_size: usize,
    ) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<BgRequest>();
        let (upd_tx, upd_rx) = mpsc::channel::<BgUpdate>();

        let handle = thread::Builder::new()
            .name("git-mq-ui-bg".into())
            .spawn(move || {
                worker_loop(repo, paths, target_branch, batch_size, req_rx, upd_tx);
            })
            .ok();

        Self {
            req_tx: Some(req_tx),
            upd_rx,
            handle,
        }
    }

    pub fn send(&self, req: BgRequest) {
        if let Some(ref tx) = self.req_tx {
            let _ = tx.send(req);
        }
    }

    pub fn try_recv(&self) -> Option<BgUpdate> {
        self.upd_rx.try_recv().ok()
    }
}

impl Drop for BgWorker {
    fn drop(&mut self) {
        // Closing the request channel signals the worker thread to exit promptly.
        self.req_tx.take();
        // Detach rather than blocking UI exit if a slow git status is mid-flight.
        let _ = self.handle.take();
    }
}

fn worker_loop(
    repo: GitRepo,
    paths: MqPaths,
    target_branch: String,
    batch_size: usize,
    req_rx: Receiver<BgRequest>,
    upd_tx: Sender<BgUpdate>,
) {
    let mut last_refresh = Instant::now() - REFRESH_INTERVAL;
    let mut last_extras = Instant::now() - EXTRAS_INTERVAL;

    loop {
        let wait = REFRESH_INTERVAL.saturating_sub(last_refresh.elapsed());
        let mut force_refresh = false;
        let mut pending_inspect: Option<(String, bool)> = None;
        let mut pending_activity: Option<(String, PathBuf)> = None;

        match req_rx.recv_timeout(wait) {
            Ok(req) => {
                collect_req(
                    req,
                    &mut force_refresh,
                    &mut pending_inspect,
                    &mut pending_activity,
                );
                // Coalesce burst requests so rapid arrowing only inspects the latest item.
                while let Ok(next) = req_rx.try_recv() {
                    collect_req(
                        next,
                        &mut force_refresh,
                        &mut pending_inspect,
                        &mut pending_activity,
                    );
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        if let Some((rev, need_diff)) = pending_inspect {
            let commit = Some(repo.commit_title_and_body(&rev));
            let diff = if need_diff {
                Some(
                    repo.show_diff_summary(&rev)
                        .unwrap_or_else(|e| format!("unable to load diff: {e}")),
                )
            } else {
                None
            };
            if upd_tx
                .send(BgUpdate::Inspector { rev, commit, diff })
                .is_err()
            {
                break;
            }
        }

        if let Some((name, path)) = pending_activity {
            let act = activity::load(&path);
            if upd_tx
                .send(BgUpdate::Activity {
                    name,
                    activity: act,
                })
                .is_err()
            {
                break;
            }
        }

        if force_refresh || last_refresh.elapsed() >= REFRESH_INTERVAL {
            let queue = load_state(&paths, &repo, &target_branch, "", batch_size);
            let dag = wt::wt_dag(&repo, &paths).unwrap_or_default();
            let flywheel = load_flywheel_snapshot(repo.root());
            let blocked = if queue.items.iter().any(|i| i.state == ItemState::Queued) {
                crate::engine::claim::blocked_items(&paths, &queue)
            } else {
                Vec::new()
            };
            let (extras, lease_dirty) =
                if force_refresh || last_extras.elapsed() >= EXTRAS_INTERVAL {
                    let e = load_extra_worktrees_parallel(&repo, &dag);
                    let d = load_lease_dirty_parallel(&dag);
                    last_extras = Instant::now();
                    (Some(e), Some(d))
                } else {
                    (None, None)
                };
            last_refresh = Instant::now();
            if upd_tx
                .send(BgUpdate::Snapshot(Box::new(BgSnapshot {
                    queue,
                    dag,
                    flywheel,
                    blocked,
                    extras,
                    lease_dirty,
                })))
                .is_err()
            {
                break;
            }
        }
    }
}

fn collect_req(
    req: BgRequest,
    force_refresh: &mut bool,
    pending_inspect: &mut Option<(String, bool)>,
    pending_activity: &mut Option<(String, PathBuf)>,
) {
    match req {
        BgRequest::RefreshNow => *force_refresh = true,
        BgRequest::Inspect { rev, need_diff } => {
            *pending_inspect = Some((rev, need_diff));
        }
        BgRequest::Activity { name, path } => {
            *pending_activity = Some((name, path));
        }
    }
}

fn canon(p: &std::path::Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn count_dirty(path: &std::path::Path) -> usize {
    GitRepo::run_git(path, &["status", "--porcelain"])
        .map(|o| o.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

/// Parallel version of `load_extra_worktrees`: scans `git status --porcelain`
/// across parked/unmanaged worktrees concurrently inside the background thread.
pub(super) fn load_extra_worktrees_parallel(repo: &GitRepo, dag: &DagReport) -> Vec<ExtraWorktree> {
    let Ok(list) = repo.list_worktrees() else {
        return Vec::new();
    };
    let mut occupied = std::collections::HashSet::new();
    for n in dag.nodes.iter().filter(|n| n.state != LeaseState::Reaped) {
        occupied.insert(canon(std::path::Path::new(&n.path)));
        if let Some(a) = n.alias_path.as_deref() {
            occupied.insert(canon(std::path::Path::new(a)));
        }
    }
    let candidates: Vec<_> = list
        .into_iter()
        .skip(1)
        .filter(|info| {
            !info.prunable
                && !info.path.components().any(|c| c.as_os_str() == ".git")
                && !occupied.contains(&canon(&info.path))
        })
        .collect();

    let mut out: Vec<ExtraWorktree> = thread::scope(|s| {
        let handles: Vec<_> = candidates
            .into_iter()
            .map(|info| {
                s.spawn(move || {
                    let name = info
                        .path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("?")
                        .to_string();
                    let kind = if name.starts_with("wt-slot-") {
                        ExtraKind::Parked
                    } else {
                        ExtraKind::Unmanaged
                    };
                    let dirty = count_dirty(&info.path);
                    ExtraWorktree {
                        name,
                        path: info.path.to_string_lossy().into_owned(),
                        branch: info.branch,
                        head: info.head,
                        kind,
                        dirty,
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    out.sort_by(|a, b| {
        (a.kind == ExtraKind::Parked, &a.name).cmp(&(b.kind == ExtraKind::Parked, &b.name))
    });
    out
}

/// Parallel version of `load_lease_dirty`: scans uncommitted counts across all
/// live leased worktrees concurrently instead of serially.
pub(super) fn load_lease_dirty_parallel(dag: &DagReport) -> HashMap<String, usize> {
    let live: Vec<(&str, &str)> = dag
        .nodes
        .iter()
        .filter(|n| n.state != LeaseState::Reaped && !n.landed)
        .map(|n| (n.name.as_str(), n.path.as_str()))
        .collect();

    thread::scope(|s| {
        let handles: Vec<_> = live
            .into_iter()
            .map(|(name, path)| {
                s.spawn(move || {
                    let dirty = count_dirty(std::path::Path::new(path));
                    (name.to_string(), dirty)
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn bg_worker_delivers_snapshot_and_inspector_asynchronously() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("repo");
        fs::create_dir_all(&dir).unwrap();
        run_git(&dir, &["init", "-b", "main"]);
        run_git(&dir, &["config", "user.name", "Test"]);
        run_git(&dir, &["config", "user.email", "test@example.com"]);
        run_git(&dir, &["config", "commit.gpgsign", "false"]);
        fs::write(dir.join("hello.txt"), "hello\n").unwrap();
        run_git(&dir, &["add", "."]);
        run_git(&dir, &["commit", "-m", "feat: fast background worker"]);

        let repo = GitRepo::discover(&dir).unwrap();
        let paths = MqPaths::from_common_dir(repo.common_dir());
        let sha = repo.rev_parse("HEAD").unwrap();

        let worker = BgWorker::spawn(repo, paths, "main".into(), 4);
        worker.send(BgRequest::Inspect {
            rev: sha.clone(),
            need_diff: true,
        });

        let mut got_snap = false;
        let mut got_inspect = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !(got_snap && got_inspect) {
            if let Some(upd) = worker.try_recv() {
                match upd {
                    BgUpdate::Snapshot(snap) => {
                        assert_eq!(snap.queue.target_branch, "main");
                        got_snap = true;
                    }
                    BgUpdate::Inspector { rev, commit, diff } => {
                        assert_eq!(rev, sha);
                        assert_eq!(
                            commit.and_then(|(t, _)| t).as_deref(),
                            Some("feat: fast background worker")
                        );
                        assert!(diff.unwrap_or_default().contains("hello.txt"));
                        got_inspect = true;
                    }
                    BgUpdate::Activity { .. } => {}
                }
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(got_snap, "expected background Snapshot update");
        assert!(got_inspect, "expected background Inspector update");
    }
}
