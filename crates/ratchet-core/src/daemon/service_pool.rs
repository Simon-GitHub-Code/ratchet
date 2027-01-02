use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use super::DaemonError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServicePoolConfig {
    pub program: String,
    pub args: Vec<String>,
    pub max_warm: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServicePoolStats {
    pub spawned: u64,
    pub reused: u64,
    pub active: usize,
    pub idle: usize,
}

struct PoolInner {
    cfg: ServicePoolConfig,
    idle: Vec<Child>,
    spawned: u64,
    reused: u64,
    active: usize,
    shut_down: bool,
}

fn lock_pool(inner: &Mutex<PoolInner>) -> std::sync::MutexGuard<'_, PoolInner> {
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn reap_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[derive(Clone)]
pub struct WarmServicePool {
    inner: Arc<Mutex<PoolInner>>,
}

pub struct ServiceLease {
    inner: Arc<Mutex<PoolInner>>,
    child: Option<Child>,
}

impl ServiceLease {
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }
}

impl Drop for ServiceLease {
    fn drop(&mut self) {
        let _ = self.child.take().map(|mut child| {
            let mut guard = lock_pool(&self.inner);
            guard.active = guard.active.saturating_sub(1);
            let alive = child.try_wait().is_ok_and(|s| s.is_none());
            if !guard.shut_down && alive && guard.idle.len() < guard.cfg.max_warm {
                guard.idle.push(child);
            } else {
                drop(guard);
                reap_child(&mut child);
            }
        });
    }
}

impl WarmServicePool {
    #[must_use]
    pub fn new(cfg: ServicePoolConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PoolInner {
                cfg,
                idle: Vec::new(),
                spawned: 0,
                reused: 0,
                active: 0,
                shut_down: false,
            })),
        }
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn acquire(&self) -> Result<ServiceLease, DaemonError> {
        let cfg = {
            let mut guard = lock_pool(&self.inner);
            if guard.shut_down {
                return Err(DaemonError::Io(String::from("service pool shut down")));
            }
            while let Some(mut child) = guard.idle.pop() {
                if child.try_wait().is_ok_and(|s| s.is_none()) {
                    guard.reused += 1;
                    guard.active += 1;
                    return Ok(ServiceLease {
                        inner: Arc::clone(&self.inner),
                        child: Some(child),
                    });
                }
                let _ = child.wait();
            }
            guard.cfg.clone()
        };
        let spawned = Command::new(&cfg.program)
            .args(&cfg.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| DaemonError::Io(format!("cannot spawn {}: {err}", cfg.program)))?;
        let mut guard = lock_pool(&self.inner);
        guard.spawned += 1;
        guard.active += 1;
        Ok(ServiceLease {
            inner: Arc::clone(&self.inner),
            child: Some(spawned),
        })
    }

    #[must_use]
    pub fn stats(&self) -> ServicePoolStats {
        let guard = lock_pool(&self.inner);
        ServicePoolStats {
            spawned: guard.spawned,
            reused: guard.reused,
            active: guard.active,
            idle: guard.idle.len(),
        }
    }

    pub fn shutdown(&self) {
        let children: Vec<Child> = {
            let mut guard = lock_pool(&self.inner);
            guard.shut_down = true;
            std::mem::take(&mut guard.idle)
        };
        for mut child in children {
            reap_child(&mut child);
        }
    }
}

impl Drop for WarmServicePool {
    fn drop(&mut self) {
        if Arc::strong_count(&self.inner) == 1 {
            self.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleep_pool(max_warm: usize) -> WarmServicePool {
        WarmServicePool::new(ServicePoolConfig {
            program: String::from("/bin/sh"),
            args: vec![String::from("-c"), String::from("sleep 30")],
            max_warm,
        })
    }

    #[test]
    fn warm_service_pool_reuses_and_reaps_children_with_zero_orphans() {
        let pool = sleep_pool(1);
        let mut pid1 = None;
        assert!(pool.acquire().is_ok_and(|first| {
            pid1 = first.pid();
            pid1.is_some()
        }));
        assert!(pool.acquire().is_ok_and(|second| {
            let st = pool.stats();
            let overflow_ok = pool.acquire().is_ok_and(|overflow| overflow.pid() != pid1);
            second.pid() == pid1
                && st.spawned == 1
                && st.reused == 1
                && st.active == 1
                && overflow_ok
        }));
        assert_eq!(pool.stats().idle, 1);

        let clone_ref = pool.clone();
        drop(pool);
        clone_ref.shutdown();
        assert!(clone_ref.acquire().is_err());

        let dead_pool = WarmServicePool::new(ServicePoolConfig {
            program: String::from("/bin/sh"),
            args: vec![String::from("-c"), String::from("sleep 0.08")],
            max_warm: 1,
        });
        assert!(dead_pool.acquire().is_ok());
        std::thread::sleep(std::time::Duration::from_millis(160));
        assert!(dead_pool.acquire().is_ok());
        dead_pool.shutdown();

        let bad_pool = WarmServicePool::new(ServicePoolConfig {
            program: String::from("__nonexistent_ratchet_pool_bin__"),
            args: Vec::new(),
            max_warm: 1,
        });
        assert!(bad_pool.acquire().is_err());

        let held_pool = sleep_pool(2);
        let mut held_pid = 0_u32;
        assert!(held_pool.acquire().is_ok_and(|held| {
            held_pid = held.pid().unwrap_or(0);
            held_pool.shutdown();
            held_pid > 0
        }));
        assert!(!std::path::Path::new(&format!("/proc/{held_pid}")).exists());
    }
}
