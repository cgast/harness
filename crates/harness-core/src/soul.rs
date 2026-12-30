use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// A Soul YAML document defining personality, ethics, boundaries, and domain context.
/// Fully compatible with `souls/*.yaml` from Harness v1.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SoulDocument {
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub layers: SoulLayers,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SoulLayers {
    #[serde(default)]
    pub boundaries: Vec<String>,
    #[serde(default)]
    pub ethics: Vec<String>,
    #[serde(default)]
    pub character: Option<SoulCharacter>,
    #[serde(default)]
    pub context: Option<SoulContext>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SoulCharacter {
    #[serde(default)]
    pub traits: Vec<String>,
    #[serde(default)]
    pub style: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SoulContext {
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub audience: Option<String>,
    #[serde(default)]
    pub special_instructions: Vec<String>,
}

fn default_version() -> u32 {
    1
}

impl SoulDocument {
    /// Load a single soul document from a YAML file.
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        let doc: Self = serde_yaml_ng::from_str(&raw)?;
        Ok(doc)
    }

    /// Find a soul by ID across candidate directories.
    pub fn find(id: &str, dirs: &[PathBuf]) -> Option<Self> {
        for dir in dirs {
            for ext in ["yaml", "yml"] {
                let candidate = dir.join(format!("{id}.{ext}"));
                if candidate.exists() {
                    if let Ok(soul) = Self::load(&candidate) {
                        return Some(soul);
                    }
                }
            }
        }
        None
    }

    /// List all available souls across candidate directories (deduplicated by ID).
    pub fn list_all(dirs: &[PathBuf]) -> Vec<Self> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let is_yaml = matches!(
                    path.extension().and_then(|e| e.to_str()),
                    Some("yaml" | "yml")
                );
                if !is_yaml {
                    continue;
                }
                if let Ok(doc) = Self::load(&path) {
                    if seen.insert(doc.id.clone()) {
                        out.push(doc);
                    }
                }
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Render the soul into a deterministic system-prompt section (prefix-cache friendly).
    pub fn render_prompt(&self) -> String {
        let mut sections = Vec::new();
        sections.push(format!("You are {}.", self.name));

        if !self.layers.boundaries.is_empty() {
            let items = self
                .layers
                .boundaries
                .iter()
                .map(|b| format!("- {b}"))
                .collect::<Vec<_>>()
                .join("\n");
            sections.push(format!("## Boundaries (non-negotiable)\n{items}"));
        }

        if !self.layers.ethics.is_empty() {
            let items = self
                .layers
                .ethics
                .iter()
                .map(|e| format!("- {e}"))
                .collect::<Vec<_>>()
                .join("\n");
            sections.push(format!("## Ethics & Values\n{items}"));
        }

        if let Some(ref ch) = self.layers.character {
            let mut lines = Vec::new();
            for t in &ch.traits {
                lines.push(format!("- {t}"));
            }
            let mut style_keys: Vec<_> = ch.style.keys().collect();
            style_keys.sort(); // deterministic order for KV/prompt caching!
            for k in style_keys {
                lines.push(format!("- Style ({k}): {}", ch.style[k]));
            }
            if !lines.is_empty() {
                sections.push(format!("## Character & Style\n{}", lines.join("\n")));
            }
        }

        if let Some(ref ctx) = self.layers.context {
            let mut lines = Vec::new();
            if let Some(ref d) = ctx.domain {
                lines.push(format!("- Domain: {d}"));
            }
            if let Some(ref a) = ctx.audience {
                lines.push(format!("- Audience: {a}"));
            }
            for inst in &ctx.special_instructions {
                lines.push(format!("- {inst}"));
            }
            if !lines.is_empty() {
                sections.push(format!("## Context\n{}", lines.join("\n")));
            }
        }

        sections.join("\n\n")
    }
}
