use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::ownership::codeowners_file_parser::Parser;
use crate::project::Team;

/// With `keep_trailing_slash`, a path given as `dir/` is looked up with its slash, so it matches the directory's own `/dir/**/**`
/// line. `validate` passes false, since it checks the answer against the owner the mappers give the path without the slash.
pub(crate) fn teams_for_files_from_codeowners(
    project_root: &Path,
    codeowners_file_path: &Path,
    team_file_globs: &[String],
    node_limit: crate::yaml::NodeLimit,
    file_paths: &[String],
    keep_trailing_slash: bool,
) -> Result<HashMap<String, Option<Team>>, String> {
    let relative_file_paths: Vec<PathBuf> = file_paths
        .iter()
        .map(|path| query_path(project_root, path, keep_trailing_slash))
        .collect();

    let parser = Parser {
        codeowners_file_path: codeowners_file_path.to_path_buf(),
        project_root: project_root.to_path_buf(),
        team_file_globs: team_file_globs.to_vec(),
        node_limit,
    };

    // Keyed by each path as given, so two paths that name the same file are separate entries.
    let teams = parser.teams_from_files_paths(&relative_file_paths).map_err(|e| e.to_string())?;
    Ok(file_paths.iter().cloned().zip(teams).collect())
}

/// Like `teams_for_files_from_codeowners` with `keep_trailing_slash` true, as the public lookup calls it, but files with one
/// owner share one `Arc<Team>`, the teams come from a cache shared by every thread in the process, and the lookup runs on
/// the calling thread.
pub(crate) fn shared_teams_for_files_from_codeowners(
    project_root: &Path,
    codeowners_file_path: &Path,
    team_file_globs: &[String],
    node_limit: crate::yaml::NodeLimit,
    file_paths: &[String],
) -> Result<HashMap<String, Option<Arc<Team>>>, String> {
    let relative_file_paths: Vec<PathBuf> = file_paths.iter().map(|path| query_path(project_root, path, true)).collect();

    let parser = Parser {
        codeowners_file_path: codeowners_file_path.to_path_buf(),
        project_root: project_root.to_path_buf(),
        team_file_globs: team_file_globs.to_vec(),
        node_limit,
    };

    let teams = parser
        .teams_from_files_paths_in_one_pass(&relative_file_paths)
        .map_err(|e| e.to_string())?;
    Ok(file_paths.iter().cloned().zip(teams).collect())
}

fn query_path(project_root: &Path, given: &str, keep_trailing_slash: bool) -> PathBuf {
    let path = Path::new(given);
    match crate::path_utils::project_relative_path(project_root, path) {
        Some(mut relative) => {
            if keep_trailing_slash && given.ends_with(std::path::is_separator) {
                relative.as_mut_os_string().push("/");
            }
            relative
        }
        None => crate::path_utils::unplaced_path(project_root, path).to_path_buf(),
    }
}
