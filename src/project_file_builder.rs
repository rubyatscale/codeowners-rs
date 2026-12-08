use error_stack::Report;
use lazy_static::lazy_static;
use regex::Regex;
use std::path::{Path, PathBuf};

use crate::{
    cache::{Cache, Caching},
    project::{Error, ProjectFile},
};

pub struct ProjectFileBuilder<'a> {
    global_cache: &'a Cache,
}

lazy_static! {
    static ref TEAM_REGEX: Regex =
        Regex::new(r#"^(?:#|//|<!--|<%#)\s*(?:@?team:?\s*)(.*?)\s*(?:-->|%>)?$"#).expect("error compiling regular expression");
}

impl<'a> ProjectFileBuilder<'a> {
    pub fn new(global_cache: &'a Cache) -> Self {
        Self { global_cache }
    }

    pub(crate) fn build(&self, path: PathBuf) -> ProjectFile {
        if let Ok(Some(cached_project_file)) = self.get_project_file_from_cache(&path) {
            return cached_project_file;
        }

        let project_file = build_project_file_without_cache(&path);

        self.save_project_file_to_cache(&path, &project_file);

        project_file
    }

    fn get_project_file_from_cache(&self, path: &Path) -> Result<Option<ProjectFile>, Report<Error>> {
        self.global_cache.get_file_owner(path).map(|entry| {
            entry.map(|e| ProjectFile {
                path: path.to_path_buf(),
                owner: e.owner,
            })
        })
    }

    fn save_project_file_to_cache(&self, path: &Path, project_file: &ProjectFile) {
        self.global_cache.write_file_owner(path, project_file.owner.clone());
    }
}

fn owner_from_content(content: &str) -> Option<String> {
    let mut lines = content.lines();
    let first_line = lines.next()?;
    let annotation_line = if first_line.starts_with("#!") { lines.next()? } else { first_line };

    TEAM_REGEX
        .captures(annotation_line)
        .and_then(|cap| cap.get(1))
        .map(|m| m.as_str().to_string())
}

pub(crate) fn build_project_file_without_cache(path: &PathBuf) -> ProjectFile {
    let owner = std::fs::read_to_string(path).ok().and_then(|content| owner_from_content(&content));

    ProjectFile { path: path.clone(), owner }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    type FirstLine = &'static str;
    type Owner = &'static str;

    #[test]
    fn test_team_regex() {
        let mut map: HashMap<FirstLine, Owner> = HashMap::new();
        map.insert("// @team Foo", "Foo");
        map.insert("// @team Foo Bar", "Foo Bar");
        map.insert("// @team Zoo", "Zoo");
        map.insert("// @team: Zoo Foo", "Zoo Foo");
        map.insert("# @team: Bap", "Bap");
        map.insert("# @team: Bap Hap", "Bap Hap");
        map.insert("<!-- @team: Zoink -->", "Zoink");
        map.insert("<!-- @team: Zoink Err -->", "Zoink Err");
        map.insert("<%# @team: Zap %>", "Zap");
        map.insert("<%# @team: Zap Zip%>", "Zap Zip");
        map.insert("<!-- @team Blast -->", "Blast");
        map.insert("<!-- @team Blast Off -->", "Blast Off");

        // New team: format (without @ symbol)
        map.insert("# team: MyTeam", "MyTeam");
        map.insert("// team: MyTeam", "MyTeam");
        map.insert("<!-- team: MyTeam -->", "MyTeam");
        map.insert("<%# team: MyTeam %>", "MyTeam");

        for (key, value) in map {
            let owner = TEAM_REGEX.captures(key).and_then(|cap| cap.get(1)).map(|m| m.as_str());
            assert_eq!(owner, Some(value));
        }
    }

    #[test]
    fn test_owner_from_content_with_shebang() {
        assert_eq!(
            owner_from_content("#!/usr/bin/env ruby\n# @team Foo\nputs 1\n"),
            Some("Foo".to_string())
        );
        assert_eq!(
            owner_from_content("#!/usr/bin/env node\n// @team Bar\nconsole.log(1)\n"),
            Some("Bar".to_string())
        );
        assert_eq!(
            owner_from_content("#!/usr/bin/env python3\n# @team: Core Team\n"),
            Some("Core Team".to_string())
        );
        assert_eq!(owner_from_content("#!/bin/sh\n# team: Infra\n"), Some("Infra".to_string()));
        assert_eq!(
            owner_from_content("#!/usr/bin/env ruby\r\n# @team Foo\r\nputs 1\r\n"),
            Some("Foo".to_string())
        );
    }

    #[test]
    fn test_owner_from_content_edge_cases() {
        assert_eq!(owner_from_content(""), None);
        assert_eq!(owner_from_content("#!/usr/bin/env ruby"), None);
        assert_eq!(owner_from_content("#!/usr/bin/env ruby\n"), None);
        assert_eq!(owner_from_content("#!/usr/bin/env ruby\nputs 1\n"), None);
        assert_eq!(owner_from_content("#!/usr/bin/env ruby\n\n# @team Foo\n"), None);
        assert_eq!(owner_from_content("# frozen_string_literal: true\n# @team Foo\n"), None);
        assert_eq!(owner_from_content("#!/usr/bin/env ruby\n#!/usr/bin/env ruby\n# @team Foo\n"), None);
    }

    #[test]
    fn test_build_project_file_without_cache_with_shebang() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("shebang.rb");
        std::fs::write(&script, "#!/usr/bin/env ruby\n# @team Foo\nputs 1\n").unwrap();

        let project_file = build_project_file_without_cache(&script);
        assert_eq!(project_file.owner, Some("Foo".to_string()));
    }
}
