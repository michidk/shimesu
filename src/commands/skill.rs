//! `shimesu skill`: installs the bundled agent skill so it always matches this CLI version.

use crate::cli::{Output, OutputFormat};
use crate::error::{Result, ShimesuError};
use serde::Serialize;
use std::path::{Path, PathBuf};

pub const SKILL_MD: &str = include_str!("../../skills/shimesu/SKILL.md");

#[derive(Serialize)]
struct SkillInstallOutput {
    installed: Vec<PathBuf>,
}

/// Skill roots read by Claude Code and by agents following the open `.agents` convention.
fn default_roots() -> Result<Vec<PathBuf>> {
    let home = dirs::home_dir().ok_or_else(|| {
        ShimesuError::Config("Cannot locate the home directory; pass --dir".into())
    })?;
    Ok(vec![
        home.join(".agents/skills"),
        home.join(".claude/skills"),
    ])
}

fn install_into(roots: &[PathBuf]) -> Result<Vec<PathBuf>> {
    roots
        .iter()
        .map(|root| {
            let path = root.join("shimesu").join("SKILL.md");
            write_skill(&path)?;
            Ok(path)
        })
        .collect()
}

fn write_skill(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, SKILL_MD)?;
    Ok(())
}

pub fn run_skill_install(output: &Output, dirs: &[PathBuf]) -> Result<()> {
    let roots = if dirs.is_empty() {
        default_roots()?
    } else {
        dirs.to_vec()
    };
    let installed = install_into(&roots)?;

    match output.format() {
        OutputFormat::Json => output.success(SkillInstallOutput { installed }),
        OutputFormat::Human => {
            for path in &installed {
                output.ok(&format!("Installed skill to {}", path.display()));
            }
            Ok(())
        }
    }
}

pub fn run_skill_show() {
    print!("{SKILL_MD}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_skill_has_frontmatter_name() {
        assert!(SKILL_MD.starts_with("---\nname: shimesu\n"));
    }

    #[test]
    fn install_writes_skill_under_each_root_and_overwrites() {
        let temp = tempfile::tempdir().expect("tempdir");
        let roots = vec![temp.path().join("a"), temp.path().join("b")];
        let stale = roots[0].join("shimesu/SKILL.md");
        std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
        std::fs::write(&stale, "old").unwrap();

        let installed = install_into(&roots).expect("install should succeed");

        assert_eq!(installed.len(), 2);
        for path in installed {
            assert_eq!(std::fs::read_to_string(path).unwrap(), SKILL_MD);
        }
    }
}
