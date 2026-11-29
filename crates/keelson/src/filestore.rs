//! The native file store: one file per upload in a `files/` folder.
use keelson_core::files::FileStore;
use std::path::PathBuf;

pub struct LocalDir {
    pub dir: PathBuf,
}

impl LocalDir {
    /// The path for an id; ids are made by Keelson, but a store still refuses anything that is not plain letters and digits.
    fn path(&self, id: &str) -> Result<PathBuf, String> {
        if id.is_empty() || id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err("not a valid file id".to_string());
        }
        Ok(self.dir.join(id))
    }
}

impl FileStore for LocalDir {
    fn put(&self, id: &str, bytes: &[u8]) -> Result<(), String> {
        let path = self.path(id)?;
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }
    fn get(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        std::fs::read(self.path(id)?).map(Some).map_err(|e| e.to_string())
    }
    fn delete(&self, id: &str) -> Result<(), String> {
        match std::fs::remove_file(self.path(id)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

/// Where uploaded files live: a `files` folder beside the SQLite file, or, with
/// PostgreSQL, inside the data folder (`KEELSON_DATA_DIR`, else the current one).
pub fn files_dir(db_path: &str) -> PathBuf {
    if crate::backends::is_postgres_url(db_path) {
        let base = std::env::var("KEELSON_DATA_DIR").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| ".".to_string());
        PathBuf::from(base).join("files")
    } else {
        std::path::Path::new(db_path).parent().map(|p| p.join("files")).unwrap_or_else(|| PathBuf::from("files"))
    }
}

/// Copy a folder and everything in it.
pub fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if src.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_round_trip_and_bad_ids() {
        let dir = std::env::temp_dir().join(format!("keelson-fs-{}", std::process::id()));
        let s = LocalDir { dir: dir.join("files") };
        s.put("ab12", b"hello").unwrap();
        assert_eq!(s.get("ab12").unwrap().unwrap(), b"hello");
        s.delete("ab12").unwrap();
        assert!(s.get("ab12").is_err());
        assert!(s.delete("ab12").is_ok());
        assert!(s.put("../x", b"no").is_err() && s.get("a/b").is_err() && s.get("").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dir_beside_the_database() {
        assert_eq!(files_dir("keelson.db"), PathBuf::from("files"));
        assert_eq!(files_dir("data/keelson.db"), PathBuf::from("data").join("files"));
    }
}
