use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use codeowners::runner::{self, RunConfig};

mod common;

// The team cache is process-wide, so tests that fill or clear it must not interleave.
static CACHE_LOCK: Mutex<()> = Mutex::new(());

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn valid_project_config() -> RunConfig {
    common::build_run_config(&fixture("valid_project"), ".github/CODEOWNERS")
}

fn entries_under(root: &Path, relative: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root.join(relative)).unwrap() {
        let name = entry.unwrap().file_name();
        let path = relative.join(name);
        found.push(path.clone());
        if root.join(&path).is_dir() {
            entries_under(root, &path, found);
        }
    }
}

fn query_paths(project_root: &Path) -> Vec<String> {
    let mut entries = Vec::new();
    entries_under(project_root, Path::new(""), &mut entries);
    let mut paths = Vec::new();
    for entry in entries {
        let relative = entry.to_string_lossy().to_string();
        if project_root.join(&entry).is_dir() {
            paths.push(format!("{relative}/"));
        }
        paths.push(format!("./{relative}"));
        paths.push(project_root.join(&entry).to_string_lossy().to_string());
        paths.push(relative.replace('/', "//"));
        paths.push(relative);
    }
    for extra in ["", "/", "../outside.rb", "made/up/file.rb", "made/up/dir/"] {
        paths.push(extra.to_string());
    }
    if let Some(first) = paths.first().cloned() {
        paths.push(first);
    }
    paths
}

#[test]
fn test_matches_teams_for_files_from_codeowners_on_every_fixture() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut compared_inputs = 0;
    let mut compared_fixtures = Vec::new();

    for entry in fs::read_dir(fixture("")).unwrap() {
        let root = entry.unwrap().path();
        let name = root.file_name().unwrap().to_string_lossy().to_string();
        let codeowners_rel_path = if name == "custom_codeowners_path" {
            "docs/CODEOWNERS"
        } else {
            ".github/CODEOWNERS"
        };
        if !root.join(codeowners_rel_path).is_file() || !root.join("config/code_ownership.yml").is_file() {
            continue;
        }

        let run_config = common::build_run_config(&root, codeowners_rel_path);
        let paths = query_paths(&run_config.project_root);
        let old = runner::teams_for_files_from_codeowners(&run_config, &paths);
        let new = runner::shared_teams_for_files_from_codeowners(&run_config, &paths);
        let (old, new) = match (old, new) {
            (Ok(old), Ok(new)) => (old, new),
            (Err(old), Err(new)) => {
                assert_eq!(format!("{old:?}"), format!("{new:?}"), "{name}: the two lookups fail differently");
                continue;
            }
            (old, new) => panic!(
                "{name}: only one lookup failed: old {:?}, new {:?}",
                old.map(|_| ()),
                new.map(|_| ())
            ),
        };

        assert_eq!(old.len(), new.len(), "{name}");
        for path in &paths {
            assert_eq!(
                format!("{:?}", old[path]),
                format!("{:?}", new[path].as_deref()),
                "{name}: {path:?}"
            );
        }
        compared_inputs += paths.len();
        compared_fixtures.push(name);
    }

    eprintln!("compared {compared_inputs} inputs on {compared_fixtures:?}");
    assert!(compared_fixtures.len() >= 5, "compared only {compared_fixtures:?}");
}

#[test]
fn test_an_empty_batch_returns_an_empty_map() {
    let teams = runner::shared_teams_for_files_from_codeowners(&valid_project_config(), &[]).unwrap();
    assert!(teams.is_empty());
}

#[test]
fn test_a_missing_codeowners_file_gives_no_owner_on_both_paths() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let run_config = common::build_run_config(&fixture("valid_project"), ".github/NO_SUCH_CODEOWNERS");
    let paths = vec!["ruby/app/payroll/a.rb".to_string(), "made/up/file.rb".to_string()];

    let old = runner::teams_for_files_from_codeowners(&run_config, &paths).unwrap();
    let new = runner::shared_teams_for_files_from_codeowners(&run_config, &paths).unwrap();

    assert_eq!(old.len(), 2);
    assert!(old.values().all(Option::is_none));
    assert_eq!(new.len(), 2);
    assert!(new.values().all(Option::is_none));
}

#[test]
fn test_files_with_one_owner_share_one_team() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let file_paths: Vec<String> = [
        "ruby/app/payroll/a.rb",
        "ruby/app/payroll/b.rb",
        "ruby/app/models/bank_account.rb",
        "made/up/file.rb",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    let teams = runner::shared_teams_for_files_from_codeowners(&valid_project_config(), &file_paths).unwrap();

    let payroll_a = teams["ruby/app/payroll/a.rb"].as_ref().unwrap();
    let payroll_b = teams["ruby/app/payroll/b.rb"].as_ref().unwrap();
    assert_eq!(payroll_a.name, "Payroll");
    assert!(Arc::ptr_eq(payroll_a, payroll_b));
    assert_eq!(
        teams["ruby/app/models/bank_account.rb"].as_ref().map(|t| t.name.as_str()),
        Some("Payments")
    );
    assert!(teams["made/up/file.rb"].is_none());
}

#[test]
fn test_threads_looking_up_at_once_get_the_same_teams() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    runner::clear_team_cache();
    let run_config = valid_project_config();
    let paths = query_paths(&run_config.project_root);
    let expected = format!(
        "{:?}",
        runner::shared_teams_for_files_from_codeowners(&run_config, &paths)
            .unwrap()
            .iter()
            .collect::<std::collections::BTreeMap<_, _>>()
    );
    runner::clear_team_cache();

    std::thread::scope(|scope| {
        let lookups: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let teams = runner::shared_teams_for_files_from_codeowners(&run_config, &paths).unwrap();
                    format!("{:?}", teams.iter().collect::<std::collections::BTreeMap<_, _>>())
                })
            })
            .collect();
        for lookup in lookups {
            assert_eq!(lookup.join().unwrap(), expected);
        }
    });
}

#[test]
fn test_clear_team_cache_applies_to_the_next_lookup_on_any_thread() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let temp_dir = tempfile::tempdir().unwrap();
    common::copy_dir_recursive(&fixture("valid_project"), temp_dir.path());
    let run_config = common::build_run_config(temp_dir.path(), ".github/CODEOWNERS");
    let paths = vec!["ruby/app/payroll/a.rb".to_string()];
    let payroll_name = || {
        runner::shared_teams_for_files_from_codeowners(&run_config, &paths).unwrap()["ruby/app/payroll/a.rb"]
            .as_ref()
            .map(|team| team.name.clone())
    };

    assert_eq!(payroll_name().as_deref(), Some("Payroll"));
    let payroll_yml = temp_dir.path().join("config/teams/payroll.yml");
    let renamed = fs::read_to_string(&payroll_yml)
        .unwrap()
        .replace("name: Payroll", "name: Renamed Payroll");
    fs::write(&payroll_yml, renamed).unwrap();
    assert_eq!(
        payroll_name().as_deref(),
        Some("Payroll"),
        "the teams are loaded once until cleared"
    );

    runner::clear_team_cache();
    let after = std::thread::scope(|scope| scope.spawn(payroll_name).join().unwrap());
    assert_eq!(after.as_deref(), Some("Renamed Payroll"));
}

// A project with CODEOWNERS generated: app/valid.rb names its team in an annotation, and the directory app/legacy is owned by a .codeowner file.
fn project_with_owned_directory() -> tempfile::TempDir {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();
    fs::create_dir_all(root.join("app/legacy")).unwrap();
    fs::create_dir_all(root.join("config/teams")).unwrap();
    fs::write(root.join("config/code_ownership.yml"), "owned_globs:\n  - \"**/*.rb\"\n").unwrap();
    fs::write(root.join("config/teams/valid.yml"), "name: Valid\ngithub:\n  team: '@org/valid'\n").unwrap();
    fs::write(root.join("app/valid.rb"), "# @team Valid\n").unwrap();
    fs::write(root.join("app/legacy/.codeowner"), "Valid\n").unwrap();
    common::init_git_repo(root);
    common::git_add_all_files(root);
    common::codeowners(root, &["generate"]).unwrap().success();
    temp_dir
}

#[test]
fn test_a_directory_given_with_a_trailing_slash_gets_the_directorys_team_as_in_the_public_lookup() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let project = project_with_owned_directory();
    let run_config = common::build_run_config(project.path(), ".github/CODEOWNERS");
    let with_slash = [
        "app/legacy/".to_string(),
        "./app/legacy/".to_string(),
        "app//legacy//".to_string(),
        run_config.project_root.join("app/legacy/").to_string_lossy().into_owned(),
    ];
    let without_slash = "app/legacy".to_string();
    let file_paths: Vec<String> = with_slash.iter().cloned().chain([without_slash.clone()]).collect();

    let old = runner::teams_for_files_from_codeowners(&run_config, &file_paths).unwrap();
    let new = runner::shared_teams_for_files_from_codeowners(&run_config, &file_paths).unwrap();

    // CODEOWNERS has `/app/legacy/**/**`, which matches `/app/legacy/` but not `/app/legacy`.
    for file_path in &with_slash {
        assert_eq!(new[file_path].as_ref().map(|team| team.name.as_str()), Some("Valid"), "{file_path}");
    }
    assert!(new[&without_slash].is_none());
    for file_path in &file_paths {
        assert_eq!(
            old[file_path].as_ref().map(|team| &team.name),
            new[file_path].as_ref().map(|team| &team.name),
            "{file_path}"
        );
    }
}
