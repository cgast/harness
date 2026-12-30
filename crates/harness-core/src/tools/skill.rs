use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::skills::Skill;
use crate::tools::{Tool, ToolContext, ToolOutput};

/// Progressive-disclosure tool for the Agent Skills (`SKILL.md`) standard:
/// loads a skill's full Markdown instructions only when the model requests it.
pub struct LoadSkillTool {
    skills: HashMap<String, Skill>,
}

impl LoadSkillTool {
    pub fn new(skills: Vec<Skill>) -> Self {
        let map = skills.into_iter().map(|s| (s.name.clone(), s)).collect();
        Self { skills: map }
    }
}

#[async_trait]
impl Tool for LoadSkillTool {
    fn name(&self) -> &str {
        "load_skill"
    }

    fn description(&self) -> &str {
        "Load the full instructions for an available Agent Skill by name."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Exact name of the skill from the Available Skills list"
                }
            },
            "required": ["name"]
        })
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> ToolOutput {
        let Some(name) = args.get("name").and_then(Value::as_str) else {
            return ToolOutput::err("Missing required string parameter 'name'");
        };
        match self.skills.get(name) {
            Some(skill) => ToolOutput::ok(format!(
                "# Skill: {}\nRoot: {}\n\n{}",
                skill.name,
                skill.root_dir.display(),
                skill.instructions
            )),
            None => {
                let mut names: Vec<_> = self.skills.keys().cloned().collect();
                names.sort();
                ToolOutput::err(format!(
                    "Skill '{name}' not found. Available: {}",
                    names.join(", ")
                ))
            }
        }
    }
}
