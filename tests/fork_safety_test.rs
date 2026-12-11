#![cfg(unix)]

use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codeowners::runner::{self, RunConfig};

const CHILD_TIMEOUT: Duration = Duration::from_secs(10);

// A fork must not happen while another test's thread is inside a lookup, which can hold the team cache.
static FORK_LOCK: Mutex<()> = Mutex::new(());

fn run_config() -> RunConfig {
    let project_root = Path::new("tests/fixtures/valid_project");
    RunConfig {
        project_root: project_root.to_path_buf(),
        codeowners_file_path: Some(project_root.join(".github/CODEOWNERS")),
        config_path: project_root.join("config/code_ownership.yml"),
        no_cache: true,
        executable_name: None,
    }
}

fn all_owned_by_payroll(run_config: &RunConfig, paths: &[String]) -> bool {
    runner::shared_teams_for_files_from_codeowners(run_config, paths)
        .map(|teams| teams.values().all(|team| team.as_ref().map(|t| t.name.as_str()) == Some("Payroll")))
        .unwrap_or(false)
}

fn payroll_team_address(run_config: &RunConfig) -> Option<usize> {
    let paths = ["ruby/app/payroll/a.rb".to_string()];
    let teams = runner::shared_teams_for_files_from_codeowners(run_config, &paths).ok()?;
    teams.values().next()?.as_ref().map(|team| Arc::as_ptr(team) as usize)
}

// A preforking server looks up owners while booting, then forks workers that look up more.
#[test]
fn test_shared_teams_for_files_from_codeowners_in_a_child_forked_after_a_lookup() {
    let _guard = FORK_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let run_config = run_config();
    let paths: Vec<String> = (0..64).map(|i| format!("ruby/app/payroll/file_{i}.rb")).collect();
    assert!(all_owned_by_payroll(&run_config, &paths));
    rayon::join(|| (), || ()); // a forked child inherits rayon's global pool without its threads

    match unsafe { libc::fork() } {
        -1 => panic!("fork failed: {}", std::io::Error::last_os_error()),
        0 => {
            let owned = panic::catch_unwind(AssertUnwindSafe(|| all_owned_by_payroll(&run_config, &paths))).unwrap_or(false);
            unsafe { libc::_exit(if owned { 0 } else { 1 }) }
        }
        child => match wait_for(child) {
            Some(0) => {}
            Some(code) => panic!("the child's lookup returned the wrong teams (exit status {code})"),
            None => panic!("the child's lookup was still running after {CHILD_TIMEOUT:?}"),
        },
    }
}

// Nothing is holding the cache when this forks, so the child's lookup can only find the parent's teams already loaded.
#[test]
fn test_a_forked_child_reuses_the_teams_its_parent_loaded() {
    let _guard = FORK_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let run_config = run_config();
    let parent_address = payroll_team_address(&run_config).expect("the parent's lookup finds the team");

    match unsafe { libc::fork() } {
        -1 => panic!("fork failed: {}", std::io::Error::last_os_error()),
        0 => {
            let same = panic::catch_unwind(AssertUnwindSafe(|| payroll_team_address(&run_config) == Some(parent_address))).unwrap_or(false);
            unsafe { libc::_exit(if same { 0 } else { 1 }) }
        }
        child => match wait_for(child) {
            Some(0) => {}
            Some(code) => panic!("the child loaded its own copy of the teams (exit status {code})"),
            None => panic!("the child's lookup was still running after {CHILD_TIMEOUT:?}"),
        },
    }
}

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
