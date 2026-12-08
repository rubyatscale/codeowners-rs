use crate::project::Error;
use error_stack::{Report, ResultExt};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter},
    path::{Path, PathBuf},
    sync::Mutex,
};

use super::{Caching, FileOwnerCacheEntry};

#[derive(Debug)]
pub struct GlobalCache {
    base_path: PathBuf,
    cache_directory: String,
    file_owner_cache: Option<Box<Mutex<HashMap<PathBuf, FileOwnerCacheEntry>>>>,
}

const DEFAULT_CACHE_CAPACITY: usize = 50000;

// Cached owners come from this version's annotation parsing, and an entry is only invalidated when its file changes, so a
// cache written by any other version is discarded on load. That includes the unversioned format from before this field.
const CACHE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedCache<F> {
    version: String,
    files: F,
}

impl Caching for GlobalCache {
    fn get_file_owner(&self, path: &Path) -> Result<Option<FileOwnerCacheEntry>, Report<Error>> {
        if let Some(cache_mutex) = self.file_owner_cache.as_ref()
            && let Ok(cache) = cache_mutex.lock()
            && let Some(cached_entry) = cache.get(path)
        {
            let timestamp = get_file_timestamp(path)?;
            if cached_entry.timestamp == timestamp {
                return Ok(Some(cached_entry.clone()));
            }
        }
        Ok(None)
    }

    fn write_file_owner(&self, path: &Path, owner: Option<String>) {
        if let Some(cache_mutex) = self.file_owner_cache.as_ref()
            && let Ok(mut cache) = cache_mutex.lock()
            && let Ok(timestamp) = get_file_timestamp(path)
        {
            cache.insert(path.to_path_buf(), FileOwnerCacheEntry { timestamp, owner });
        }
    }

    fn persist_cache(&self) -> Result<(), Report<Error>> {
        let cache_path = self.get_cache_path();
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(cache_path)
            .change_context(Error::Io)?;

        let writer = BufWriter::new(file);
        if let Some(cache_mutex) = self.file_owner_cache.as_ref() {
            let cache = cache_mutex.lock().map_err(|_| Error::Io)?;
            let persisted = PersistedCache {
                version: CACHE_VERSION.to_owned(),
                files: &*cache,
            };
            serde_json::to_writer(writer, &persisted).change_context(Error::SerdeJson)
        } else {
            Ok(())
        }
    }

    fn delete_cache(&self) -> Result<(), Report<Error>> {
        let cache_path = self.get_cache_path();
        tracing::debug!("Deleting cache file: {}", cache_path.display());
        fs::remove_file(cache_path).change_context(Error::Io)
    }
}

impl GlobalCache {
    pub fn new(base_path: PathBuf, cache_directory: String) -> Result<Self, Report<Error>> {
        let mut cache = Self {
            base_path,
            cache_directory,
            file_owner_cache: None,
        };
        cache.load_cache().change_context(Error::Io)?;
        Ok(cache)
    }

    fn load_cache(&mut self) -> Result<(), Report<Error>> {
        let cache_path = self.get_cache_path();
        if !cache_path.exists() {
            self.file_owner_cache = Some(Box::new(Mutex::new(HashMap::with_capacity(DEFAULT_CACHE_CAPACITY))));
            return Ok(());
        }

        let file = File::open(cache_path).change_context(Error::Io)?;
        let reader = BufReader::new(file);
        let json: Result<PersistedCache<HashMap<PathBuf, FileOwnerCacheEntry>>, _> = serde_json::from_reader(reader);
        self.file_owner_cache = match json {
            Ok(persisted) if persisted.version == CACHE_VERSION => Some(Box::new(Mutex::new(persisted.files))),
            _ => Some(Box::new(Mutex::new(HashMap::with_capacity(DEFAULT_CACHE_CAPACITY)))),
        };
        Ok(())
    }

    fn get_cache_path(&self) -> PathBuf {
        let cache_dir = self.base_path.join(PathBuf::from(&self.cache_directory));
        let _ = fs::create_dir_all(&cache_dir);

        cache_dir.join("project-file-cache.json")
    }
}
fn get_file_timestamp(path: &Path) -> Result<u64, Report<Error>> {
    let metadata = fs::metadata(path).change_context(Error::Io)?;
    metadata
        .modified()
        .change_context(Error::Io)?
        .duration_since(std::time::UNIX_EPOCH)
        .change_context(Error::Io)
        .map(|duration| duration.as_secs())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn test_cache_dir() -> Result<(), Report<Error>> {
        let temp_dir = tempdir().change_context(Error::Io)?;
        let cache_dir = "test-codeowners-cache";
        let cache = GlobalCache::new(temp_dir.path().to_path_buf(), cache_dir.to_owned())?;

        let file_path = PathBuf::from("tests/fixtures/valid_project/ruby/app/models/bank_account.rb");
        assert!(file_path.exists());
        let timestamp = get_file_timestamp(&file_path)?;

        let cache_entry = cache.get_file_owner(&file_path)?;
        assert_eq!(cache_entry, None);

        cache.write_file_owner(&file_path, Some("owner 1".to_owned()));
        let cache_entry = cache.get_file_owner(&file_path)?;
        assert_eq!(
            cache_entry,
            Some(FileOwnerCacheEntry {
                timestamp,
                owner: Some("owner 1".to_owned())
            })
        );

        cache.persist_cache().change_context(Error::Io)?;
        let persisted_cache_path = cache.get_cache_path();
        assert!(persisted_cache_path.exists());

        let cache = GlobalCache::new(temp_dir.path().to_path_buf(), cache_dir.to_owned())?;
        let cache_entry = cache.get_file_owner(&file_path)?;
        assert_eq!(
            cache_entry,
            Some(FileOwnerCacheEntry {
                timestamp,
                owner: Some("owner 1".to_owned())
            })
        );

        cache.delete_cache().change_context(Error::Io)?;
        assert!(!persisted_cache_path.exists());

        Ok(())
    }

    #[test]
    fn test_corrupted_cache() -> Result<(), Report<Error>> {
        let temp_dir = tempdir().change_context(Error::Io)?;
        let cache_dir = "test-codeowners-cache";
        let cache = GlobalCache::new(temp_dir.path().to_path_buf(), cache_dir.to_owned())?;
        let cache_path = cache.get_cache_path();
        fs::write(cache_path, "corrupted_cache").change_context(Error::Io)?;

        // When the cache is corrupted, it should be ignored and a new cache should be created
        let cache = GlobalCache::new(temp_dir.path().to_path_buf(), cache_dir.to_owned())?;
        let file_path = PathBuf::from("tests/fixtures/valid_project/ruby/app/models/bank_account.rb");
        let cache_entry = cache.get_file_owner(&file_path)?;
        assert_eq!(cache_entry, None);
        Ok(())
    }

    #[test]
    fn test_cache_from_another_version_is_ignored() -> Result<(), Report<Error>> {
        let temp_dir = tempdir().change_context(Error::Io)?;
        let cache_dir = "test-codeowners-cache";
        let file_path = PathBuf::from("tests/fixtures/valid_project/ruby/app/models/bank_account.rb");
        let files = HashMap::from([(
            file_path.clone(),
            FileOwnerCacheEntry {
                timestamp: get_file_timestamp(&file_path)?,
                owner: Some("owner 1".to_owned()),
            },
        )]);
        let unversioned = serde_json::to_string(&files).change_context(Error::SerdeJson)?;
        let other_version = serde_json::to_string(&PersistedCache {
            version: "0.0.0".to_owned(),
            files: &files,
        })
        .change_context(Error::SerdeJson)?;

        for contents in [unversioned, other_version] {
            let cache = GlobalCache::new(temp_dir.path().to_path_buf(), cache_dir.to_owned())?;
            fs::write(cache.get_cache_path(), contents).change_context(Error::Io)?;

            let cache = GlobalCache::new(temp_dir.path().to_path_buf(), cache_dir.to_owned())?;
            assert_eq!(cache.get_file_owner(&file_path)?, None);
        }
        Ok(())
    }
}
