use std::collections::HashMap;
use std::sync::Arc;

use crate::project::Team;
use crate::{ownership::FileOwner, runner::config_from_run_config};
use error_stack::Report;

use super::{Error, ForFileResult, RunConfig, RunResult, run};

pub use crate::ownership::file_owner_resolver::clear_team_cache;

pub fn for_file(run_config: &RunConfig, file_path: &str, from_codeowners: bool, json: bool) -> RunResult {
    if from_codeowners {
        return for_file_codeowners_only_fast(run_config, file_path, json);
    }
    for_file_optimized(run_config, file_path, json)
}

pub fn for_team(run_config: &RunConfig, team_name: &str) -> RunResult {
    run(run_config, |runner| runner.for_team(team_name))
}

pub fn validate(run_config: &RunConfig, file_paths: Vec<String>) -> RunResult {
    run(run_config, |runner| runner.validate(file_paths))
}

pub fn generate(run_config: &RunConfig, git_stage: bool) -> RunResult {
    run(run_config, |runner| runner.generate(git_stage))
}

pub fn generate_and_validate(run_config: &RunConfig, file_paths: Vec<String>, git_stage: bool) -> RunResult {
    run(run_config, |runner| runner.generate_and_validate(file_paths, git_stage))
}

pub fn delete_cache(run_config: &RunConfig) -> RunResult {
    run(run_config, |runner| runner.delete_cache())
}

pub fn crosscheck_owners(run_config: &RunConfig) -> RunResult {
    run(run_config, |runner| runner.crosscheck_owners())
}

// Returns all owners for a file without creating a Runner (performance optimized)
pub fn owners_for_file(run_config: &RunConfig, file_path: &str) -> Result<Vec<FileOwner>, Report<Error>> {
    let config = config_from_run_config(run_config)?;
    use crate::ownership::file_owner_resolver::find_file_owners;
    let owners = find_file_owners(&run_config.project_root, &config, std::path::Path::new(file_path)).map_err(Error::Io)?;
    Ok(owners)
}

// Returns the highest priority owner for a file. More to come here.
pub fn file_owner_for_file(run_config: &RunConfig, file_path: &str) -> Result<Option<FileOwner>, Report<Error>> {
    let owners = owners_for_file(run_config, file_path)?;
    Ok(owners.first().cloned())
}

pub fn team_for_file(run_config: &RunConfig, file_path: &str) -> Result<Option<Team>, Report<Error>> {
    let owner = file_owner_for_file(run_config, file_path)?;
    Ok(owner.map(|fo| fo.team.clone()))
}

// For an array of file paths, return a map of each file path, as given, to its owning team
pub fn teams_for_files_from_codeowners(
    run_config: &RunConfig,
    file_paths: &[String],
) -> Result<HashMap<String, Option<Team>>, Report<Error>> {
    let config = config_from_run_config(run_config)?;
    let codeowners_file_path = super::resolve_codeowners_file_path(run_config, &config);
    let res = crate::ownership::codeowners_query::teams_for_files_from_codeowners(
        &run_config.project_root,
        &codeowners_file_path,
        &config.team_file_glob,
        config.node_limit(&run_config.project_root),
        file_paths,
        true,
    )
    .map_err(Error::Io)?;
    Ok(res)
}

// Like `teams_for_files_from_codeowners`, including its handling of a trailing slash, but files with one owner share one
// `Arc<Team>` and the lookup doesn't use rayon.
// Teams are loaded once per process; call `clear_team_cache` after editing team files.
pub fn shared_teams_for_files_from_codeowners(
    run_config: &RunConfig,
    file_paths: &[String],
) -> Result<HashMap<String, Option<Arc<Team>>>, Report<Error>> {
    let config = config_from_run_config(run_config)?;
    let codeowners_file_path = super::resolve_codeowners_file_path(run_config, &config);
    let res = crate::ownership::codeowners_query::shared_teams_for_files_from_codeowners(
        &run_config.project_root,
        &codeowners_file_path,
        &config.team_file_glob,
        config.node_limit(&run_config.project_root),
        file_paths,
    )
    .map_err(Error::Io)?;
    Ok(res)
}

pub fn team_for_file_from_codeowners(run_config: &RunConfig, file_path: &str) -> Result<Option<Team>, Report<Error>> {
    let result = teams_for_files_from_codeowners(run_config, &[file_path.to_string()])?;
    // Since we only passed one file, there should be exactly one result
    debug_assert_eq!(result.len(), 1);
    Ok(result.into_values().next().flatten())
}

// Fast path that avoids creating a full Runner for single file queries
fn for_file_optimized(run_config: &RunConfig, file_path: &str, json: bool) -> RunResult {
    let config = match config_from_run_config(run_config) {
        Ok(c) => c,
        Err(err) => {
            return RunResult::from_io_error(Error::Io(err.to_string()), json);
        }
    };

    use crate::ownership::file_owner_resolver::find_file_owners;
    let file_owners = match find_file_owners(&run_config.project_root, &config, std::path::Path::new(file_path)) {
        Ok(v) => v,
        Err(err) => {
            return RunResult::from_io_error(Error::Io(err), json);
        }
    };

    match file_owners.as_slice() {
        [] => RunResult::from_file_owner(&crate::ownership::FileOwner::default(), json),
        [owner] => RunResult::from_file_owner(owner, json),
        many => {
            let mut error_messages = vec!["Error: file is owned by multiple teams!".to_string()];
            for owner in many {
                error_messages.push(format!("\n{}", owner));
            }
            RunResult::from_validation_errors(error_messages, json)
        }
    }
}

fn for_file_codeowners_only_fast(run_config: &RunConfig, file_path: &str, json: bool) -> RunResult {
    match team_for_file_from_codeowners(run_config, file_path) {
        Ok(Some(team)) => {
            let team_yml = crate::path_utils::relative_to(&run_config.project_root, team.path.as_path())
                .to_string_lossy()
                .to_string();
            let result = ForFileResult {
                team_name: team.name.clone(),
                github_team: team.github_team.clone(),
                team_yml,
                description: vec!["Owner inferred from codeowners file".to_string()],
            };
            if json {
                RunResult::json_info(result)
            } else {
                RunResult {
                    info_messages: vec![format!(
                        "Team: {}\nGithub Team: {}\nTeam YML: {}\nDescription:\n- {}",
                        result.team_name,
                        result.github_team,
                        result.team_yml,
                        result.description.join("\n- ")
                    )],
                    ..Default::default()
                }
            }
        }
        Ok(None) => RunResult::from_file_owner(&crate::ownership::FileOwner::default(), json),
        Err(err) => RunResult::from_io_error(Error::Io(format!("{}", err)), json),
    }
}
