use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::model::DraftId;

pub(crate) const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DraftFiles {
    root: PathBuf,
}

impl DraftFiles {
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("drafts"),
        }
    }

    #[must_use]
    pub fn attachments_dir(&self) -> PathBuf {
        self.root.parent().unwrap_or(&self.root).join("attachments")
    }

    pub fn store_attachment(
        &self,
        draft: &DraftId,
        filename: &str,
        bytes: &[u8],
    ) -> Result<(String, PathBuf), std::io::Error> {
        let att_id = Uuid::new_v4().to_string();
        let path = self.store_carried(draft, &att_id, filename, bytes)?;
        Ok((att_id, path))
    }

    pub fn store_carried(
        &self,
        draft: &DraftId,
        att_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, std::io::Error> {
        if !is_safe_segment(draft.as_str()) || !is_safe_segment(att_id) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid draft or attachment id",
            ));
        }
        let dir = self.root.join(draft.as_str());
        fs::create_dir_all(&dir)?;
        let clean_name = sanitize_filename(filename);
        let path = dir.join(format!("{att_id}-{clean_name}"));
        fs::write(&path, bytes)?;
        Ok(path)
    }

    pub fn remove_draft_dir(&self, draft: &DraftId) {
        if !is_safe_segment(draft.as_str()) {
            return;
        }
        let dir = self.root.join(draft.as_str());
        if dir.exists()
            && let Err(err) = fs::remove_dir_all(&dir)
        {
            tracing::warn!(error = %err, "failed to remove draft folder");
        }
    }

    pub fn remove_attachment_files(&self, paths: &[String]) {
        let dir = self.attachments_dir();
        for raw in paths {
            let path = Path::new(raw);
            let inside = path.starts_with(&dir)
                && !path
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir));
            if inside && path.exists() {
                super::log_err("remove attachment file", fs::remove_file(path));
            }
        }
    }

    pub fn remove_draft_files(&self, draft: &DraftId, paths: &[String]) {
        if !is_safe_segment(draft.as_str()) {
            return;
        }
        let dir = self.root.join(draft.as_str());
        for raw in paths {
            let path = Path::new(raw);
            let inside = path.starts_with(&dir)
                && !path
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir));
            if inside && path.exists() {
                super::log_err("remove draft attachment file", fs::remove_file(path));
            }
        }
        if dir.exists() {
            let _removed = fs::remove_dir(&dir).is_ok();
        }
    }

    pub fn read_attachment(&self, draft: &DraftId, raw_path: &str) -> Result<Vec<u8>, String> {
        if !is_safe_segment(draft.as_str()) {
            return Err("invalid draft id".to_owned());
        }
        let candidate = Path::new(raw_path);
        if candidate
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err("attachment path is outside storage".to_owned());
        }
        let canonical = fs::canonicalize(candidate).map_err(|err| err.to_string())?;
        let draft_dir = self.root.join(draft.as_str());
        let att_dir = self.attachments_dir();
        let allowed = [&draft_dir, &att_dir]
            .into_iter()
            .any(|dir| fs::canonicalize(dir).is_ok_and(|base| canonical.starts_with(&base)));
        if !allowed {
            return Err("attachment path is outside storage".to_owned());
        }
        fs::read(&canonical).map_err(|err| err.to_string())
    }

    pub fn sweep_orphans(&self, live: &HashSet<DraftId>) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(s) = name.to_str() else {
                continue;
            };
            if live.contains(s) {
                continue;
            }
            remove_orphan_entry(&entry.path());
        }
    }

    pub fn sweep_orphan_attachments(&self, live_paths: &HashSet<String>) {
        let dir = self.attachments_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let key = path.to_string_lossy();
            if live_paths.contains(key.as_ref()) {
                continue;
            }
            remove_orphan_entry(&path);
        }
    }
}

fn remove_orphan_entry(path: &Path) {
    let res = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    if let Err(err) = res {
        tracing::warn!(error = %err, "failed to sweep orphan draft entry");
    }
}

fn is_safe_segment(s: &str) -> bool {
    !s.is_empty()
        && !s.contains('/')
        && !s.contains('\\')
        && !s.contains('\0')
        && s != "."
        && s != ".."
}

#[must_use]
pub(crate) fn sanitize_filename(name: &str) -> Cow<'_, str> {
    let clean = !name.is_empty()
        && !name.starts_with('.')
        && name.trim() == name
        && name.chars().take(121).count() <= 120
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '\0'));
    if clean {
        return Cow::Borrowed(name);
    }
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        Cow::Borrowed("attachment")
    } else {
        Cow::Owned(trimmed.chars().take(120).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_attachment_rejects_paths_outside_draft_and_attachment_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let files = DraftFiles::new(dir.path());
        let draft = DraftId("d1".to_owned());
        let (_id, stored) = files.store_attachment(&draft, "ok.txt", b"hello").unwrap();
        assert_eq!(
            files
                .read_attachment(&draft, &stored.to_string_lossy())
                .unwrap(),
            b"hello",
            "reads file stored inside draft directory"
        );

        let outside = dir.path().join("tokens.json");
        fs::write(&outside, b"secret-token").unwrap();
        assert!(
            files
                .read_attachment(&draft, &outside.to_string_lossy())
                .is_err(),
            "rejects sibling file outside draft and attachments directories"
        );

        let other_draft = DraftId("d2".to_owned());
        let (_other_id, other_stored) = files
            .store_attachment(&other_draft, "other.txt", b"private")
            .unwrap();
        assert!(
            files
                .read_attachment(&draft, &other_stored.to_string_lossy())
                .is_err(),
            "rejects attachment belonging to another draft"
        );

        let traversal = format!("{}/../tokens.json", dir.path().join("drafts/d1").display());
        assert!(
            files.read_attachment(&draft, &traversal).is_err(),
            "rejects parent-dir traversal"
        );
    }
}
