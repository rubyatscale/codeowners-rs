use crate::{
    ownership::{FileGenerator, TeamOwnership},
    project::Team,
    yaml::NodeLimit,
};
use fast_glob::glob_match;
use memoize::memoize;
use rayon::prelude::*;
use regex::Regex;
use std::{collections::HashMap, error::Error, fs, io::Error as IoError, path::PathBuf, sync::Arc};

use super::{file_generator::compare_lines, shared_teams::shared_teams_by_github_team};

pub struct Parser {
    pub project_root: PathBuf,
    pub codeowners_file_path: PathBuf,
    pub team_file_globs: Vec<String>,
    pub node_limit: NodeLimit,
}

impl Parser {
    /// The team CODEOWNERS gives each path, in the order given.
    pub fn teams_from_files_paths(&self, file_paths: &[PathBuf]) -> Result<Vec<Option<Team>>, Box<dyn Error>> {
        let prefixed_file_paths = prefixed_file_paths(file_paths)?;

        if prefixed_file_paths.is_empty() {
            return Ok(Vec::new());
        }

        let codeowners_entries = parse_codeowners_entries(self.codeowners_file_path.to_string_lossy().into_owned());

        let teams_by_name = teams_by_github_team_name(self.absolute_team_files_globs(), self.node_limit.clone());

        Ok(prefixed_file_paths
            .par_iter()
            .map(|prefixed| {
                codeowners_entries
                    .iter()
                    .find(|(glob, _)| glob_match(glob, prefixed))
                    .and_then(|(_, team_name)| teams_by_name.get(team_name).cloned())
            })
            .collect())
    }

    /// Same answers as `teams_from_files_paths`, found in one pass over the entries on the calling thread.
    pub(crate) fn teams_from_files_paths_in_one_pass(&self, file_paths: &[PathBuf]) -> Result<Vec<Option<Arc<Team>>>, Box<dyn Error>> {
        let prefixed_file_paths = prefixed_file_paths(file_paths)?;

        if prefixed_file_paths.is_empty() {
            return Ok(Vec::new());
        }

        let codeowners_entries = parse_codeowners_entries(self.codeowners_file_path.to_string_lossy().into_owned());

        let teams_by_name = shared_teams_by_github_team(&self.absolute_team_files_globs(), &self.node_limit);

        Ok(team_names_by_path(&codeowners_entries, &prefixed_file_paths)
            .into_iter()
            .map(|team_name| team_name.and_then(|team_name| teams_by_name.get(team_name).cloned()))
            .collect())
    }

    fn absolute_team_files_globs(&self) -> Vec<String> {
        self.team_file_globs
            .iter()
            .map(|glob| format!("{}/{}", self.project_root.display(), glob))
            .collect()
    }
}

fn prefixed_file_paths(file_paths: &[PathBuf]) -> Result<Vec<String>, IoError> {
    file_paths
        .iter()
        .map(|path| {
            let file_path_str = path
                .to_str()
                .ok_or(IoError::new(std::io::ErrorKind::InvalidInput, "Invalid file path"))?;
            Ok(if file_path_str.starts_with('/') {
                file_path_str.to_string()
            } else {
                format!("/{}", file_path_str)
            })
        })
        .collect()
}

/// Each path gets the team of its highest-priority matching entry, found in one pass over the entries.
fn team_names_by_path<'a>(entries_by_priority: &'a [(String, String)], paths: &[String]) -> Vec<Option<&'a str>> {
    let mut team_names = vec![None; paths.len()];
    let mut indexes_by_path: HashMap<&str, Vec<usize>> = HashMap::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        indexes_by_path.entry(path.as_str()).or_default().push(index);
    }
    // Skips hashing exact patterns that no queried path could equal; that hashing would dominate one-path lookups.
    let mut is_queried_length = vec![false; paths.iter().map(String::len).max().unwrap_or(0) + 1];
    for path in paths {
        is_queried_length[path.len()] = true;
    }
    let mut unmatched: Vec<usize> = (0..paths.len()).collect();

    for (pattern, team_name) in entries_by_priority {
        if unmatched.is_empty() {
            break;
        }
        if has_glob_syntax(pattern) {
            unmatched.retain(|&index| {
                if team_names[index].is_none() && glob_match(pattern, &paths[index]) {
                    team_names[index] = Some(team_name.as_str());
                }
                team_names[index].is_none()
            });
        } else if is_queried_length.get(pattern.len()).copied().unwrap_or(false) {
            for &index in indexes_by_path.get(pattern.as_str()).into_iter().flatten() {
                team_names[index].get_or_insert(team_name.as_str());
            }
        }
    }
    team_names
}

// On Unix, fast_glob matches a pattern without any of these only against an identical path.
fn has_glob_syntax(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    memchr::memchr3(b'*', b'?', b'[', bytes).is_some()
        || memchr::memchr3(b']', b'{', b'}', bytes).is_some()
        || memchr::memchr2(b'\\', b'!', bytes).is_some()
}

#[memoize]
fn teams_by_github_team_name(team_file_glob: Vec<String>, node_limit: NodeLimit) -> HashMap<String, Team> {
    let mut teams = HashMap::new();
    for glob in team_file_glob {
        match glob::glob(&glob) {
            Ok(paths) => {
                for path in paths.filter_map(Result::ok) {
                    let team = match Team::from_team_file_path(path.clone(), &node_limit) {
                        Ok(team) => team,
                        Err(e) => {
                            eprintln!("Error parsing team file: {e:?}, path: {}", path.display());
                            continue;
                        }
                    };
                    teams.insert(team.github_team.clone(), team);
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

fn build_codeowners_lines_in_priority(codeowners_file_path: String) -> Vec<String> {
    let codeowners_file = match fs::read_to_string(codeowners_file_path) {
        Ok(codeowners_file) => codeowners_file,
        Err(e) => {
            // we can't return the error because it's not cloneable
            eprintln!("Error reading codeowners file: {}", e);
            return vec![];
        }
    };
    stripped_lines_by_priority(&codeowners_file)
}

fn parse_codeowners_entries(codeowners_file_path: String) -> Vec<(String, String)> {
    build_codeowners_lines_in_priority(codeowners_file_path)
        .iter()
        .filter_map(|line| {
            line.split_once(' ')
                .map(|(glob, team_name)| (glob.to_string(), team_name.to_string()))
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Section {
    heading: String,
    lines: Vec<String>,
}

impl Section {
    fn new(heading: String, lines: Vec<String>) -> Self {
        let mut sorted_lines = lines.clone();
        sorted_lines.sort_by(compare_lines);
        Self {
            heading,
            lines: sorted_lines,
        }
    }
}

fn codeowner_sections(codeowners_file: &str) -> Result<Vec<Section>, Box<dyn Error>> {
    let un_ignore = Regex::new(r"^# \/")?;
    let mut iter = codeowners_file.lines().peekable();
    let mut sections = Vec::new();
    let mut current_section = None;
    let mut current_lines = Vec::new();

    while let Some(line) = iter.next() {
        let line = un_ignore.replace(line, "/").to_string();
        if line.is_empty() {
            continue;
        }

        if line.starts_with('#') {
            if iter
                .peek()
                .map(|next| next.starts_with('/') || next.starts_with("# /"))
                .unwrap_or(false)
            {
                if let Some(section_name) = current_section.take() {
                    sections.push(Section::new(section_name, std::mem::take(&mut current_lines)));
                }
                current_section = Some(line);
            }
        } else {
            current_lines.push(line);
        }
    }

    if let Some(section_name) = current_section {
        sections.push(Section::new(section_name, current_lines));
    }

    Ok(sections)
}

fn stripped_lines_by_priority(codeowners_file: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let sections = codeowner_sections(codeowners_file).unwrap_or_default();
    for section in sections {
        lines.extend(section.lines);
    }
    lines.reverse();
    lines
}

pub fn parse_for_team(team_name: String, codeowners_file: &str) -> Result<Vec<TeamOwnership>, Box<dyn Error>> {
    let mut output = vec![];
    let mut current_section: Option<TeamOwnership> = None;
    let input: String = codeowners_file.replace(&FileGenerator::disclaimer().join("\n"), "");
    let error_message = "CODEOWNERS out of date. Run `codeowners generate` to update the CODEOWNERS file";

    for line in input.trim_start().lines() {
        match line {
            comment if comment.starts_with("#") => {
                if let Some(section) = current_section.take() {
                    output.push(section);
                }
                current_section = Some(TeamOwnership::new(comment.to_string()));
            }
            "" => {
                if let Some(section) = current_section.take() {
                    output.push(section);
                }
            }
            team_line if team_line.ends_with(&team_name) => {
                let section = current_section.as_mut().ok_or(error_message)?;

                let glob = line.split_once(' ').ok_or(error_message)?.0.to_string();
                section.globs.push(glob);
            }
            _ => {}
        }
    }

    if let Some(cs) = current_section {
        output.push(cs.clone());
    }

    Ok(output)
}

#[cfg(test)]
mod tests {

    use crate::common_test::tests::{TEAM_CACHE_TEST_LOCK, vecs_match};

    use super::*;
    use indoc::indoc;

    #[test]
    fn test_parse_for_team_trims_header() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # STOP! - DO NOT EDIT THIS FILE MANUALLY
            # This file was automatically generated by \"bin/codeownership validate\".
            #
            # CODEOWNERS is used for GitHub to suggest code/file owners to various GitHub
            # teams. This is useful when developers create Pull Requests since the
            # code/file owner is notified. Reference GitHub docs for more details:
            # https://help.github.com/en/articles/about-code-owners


        "};

        let team_ownership = parse_for_team("@Bar".to_string(), codeownership_file)?;
        assert!(team_ownership.is_empty());
        Ok(())
    }

    #[test]
    fn test_parse_for_team_includes_owned_globs() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # First Section
            /path/to/owned @Foo
            /path/to/not/owned @Bar

            # Last Section
            /another/owned/path @Foo
        "};

        let team_ownership = parse_for_team("@Foo".to_string(), codeownership_file)?;
        vecs_match(
            &team_ownership,
            &vec![
                TeamOwnership {
                    heading: "# First Section".to_string(),
                    globs: vec!["/path/to/owned".to_string()],
                },
                TeamOwnership {
                    heading: "# Last Section".to_string(),
                    globs: vec!["/another/owned/path".to_string()],
                },
            ],
        );
        Ok(())
    }

    #[test]
    fn test_parse_for_team_with_partial_team_match() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # First Section
            /path/to/owned @Foo
            /path/to/not/owned @FooBar
        "};

        let team_ownership = parse_for_team("@Foo".to_string(), codeownership_file)?;
        vecs_match(
            &team_ownership,
            &vec![TeamOwnership {
                heading: "# First Section".to_string(),
                globs: vec!["/path/to/owned".to_string()],
            }],
        );
        Ok(())
    }

    #[test]
    fn test_parse_for_team_with_trailing_newlines() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # First Section
            /path/to/owned @Foo

            # Last Section
            /another/owned/path @Foo



        "};

        let team_ownership = parse_for_team("@Foo".to_string(), codeownership_file)?;
        vecs_match(
            &team_ownership,
            &vec![
                TeamOwnership {
                    heading: "# First Section".to_string(),
                    globs: vec!["/path/to/owned".to_string()],
                },
                TeamOwnership {
                    heading: "# Last Section".to_string(),
                    globs: vec!["/another/owned/path".to_string()],
                },
            ],
        );
        Ok(())
    }

    #[test]
    fn test_parse_for_team_without_trailing_newline() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # First Section
            /path/to/owned @Foo"};

        let team_ownership = parse_for_team("@Foo".to_string(), codeownership_file)?;
        vecs_match(
            &team_ownership,
            &vec![TeamOwnership {
                heading: "# First Section".to_string(),
                globs: vec!["/path/to/owned".to_string()],
            }],
        );
        Ok(())
    }

    #[test]
    fn test_parse_for_team_with_missing_section_header() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # First Section
            /path/to/owned @Foo

            /another/owned/path @Foo
        "};

        let team_ownership = parse_for_team("@Foo".to_string(), codeownership_file);
        assert!(
            team_ownership
                .is_err_and(|e| e.to_string() == "CODEOWNERS out of date. Run `codeowners generate` to update the CODEOWNERS file")
        );
        Ok(())
    }

    #[test]
    fn test_parse_for_team_with_malformed_team_line() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # First Section
            @Foo
        "};

        let team_ownership = parse_for_team("@Foo".to_string(), codeownership_file);
        assert!(
            team_ownership
                .is_err_and(|e| e.to_string() == "CODEOWNERS out of date. Run `codeowners generate` to update the CODEOWNERS file")
        );
        Ok(())
    }

    #[test]
    fn test_parse_for_team_with_invalid_file() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # First Section
            # Second Section
            path/to/owned @Foo
        "};
        let team_ownership = parse_for_team("@Foo".to_string(), codeownership_file)?;
        vecs_match(
            &team_ownership,
            &vec![
                TeamOwnership {
                    heading: "# First Section".to_string(),
                    globs: vec![],
                },
                TeamOwnership {
                    heading: "# Second Section".to_string(),
                    globs: vec!["path/to/owned".to_string()],
                },
            ],
        );
        Ok(())
    }

    #[test]
    fn test_stripped_lines_by_priority() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # First Section
            /path/to/owned @Foo
        "};

        let stripped_lines = stripped_lines_by_priority(codeownership_file);
        assert_eq!(stripped_lines, vec!["/path/to/owned @Foo"]);
        Ok(())
    }

    #[test]
    fn test_stripped_lines_by_priority_with_multiple_sections() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # First Section
            /path/to/owned @Foo

            # Second Section
            /another/path/to/owned @Bar
        "};

        let stripped_lines = stripped_lines_by_priority(codeownership_file);
        assert_eq!(stripped_lines, vec!["/another/path/to/owned @Bar", "/path/to/owned @Foo"]);
        Ok(())
    }

    #[test]
    fn test_stripped_lines_by_priority_with_ignored_teams() -> Result<(), Box<dyn Error>> {
        let codeownership_file = indoc! {"
            # STOP! - DO NOT EDIT THIS FILE MANUALLY
            # This file was automatically generated by \"bin/codeownership validate\".
            #
            # CODEOWNERS is used for GitHub to suggest code/file owners to various GitHub
            # teams. This is useful when developers create Pull Requests since the
            # code/file owner is notified. Reference GitHub docs for more details:
            # https://help.github.com/en/articles/about-code-owners


            # Annotations at the top of file
            # /app/assets/config/manifest.js @Prefix/team-foo
            # /config/application.rb @Prefix/team-bar
            /config/i18n-tasks.yml.erb @Prefix/language-team

            # Team-specific owned globs
            # /.github/workflows/pull-translations.yml @Prefix/infra
            # /.github/workflows/push-sources.yml @Prefix/infra
            # /Dockerfile @Prefix/docker-team
            # /components/create.rb @Prefix/component-team
            /.codeclimate.yml @Prefix/climate-team
            /.vscode/extensions/z/**/* @Prefix/zteam
            /bin/brakeman @Prefix/psecurity
            /config/brakeman.ignore @Prefix/security
        "};

        // build up each sections lines
        // resort the lines without the '#'
        // re-assemble the sections
        // reverse sort
        let codeowner_sections = codeowner_sections(codeownership_file)?;
        assert_eq!(
            codeowner_sections,
            vec![
                Section {
                    heading: "# Annotations at the top of file".to_string(),
                    lines: vec![
                        "/app/assets/config/manifest.js @Prefix/team-foo".to_string(),
                        "/config/application.rb @Prefix/team-bar".to_string(),
                        "/config/i18n-tasks.yml.erb @Prefix/language-team".to_string()
                    ]
                },
                Section {
                    heading: "# Team-specific owned globs".to_string(),
                    lines: vec![
                        "/.codeclimate.yml @Prefix/climate-team".to_string(),
                        "/.github/workflows/pull-translations.yml @Prefix/infra".to_string(),
                        "/.github/workflows/push-sources.yml @Prefix/infra".to_string(),
                        "/.vscode/extensions/z/**/* @Prefix/zteam".to_string(),
                        "/Dockerfile @Prefix/docker-team".to_string(),
                        "/bin/brakeman @Prefix/psecurity".to_string(),
                        "/components/create.rb @Prefix/component-team".to_string(),
                        "/config/brakeman.ignore @Prefix/security".to_string()
                    ]
                },
            ]
        );
        let stripped_lines = stripped_lines_by_priority(codeownership_file);
        assert_eq!(
            stripped_lines,
            vec![
                "/config/brakeman.ignore @Prefix/security",
                "/components/create.rb @Prefix/component-team",
                "/bin/brakeman @Prefix/psecurity",
                "/Dockerfile @Prefix/docker-team",
                "/.vscode/extensions/z/**/* @Prefix/zteam",
                "/.github/workflows/push-sources.yml @Prefix/infra",
                "/.github/workflows/pull-translations.yml @Prefix/infra",
                "/.codeclimate.yml @Prefix/climate-team",
                "/config/i18n-tasks.yml.erb @Prefix/language-team",
                "/config/application.rb @Prefix/team-bar",
                "/app/assets/config/manifest.js @Prefix/team-foo"
            ]
        );
        Ok(())
    }

    #[test]
    fn test_teams_from_files_paths_is_keyed_on_yaml_max_nodes() -> Result<(), Box<dyn Error>> {
        let temp_dir = tempfile::tempdir()?;
        let root = temp_dir.path();
        fs::create_dir_all(root.join("config/teams"))?;
        fs::write(
            root.join("config/teams/payroll.yml"),
            "name: Payroll\ngithub:\n  team: '@PayrollTeam'\n",
        )?;
        fs::write(root.join("CODEOWNERS"), "# Team-specific owned globs\n/app/**/* @PayrollTeam\n")?;
        let owner_of = |yaml_max_nodes: usize| -> Result<Option<String>, Box<dyn Error>> {
            let parser = Parser {
                project_root: root.to_path_buf(),
                codeowners_file_path: root.join("CODEOWNERS"),
                team_file_globs: vec!["config/teams/**/*.yml".to_string()],
                node_limit: NodeLimit {
                    max_nodes: yaml_max_nodes,
                    ..Default::default()
                },
            };
            let teams = parser.teams_from_files_paths(&[PathBuf::from("app/a.rb")])?;
            Ok(teams[0].as_ref().map(|team| team.name.clone()))
        };

        assert_eq!(owner_of(crate::yaml::DEFAULT_MAX_NODES)?, Some("Payroll".to_string()));
        assert_eq!(owner_of(3)?, None, "a team file over the limit is skipped");
        Ok(())
    }

    /// Team names from both lookups for the same CODEOWNERS file; asserts they agree.
    fn owners_both_ways(codeowners: &str, file_paths: &[&str]) -> Result<Vec<Option<String>>, Box<dyn Error>> {
        let temp_dir = tempfile::tempdir()?;
        let root = temp_dir.path();
        fs::create_dir_all(root.join("config/teams"))?;
        for name in ["A", "B"] {
            fs::write(
                root.join(format!("config/teams/{name}.yml")),
                format!("name: {name}\ngithub:\n  team: '@{name}'\n"),
            )?;
        }
        fs::write(root.join("CODEOWNERS"), codeowners)?;
        let parser = Parser {
            project_root: root.to_path_buf(),
            codeowners_file_path: root.join("CODEOWNERS"),
            team_file_globs: vec!["config/teams/**/*.yml".to_string()],
            node_limit: NodeLimit::default(),
        };
        let paths: Vec<PathBuf> = file_paths.iter().map(PathBuf::from).collect();
        team_names_both_ways(&parser, &paths)
    }

    fn team_names_both_ways(parser: &Parser, paths: &[PathBuf]) -> Result<Vec<Option<String>>, Box<dyn Error>> {
        let _guard = TEAM_CACHE_TEST_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let name = |team: Option<&Team>| team.map(|team| team.name.clone());
        let existing: Vec<_> = parser
            .teams_from_files_paths(paths)?
            .iter()
            .map(|team| name(team.as_ref()))
            .collect();
        let one_pass: Vec<_> = parser
            .teams_from_files_paths_in_one_pass(paths)?
            .iter()
            .map(|team| name(team.as_deref()))
            .collect();
        assert_eq!(one_pass, existing);
        Ok(one_pass)
    }

    #[test]
    fn test_one_pass_prefers_a_later_path_over_an_earlier_glob() -> Result<(), Box<dyn Error>> {
        let codeowners = indoc! {"
            # Team-specific owned globs
            /app/**/** @A

            # Annotations at the top of file
            /app/a.rb @B
        "};
        assert_eq!(
            owners_both_ways(codeowners, &["app/a.rb", "app/b.rb", "app/a.rb.orig"])?,
            vec![Some("B".to_string()), Some("A".to_string()), Some("A".to_string())]
        );
        Ok(())
    }

    #[test]
    fn test_one_pass_prefers_a_later_glob_over_an_earlier_path() -> Result<(), Box<dyn Error>> {
        let codeowners = indoc! {"
            # Team YML ownership
            /config/teams/a.yml @A
            /config/teams/b.yml @A

            # Team owned gems
            /config/teams/b.* @B
        "};
        assert_eq!(
            owners_both_ways(codeowners, &["config/teams/a.yml", "config/teams/b.yml"])?,
            vec![Some("A".to_string()), Some("B".to_string())]
        );
        Ok(())
    }

    #[test]
    fn test_one_pass_prefers_the_later_of_two_identical_paths() -> Result<(), Box<dyn Error>> {
        let codeowners = indoc! {"
            # Owner in .codeowner
            /app/a.rb @A

            # Annotations at the top of file
            /app/a.rb @B
        "};
        assert_eq!(owners_both_ways(codeowners, &["app/a.rb"])?, vec![Some("B".to_string())]);
        Ok(())
    }

    #[test]
    fn test_one_pass_answers_each_copy_of_a_repeated_path() -> Result<(), Box<dyn Error>> {
        let codeowners = indoc! {"
            # Team-specific owned globs
            /lib/**/** @A

            # Annotations at the top of file
            /app/a.rb @B
        "};
        assert_eq!(
            owners_both_ways(codeowners, &["app/a.rb", "lib/c.rb", "app/a.rb", "lib/c.rb"])?,
            vec![
                Some("B".to_string()),
                Some("A".to_string()),
                Some("B".to_string()),
                Some("A".to_string())
            ]
        );
        Ok(())
    }

    #[test]
    fn test_one_pass_matches_a_path_with_escaped_brackets() -> Result<(), Box<dyn Error>> {
        let codeowners = indoc! {"
            # Annotations at the top of file
            /frontend/\\[flow\\]/a.ts @A
        "};
        assert_eq!(
            owners_both_ways(codeowners, &["frontend/[flow]/a.ts", "frontend/f/a.ts"])?,
            vec![Some("A".to_string()), None]
        );
        Ok(())
    }

    #[test]
    fn test_one_pass_matches_paths_with_other_metacharacters() -> Result<(), Box<dyn Error>> {
        let codeowners = indoc! {"
            # Annotations at the top of file
            /app/(group)/a.ts @A
            /app/\\{x\\}/b.ts @A
            /app/\\!c.ts @B
            /app/\\*star.ts @B
        "};
        assert_eq!(
            owners_both_ways(
                codeowners,
                &["app/(group)/a.ts", "app/{x}/b.ts", "app/!c.ts", "app/*star.ts", "app/xstar.ts"]
            )?,
            vec![
                Some("A".to_string()),
                Some("A".to_string()),
                Some("B".to_string()),
                Some("B".to_string()),
                None
            ]
        );
        Ok(())
    }

    #[test]
    fn test_one_pass_matches_the_existing_lookup_on_every_valid_project_file() -> Result<(), Box<dyn Error>> {
        fn collect(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                let relative = path.strip_prefix(root).unwrap().to_path_buf();
                if path.is_dir() {
                    out.push(PathBuf::from(format!("{}/", relative.display())));
                    out.push(relative);
                    collect(&path, root, out)?;
                } else {
                    out.push(relative);
                }
            }
            Ok(())
        }

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/valid_project");
        let parser = Parser {
            project_root: root.clone(),
            codeowners_file_path: root.join(".github/CODEOWNERS"),
            team_file_globs: vec!["config/teams/**/*.yml".to_string()],
            node_limit: NodeLimit::default(),
        };
        let mut paths = Vec::new();
        collect(&root, &root, &mut paths)?;
        assert!(!paths.is_empty());
        paths.push(paths[0].clone());

        let names = team_names_both_ways(&parser, &paths)?;
        assert_eq!(names.len(), paths.len());
        assert!(names.iter().any(Option::is_some));
        assert!(team_names_both_ways(&parser, &[])?.is_empty());
        Ok(())
    }

    #[test]
    fn test_unignore_regex() -> Result<(), Box<dyn Error>> {
        let un_ignore = Regex::new(r"^# \/")?;
        assert_eq!(un_ignore.replace("# /path/to/owned", "/"), "/path/to/owned");
        Ok(())
    }
}
