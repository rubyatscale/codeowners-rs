use predicates::prelude::*;
use std::{error::Error, fs};
use tempfile::TempDir;

mod common;
use common::{codeowners, git_add_all_files, init_git_repo};

const SCRIPTS_CONFIG: &str = "owned_globs:\n  - \"scripts/**/*.{rb,js}\"\n";

fn generated_project(config: &str, files: &[(&str, &str)]) -> Result<TempDir, Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    let project_root = temp_dir.path();
    let defaults = [
        ("config/code_ownership.yml", config),
        ("config/teams/foo.yml", "name: Foo\ngithub:\n  team: \"@org/foo\"\n"),
        ("config/teams/bar.yml", "name: Bar\ngithub:\n  team: \"@org/bar\"\n"),
    ];
    for (path, contents) in defaults.iter().chain(files) {
        let path = project_root.join(path);
        fs::create_dir_all(path.parent().ok_or("a file needs a parent directory")?)?;
        fs::write(path, contents)?;
    }
    init_git_repo(project_root);
    git_add_all_files(project_root);
    codeowners(project_root, &["generate"])?.success();
    Ok(temp_dir)
}

fn assert_owner(project_root: &std::path::Path, file: &str, team: &str) -> Result<(), Box<dyn Error>> {
    for args in [["for-file", file].as_slice(), &["for-file", "--from-codeowners", file]] {
        codeowners(project_root, args)?
            .success()
            .stdout(predicate::str::starts_with(format!("Team: {team}\n")));
    }
    Ok(())
}

#[test]
fn test_shebang_preceding_team_annotation_is_recognized() -> Result<(), Box<dyn Error>> {
    let project = generated_project(
        SCRIPTS_CONFIG,
        &[
            ("scripts/plain.rb", "# @team Foo\nputs 1\n"),
            ("scripts/shebang_ruby.rb", "#!/usr/bin/env ruby\n# @team Foo\nputs 1\n"),
            ("scripts/shebang_node.js", "#!/usr/bin/env node\n// @team Bar\nconsole.log(1)\n"),
            ("scripts/shebang_crlf.rb", "#!/usr/bin/env ruby\r\n# @team Foo\r\nputs 1\r\n"),
        ],
    )?;
    let project_root = project.path();
    let files = [
        ("scripts/plain.rb", "Foo"),
        ("scripts/shebang_ruby.rb", "Foo"),
        ("scripts/shebang_node.js", "Bar"),
        ("scripts/shebang_crlf.rb", "Foo"),
    ];

    for (file, team) in files {
        assert_owner(project_root, file, team)?;
    }
    codeowners(project_root, &["validate"])?.success().stdout("");
    let mut validate_files = vec!["validate"];
    validate_files.extend(files.iter().map(|(file, _)| *file));
    codeowners(project_root, &validate_files)?.success().stdout("");
    Ok(())
}

#[test]
fn test_non_shebang_first_line_does_not_fall_through_to_second_line() -> Result<(), Box<dyn Error>> {
    let project = generated_project(
        SCRIPTS_CONFIG,
        &[("scripts/frozen.rb", "# frozen_string_literal: true\n# @team Foo\nputs 1\n")],
    )?;
    let project_root = project.path();

    assert_owner(project_root, "scripts/frozen.rb", "Unowned")?;
    codeowners(project_root, &["validate"])?
        .failure()
        .stdout(predicate::str::contains("scripts/frozen.rb"));
    Ok(())
}

#[test]
fn test_shebang_annotation_conflicts_with_package_owner() -> Result<(), Box<dyn Error>> {
    let project = generated_project(
        "owned_globs:\n  - \"**/*.rb\"\n",
        &[
            ("packs/payroll/package.yml", "owner: Bar\n"),
            ("packs/payroll/bin/run.rb", "#!/usr/bin/env ruby\n# @team Foo\nputs 1\n"),
        ],
    )?;
    let project_root = project.path();

    codeowners(project_root, &["for-file", "packs/payroll/bin/run.rb"])?
        .failure()
        .stdout(predicate::str::starts_with("Error: file is owned by multiple teams!\n"));
    codeowners(project_root, &["validate"])?
        .failure()
        .stdout(predicate::str::contains("packs/payroll/bin/run.rb"));
    Ok(())
}
