//! Reading the company brain's lessons (docs/FACTORY.md section 8).
//! Writing and distilling them comes in Phase 3.

use std::path::Path;

use serde::Serialize;

use crate::FactoryConfig;

/// Longest lesson text handed to a loop, in characters.
const MAX_LESSON_CHARS: usize = 800;

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Lesson {
    /// File name under `<brain.path>/lessons/`.
    pub file: String,
    pub text: String,
}

/// Up to `limit` lessons of the repo at `repo_root`, newest first. A lesson
/// is a Markdown file; its YAML front matter is left out. A missing folder
/// means no lessons yet.
pub fn load(repo_root: &Path, cfg: &FactoryConfig, limit: usize) -> Vec<Lesson> {
    let dir = repo_root.join(&cfg.brain.path).join("lessons");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
        .filter_map(|e| {
            let modified = e.metadata().and_then(|m| m.modified()).ok()?;
            Some((modified, e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    files
        .into_iter()
        .filter_map(|(_, path)| {
            let raw = std::fs::read_to_string(&path).ok()?;
            let text = strip_front_matter(&raw).trim();
            if text.is_empty() {
                return None;
            }
            let text: String = text.chars().take(MAX_LESSON_CHARS).collect();
            Some(Lesson {
                file: path.file_name()?.to_string_lossy().into_owned(),
                text,
            })
        })
        .take(limit)
        .collect()
}

fn strip_front_matter(s: &str) -> &str {
    let Some(rest) = s
        .strip_prefix("---\n")
        .or_else(|| s.strip_prefix("---\r\n"))
    else {
        return s;
    };
    match rest.find("\n---") {
        Some(end) => {
            let after = &rest[end + 4..];
            after.split_once('\n').map_or("", |(_, body)| body)
        }
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_newest_lessons_without_front_matter() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join(".agentscope/brain/lessons");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.md"),
            "---\nsource: review\n---\nRun the linter first.\n",
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("b.md"), "Keep PRs small.").unwrap();
        std::fs::write(dir.join("notes.txt"), "not a lesson").unwrap();
        let cfg = FactoryConfig::careful();
        let all = load(d.path(), &cfg, 5);
        let texts: Vec<_> = all.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["Keep PRs small.", "Run the linter first."]);
        assert_eq!(load(d.path(), &cfg, 1).len(), 1);
        assert!(load(&d.path().join("nope"), &cfg, 5).is_empty());
    }
}
