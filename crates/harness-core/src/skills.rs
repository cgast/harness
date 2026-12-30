use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{HarnessError, Result};

/// A skill loaded from the open Agent Skills standard (`skills/<name>/SKILL.md`
/// with YAML frontmatter + Markdown instructions).
///
/// Supports progressive disclosure: only `name` + `description` are advertised in
/// the system prompt, and the full `instructions` body is loaded on demand via
/// the `load_skill` tool (saving context tokens, especially on local models).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// Full markdown instruction body (after frontmatter).
    pub instructions: String,
    /// Directory containing `SKILL.md` and optional `scripts/` / `references/` files.
    pub root_dir: PathBuf,
    /// If `true`, instructions are always injected into the system prompt.
    #[serde(default)]
    pub always_active: bool,
}

#[derive(Debug, Deserialize)]
struct SkillFrontmatter {
    name: String,
    description: String,
    #[serde(default)]
    always_active: bool,
}

impl Skill {
    /// Parse a `SKILL.md` file with `---` YAML frontmatter.
    pub fn load_markdown(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        let (frontmatter, body) = split_frontmatter(&raw).ok_or_else(|| {
            HarnessError::Config(format!(
                "SKILL.md '{}' is missing YAML frontmatter delimited by '---'",
                path.display()
            ))
        })?;

        let meta: SkillFrontmatter = serde_yaml_ng::from_str(frontmatter)?;
        let root_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        Ok(Self {
            name: meta.name,
            description: meta.description,
            instructions: body.trim().to_string(),
            root_dir,
            always_active: meta.always_active,
        })
    }

    /// Discover all `skills/<dir>/SKILL.md` files across candidate directories.
    pub fn discover(dirs: &[PathBuf]) -> Vec<Self> {
        let mut seen = HashSet::new();
        let mut skills = Vec::new();

        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let skill_file = path.join("SKILL.md");
                    if skill_file.is_file() {
                        match Self::load_markdown(&skill_file) {
                            Ok(skill) => {
                                if seen.insert(skill.name.clone()) {
                                    skills.push(skill);
                                }
                            }
                            Err(err) => {
                                tracing::warn!(path = %skill_file.display(), error = %err, "Skipping invalid SKILL.md");
                            }
                        }
                    }
                }
            }
        }

        skills.sort_by(|a, b| a.name.cmp(&b.name));
        skills
    }

    /// Render a compact, prefix-stable catalog of available skills for progressive disclosure.
    pub fn render_catalog(skills: &[Self]) -> String {
        if skills.is_empty() {
            return String::new();
        }

        let mut out = String::new();

        // Always-active skills get injected directly
        for skill in skills.iter().filter(|s| s.always_active) {
            out.push_str(&format!(
                "## Skill: {}\n{}\n\n",
                skill.name, skill.instructions
            ));
        }

        // On-demand skills advertise only name + description (~15 tokens each)
        let on_demand: Vec<&Skill> = skills.iter().filter(|s| !s.always_active).collect();
        if !on_demand.is_empty() {
            out.push_str("## Available Skills (Agent Skills Standard)\n");
            out.push_str(
                "Call the `load_skill` tool with a skill's name to read its full instructions when relevant:\n",
            );
            for skill in on_demand {
                out.push_str(&format!("- **{}**: {}\n", skill.name, skill.description));
            }
        }

        out.trim().to_string()
    }
}

fn split_frontmatter(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_start_matches('\u{feff}');
    let rest = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))?;
    if let Some(idx) = rest.find("\n---") {
        let fm = &rest[..idx];
        let after = &rest[idx + 4..];
        let body = after
            .strip_prefix("\r\n")
            .or_else(|| after.strip_prefix('\n'))
            .unwrap_or(after);
        Some((fm, body))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn loads_skill_md_frontmatter_and_body() {
        let dir = TempDir::new().unwrap();
        let skill_dir = dir.path().join("demo");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: Does demo things.\n---\n\n# Instructions\nStep 1.\n",
        )
        .unwrap();

        let skills = Skill::discover(&[dir.path().to_path_buf()]);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "demo-skill");
        assert_eq!(skills[0].description, "Does demo things.");
        assert!(skills[0].instructions.contains("Step 1."));
    }
}
