use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{HarnessError, Result};

/// Workspace permission boundaries enforced before file and shell operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspacePermissions {
    /// Additional explicitly allowed path prefixes or globs.
    pub allowed_paths: Vec<String>,
    /// Explicitly denied path prefixes, globs, or basenames (highest priority).
    pub denied_paths: Vec<String>,
    /// Allow accessing paths outside `workdir`. Default: `false`.
    pub allow_outside_workdir: bool,
    /// Restrict shell `workdir` overrides to inside `workdir`. Default: `true`.
    pub shell_restrict_to_workdir: bool,
}

impl Default for WorkspacePermissions {
    fn default() -> Self {
        Self {
            allowed_paths: Vec::new(),
            denied_paths: vec![
                ".env".to_string(),
                ".env.*".to_string(),
                "*.pem".to_string(),
                "*.key".to_string(),
                ".git/config".to_string(),
            ],
            allow_outside_workdir: false,
            shell_restrict_to_workdir: true,
        }
    }
}

/// Hardened path boundary guard that resolves symlinks via `canonicalize()`
/// so symlink tricks inside the workspace cannot escape confinement.
#[derive(Debug, Clone)]
pub struct WorkspaceGuard {
    workdir: PathBuf,
    permissions: WorkspacePermissions,
}

impl WorkspaceGuard {
    pub fn new(workdir: impl AsRef<Path>, permissions: WorkspacePermissions) -> Self {
        let abs = make_lexical_absolute(workdir.as_ref());
        let canonical = std::fs::canonicalize(&abs).unwrap_or(abs);
        Self {
            workdir: canonical,
            permissions,
        }
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    pub fn permissions(&self) -> &WorkspacePermissions {
        &self.permissions
    }

    /// Validate a target file or directory path and return its canonicalized safe path.
    pub fn validate_path(&self, target: impl AsRef<Path>) -> Result<PathBuf> {
        let resolved = self.resolve_symlink_safe(target.as_ref())?;

        // 1. Denied rules always win
        if self.matches_any(&resolved, &self.permissions.denied_paths) {
            return Err(HarnessError::WorkspaceDenied(format!(
                "Path '{}' matches a denied pattern",
                resolved.display()
            )));
        }

        // 2. Workdir confinement
        if !self.permissions.allow_outside_workdir && !resolved.starts_with(&self.workdir) {
            return Err(HarnessError::WorkspaceDenied(format!(
                "Path '{}' is outside workspace '{}'",
                resolved.display(),
                self.workdir.display()
            )));
        }

        // 3. Explicit allowlist (if non-empty)
        if !self.permissions.allowed_paths.is_empty()
            && !self.matches_any(&resolved, &self.permissions.allowed_paths)
        {
            return Err(HarnessError::WorkspaceDenied(format!(
                "Path '{}' does not match any allowed path pattern",
                resolved.display()
            )));
        }

        Ok(resolved)
    }

    /// Validate a requested shell working directory.
    pub fn validate_shell_workdir(&self, requested: Option<&str>) -> Result<PathBuf> {
        match requested {
            None | Some("") => Ok(self.workdir.clone()),
            Some(dir) => {
                let resolved = self.resolve_symlink_safe(Path::new(dir))?;
                if self.permissions.shell_restrict_to_workdir
                    && !resolved.starts_with(&self.workdir)
                {
                    return Err(HarnessError::WorkspaceDenied(format!(
                        "Shell workdir '{}' is outside workspace '{}'",
                        resolved.display(),
                        self.workdir.display()
                    )));
                }
                if self.matches_any(&resolved, &self.permissions.denied_paths) {
                    return Err(HarnessError::WorkspaceDenied(format!(
                        "Shell workdir '{}' matches a denied pattern",
                        resolved.display()
                    )));
                }
                Ok(resolved)
            }
        }
    }

    /// Canonicalize `target` even if the leaf file does not exist yet (for `file_write`):
    /// walks up to the deepest existing ancestor, canonicalizes it to resolve any symlinks,
    /// then appends the remaining normalized path components.
    fn resolve_symlink_safe(&self, target: &Path) -> Result<PathBuf> {
        let joined = if target.is_absolute() {
            target.to_path_buf()
        } else {
            self.workdir.join(target)
        };
        let normalized = normalize_lexical(&joined);

        if let Ok(canon) = std::fs::canonicalize(&normalized) {
            return Ok(canon);
        }

        // Walk up until we find an existing ancestor to canonicalize
        let mut cursor = normalized.as_path();
        let mut suffix_parts = Vec::new();
        while !cursor.exists() {
            if let Some(name) = cursor.file_name() {
                suffix_parts.push(name.to_os_string());
            }
            match cursor.parent() {
                Some(parent) if parent != cursor => cursor = parent,
                _ => break,
            }
        }

        let mut base = std::fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
        for part in suffix_parts.into_iter().rev() {
            base.push(part);
        }
        Ok(base)
    }

    fn matches_any(&self, resolved: &Path, patterns: &[String]) -> bool {
        patterns.iter().any(|p| self.match_pattern(resolved, p))
    }

    fn match_pattern(&self, resolved: &Path, pattern: &str) -> bool {
        let resolved_str = resolved.to_string_lossy();

        // Basename-only pattern (no path separators), e.g. ".env", "*.key", ".env.*"
        if !pattern.contains('/') && !pattern.contains(std::path::MAIN_SEPARATOR) {
            if let Some(file_name) = resolved.file_name().and_then(|n| n.to_str()) {
                return glob_match(pattern, file_name);
            }
            return false;
        }

        let full_pattern = if Path::new(pattern).is_absolute() {
            PathBuf::from(pattern)
        } else {
            self.workdir.join(pattern)
        };
        let pat_str = normalize_lexical(&full_pattern)
            .to_string_lossy()
            .to_string();

        if !pat_str.contains('*') && !pat_str.contains('?') {
            return resolved == Path::new(&pat_str) || resolved.starts_with(&pat_str);
        }

        glob_match(&pat_str, &resolved_str)
    }
}

fn make_lexical_absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize_lexical(path)
    } else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_lexical(&cwd.join(path))
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// Minimal zero-dependency glob matcher supporting `*`, `**`, and `?`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_inner(&p, &t)
}

fn glob_match_inner(p: &[char], t: &[char]) -> bool {
    match (p.first(), t.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            if p.get(1) == Some(&'*') {
                // `**` matches across path separators
                let rest = if p.get(2) == Some(&'/') {
                    &p[3..]
                } else {
                    &p[2..]
                };
                glob_match_inner(rest, t) || (!t.is_empty() && glob_match_inner(p, &t[1..]))
            } else {
                // `*` matches anything except `/`
                glob_match_inner(&p[1..], t)
                    || (!t.is_empty() && t[0] != '/' && glob_match_inner(p, &t[1..]))
            }
        }
        (Some('?'), Some(&c)) if c != '/' => glob_match_inner(&p[1..], &t[1..]),
        (Some(&pc), Some(&tc)) if pc == tc => glob_match_inner(&p[1..], &t[1..]),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn blocks_traversal_and_default_secrets() {
        let dir = TempDir::new().unwrap();
        let guard = WorkspaceGuard::new(dir.path(), WorkspacePermissions::default());

        assert!(guard.validate_path("notes.md").is_ok());
        assert!(guard.validate_path("sub/new_file.txt").is_ok());
        assert!(guard.validate_path("../../etc/passwd").is_err());
        assert!(guard.validate_path(".env").is_err());
        assert!(guard.validate_path("config/.env.production").is_err());
        assert!(guard.validate_path("tls/server.key").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn blocks_symlink_escape_outside_workspace() {
        let workspace = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "top-secret").unwrap();

        let link = workspace.path().join("escape_link");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();

        let guard = WorkspaceGuard::new(workspace.path(), WorkspacePermissions::default());
        assert!(guard.validate_path("escape_link/secret.txt").is_err());
        assert!(guard.validate_path("escape_link/new_file.txt").is_err());
    }
}
