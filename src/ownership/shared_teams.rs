use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::{project::Team, yaml::NodeLimit};

type Key = (Vec<String>, NodeLimit);
type TeamsByGithubTeam = HashMap<String, Arc<Team>>;
type Cache = HashMap<Key, (u64, Arc<TeamsByGithubTeam>)>;

// Bumped by `clear` before it tries the lock, so entries stored earlier are ignored even when it can't remove them.
static GENERATION: AtomicU64 = AtomicU64::new(0);

// A child forked while another thread held this lock would wait on it forever, so it is only ever tried, never waited on.
// A thread that loses the race reloads the team files and gets teams nothing else shares; a child forked with the lock held never caches.
// Not a `LazyLock`: a first initialization in progress at the fork would hang the child the same way.
static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// Teams are cached under `team_file_globs` and `node_limit` exactly as given, so relative globs are read from the working
/// directory at load time and the result is reused after it changes. A team file that fails to parse is skipped, and the load
/// is still cached until `clear`.
pub(crate) fn shared_teams_by_github_team(team_file_globs: &[String], node_limit: &NodeLimit) -> Arc<HashMap<String, Arc<Team>>> {
    let key = (team_file_globs.to_vec(), node_limit.clone());
    if let Some(teams) = cached(&key) {
        return teams;
    }
    let generation = GENERATION.load(Ordering::SeqCst);
    let teams = Arc::new(load_teams_by_github_team(team_file_globs, node_limit));
    cache_shared_teams(key, teams, generation)
}

pub(crate) fn clear() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    if let Some(mut cache) = try_cache() {
        *cache = None;
    }
}

fn try_cache() -> Option<MutexGuard<'static, Option<Cache>>> {
    match CACHE.try_lock() {
        Ok(cache) => Some(cache),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn cached(key: &Key) -> Option<Arc<TeamsByGithubTeam>> {
    let cache = try_cache()?;
    let (generation, teams) = cache.as_ref()?.get(key)?;
    (*generation == GENERATION.load(Ordering::SeqCst)).then(|| Arc::clone(teams))
}

// Returns the teams to use. Threads that load at once keep the first entry stored, so the process holds one copy.
fn cache_shared_teams(key: Key, teams: Arc<TeamsByGithubTeam>, generation: u64) -> Arc<TeamsByGithubTeam> {
    let Some(mut cache) = try_cache() else {
        return teams;
    };
    if generation != GENERATION.load(Ordering::SeqCst) {
        return teams;
    }
    let cache = cache.get_or_insert_with(HashMap::new);
    match cache.get(&key) {
        Some((stored, existing)) if *stored == generation => Arc::clone(existing),
        _ => {
            cache.insert(key, (generation, Arc::clone(&teams)));
            teams
        }
    }
}

fn load_teams_by_github_team(team_file_globs: &[String], node_limit: &NodeLimit) -> TeamsByGithubTeam {
    let mut teams = HashMap::new();
    for glob in team_file_globs {
        match glob::glob(glob) {
            Ok(paths) => {
                for path in paths.filter_map(Result::ok) {
                    let team = match Team::from_team_file_path(path.clone(), node_limit) {
                        Ok(team) => team,
                        Err(e) => {
                            eprintln!("Error parsing team file: {e:?}, path: {}", path.display());
                            continue;
                        }
                    };
                    teams.insert(team.github_team.clone(), Arc::new(team));
                }
            }
            Err(e) => {
                eprintln!("Failed to read glob pattern '{}': {}", glob, e);
                continue;
            }
        }
    }

    teams
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::PoisonError,
    };

    use super::*;
    use crate::common_test::tests::TEAM_CACHE_TEST_LOCK;

    fn valid_project() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/valid_project")
    }

    fn team_file_globs(project_root: &Path) -> Vec<String> {
        vec![format!("{}/config/teams/**/*.yml", project_root.display())]
    }

    #[test]
    fn test_one_copy_of_each_team_is_shared_across_threads() {
        let _guard = TEAM_CACHE_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let globs = team_file_globs(&valid_project());
        let payroll = || Arc::clone(&shared_teams_by_github_team(&globs, &NodeLimit::default())["@PayrollTeam"]);

        let here = payroll();
        let there = std::thread::scope(|scope| scope.spawn(payroll).join().unwrap());

        assert_eq!(here.name, "Payroll");
        assert!(Arc::ptr_eq(&here, &there));
    }

    #[test]
    fn test_clear_reaches_every_thread() {
        let _guard = TEAM_CACHE_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let temp_dir = tempfile::tempdir().unwrap();
        let teams_dir = temp_dir.path().join("config/teams");
        fs::create_dir_all(&teams_dir).unwrap();
        for entry in fs::read_dir(valid_project().join("config/teams")).unwrap() {
            let path = entry.unwrap().path();
            fs::copy(&path, teams_dir.join(path.file_name().unwrap())).unwrap();
        }
        let globs = team_file_globs(temp_dir.path());
        let payroll_name = || {
            shared_teams_by_github_team(&globs, &NodeLimit::default())["@PayrollTeam"]
                .name
                .clone()
        };

        assert_eq!(payroll_name(), "Payroll");
        let payroll_yml = teams_dir.join("payroll.yml");
        let renamed = fs::read_to_string(&payroll_yml)
            .unwrap()
            .replace("name: Payroll", "name: Renamed Payroll");
        fs::write(&payroll_yml, renamed).unwrap();
        assert_eq!(payroll_name(), "Payroll", "the teams are loaded once until cleared");

        std::thread::scope(|scope| {
            scope.spawn(clear);
        });
        assert_eq!(payroll_name(), "Renamed Payroll");
    }

    #[test]
    fn test_a_clear_during_a_load_is_not_undone_by_its_result() {
        let _guard = TEAM_CACHE_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let key: Key = (vec!["/clear-during-load/config/teams/**/*.yml".to_string()], NodeLimit::default());

        let generation = GENERATION.load(Ordering::SeqCst);
        clear();
        cache_shared_teams(key.clone(), Arc::default(), generation);
        assert!(!stored(&key), "a load that started before the clear must not be stored");
        assert!(cached(&key).is_none());

        cache_shared_teams(key.clone(), Arc::default(), GENERATION.load(Ordering::SeqCst));
        assert!(cached(&key).is_some());
        clear();
    }

    #[test]
    fn test_loads_racing_to_store_end_up_sharing_the_first_one_stored() {
        let _guard = TEAM_CACHE_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let key: Key = (vec!["/racing-loads/config/teams/**/*.yml".to_string()], NodeLimit::default());
        let generation = GENERATION.load(Ordering::SeqCst);

        let first = cache_shared_teams(key.clone(), Arc::default(), generation);
        let second = cache_shared_teams(key.clone(), Arc::default(), generation);

        assert!(Arc::ptr_eq(&first, &second), "the later load takes the entry already stored");
        assert!(Arc::ptr_eq(&cached(&key).unwrap(), &first));
        clear();
    }

    #[test]
    fn test_a_clear_that_cannot_take_the_lock_still_drops_older_entries() {
        let _guard = TEAM_CACHE_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let key: Key = (vec!["/clear-while-locked/config/teams/**/*.yml".to_string()], NodeLimit::default());
        cache_shared_teams(key.clone(), Arc::default(), GENERATION.load(Ordering::SeqCst));
        assert!(cached(&key).is_some());

        let held = try_cache().unwrap();
        clear();
        drop(held);

        assert!(stored(&key), "the clear couldn't remove the entry");
        assert!(cached(&key).is_none(), "but the entry is from before the clear");
        clear();
    }

    fn stored(key: &Key) -> bool {
        try_cache().unwrap().as_ref().is_some_and(|cache| cache.contains_key(key))
    }

    #[test]
    fn test_a_broken_team_file_is_skipped_and_the_load_is_kept() {
        let _guard = TEAM_CACHE_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let temp_dir = tempfile::tempdir().unwrap();
        let teams_dir = temp_dir.path().join("config/teams");
        fs::create_dir_all(&teams_dir).unwrap();
        fs::copy(valid_project().join("config/teams/payroll.yml"), teams_dir.join("payroll.yml")).unwrap();
        fs::write(teams_dir.join("broken.yml"), "name: Broken\ngithub:\n  team: '@BrokenTeam\n").unwrap();
        let globs = team_file_globs(temp_dir.path());
        let load = || shared_teams_by_github_team(&globs, &NodeLimit::default());

        let first = load();
        assert!(first.contains_key("@PayrollTeam"));
        assert!(!first.contains_key("@BrokenTeam"));

        fs::write(teams_dir.join("broken.yml"), "name: Broken\ngithub:\n  team: '@BrokenTeam'\n").unwrap();
        assert!(Arc::ptr_eq(&load(), &first), "a load that skipped a team file is still cached");

        clear();
        assert!(load().contains_key("@BrokenTeam"));
    }

    #[cfg(unix)]
    #[test]
    fn test_a_child_forked_while_another_thread_holds_the_lock_still_gets_teams() {
        use std::{
            panic::{self, AssertUnwindSafe},
            sync::mpsc,
            time::{Duration, Instant},
        };

        const CHILD_TIMEOUT: Duration = Duration::from_secs(10);

        fn wait_for(child: libc::pid_t) -> Option<i32> {
            let started = Instant::now();
            let mut status = 0;
            loop {
                match unsafe { libc::waitpid(child, &mut status, libc::WNOHANG) } {
                    0 if started.elapsed() < CHILD_TIMEOUT => std::thread::sleep(Duration::from_millis(50)),
                    0 => {
                        unsafe {
                            libc::kill(child, libc::SIGKILL);
                            libc::waitpid(child, &mut status, 0);
                        }
                        return None;
                    }
                    waited if waited == child && libc::WIFEXITED(status) => return Some(libc::WEXITSTATUS(status)),
                    _ => return Some(-1),
                }
            }
        }

        let _guard = TEAM_CACHE_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let globs = team_file_globs(&valid_project());
        let (locked_tx, locked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        locked_rx.recv().unwrap();

        let status = match unsafe { libc::fork() } {
            -1 => panic!("fork failed: {}", std::io::Error::last_os_error()),
            0 => {
                let has_payroll = panic::catch_unwind(AssertUnwindSafe(|| {
                    shared_teams_by_github_team(&globs, &NodeLimit::default()).contains_key("@PayrollTeam")
                }))
                .unwrap_or(false);
                unsafe { libc::_exit(if has_payroll { 0 } else { 1 }) }
            }
            child => wait_for(child),
        };
        release_tx.send(()).unwrap();
        holder.join().unwrap();

        match status {
            Some(0) => {}
            Some(code) => panic!("the child's lookup returned the wrong teams (exit status {code})"),
            None => panic!("the child's lookup was still running after {CHILD_TIMEOUT:?}"),
        }
    }
}
