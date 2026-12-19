//! Strict access to the global Lexomis priority source.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_yaml::{Mapping, Value};

#[derive(Clone, Copy, Debug)]
pub enum Category {
    Agents,
    Profiles,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub model: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alias {
    pub name: String,
    pub template: Option<String>,
    pub priority: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Priority {
    pub agents: Vec<Alias>,
    pub profiles: Vec<Alias>,
}

#[derive(Debug)]
pub enum PriorityError {
    Io(std::io::Error),
    Invalid(String),
}

impl fmt::Display for PriorityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Invalid(e) => f.write_str(e),
        }
    }
}
impl std::error::Error for PriorityError {}
impl From<std::io::Error> for PriorityError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

fn invalid(message: &str) -> PriorityError {
    PriorityError::Invalid(message.to_owned())
}

fn resolve_config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OPENCODE_CONFIG_DIR") {
        return dir.into();
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("opencode")
}

pub fn priority_path() -> PathBuf {
    resolve_config_dir().join("agents").join("priority.yaml")
}

fn field<'a>(map: &'a Mapping, name: &str) -> Option<&'a Value> {
    map.get(Value::String(name.to_owned()))
}
fn mapping(value: &Value) -> Result<&Mapping, PriorityError> {
    value
        .as_mapping()
        .ok_or_else(|| invalid("expected mapping"))
}
fn string(value: &Value) -> Result<&str, PriorityError> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::trim)
        .ok_or_else(|| invalid("expected non-empty string"))
}

fn parse(content: &str) -> Result<Priority, PriorityError> {
    let value: Value = serde_yaml::from_str(content).map_err(|e| PriorityError::Invalid(e.to_string()))?;
    let root = mapping(&value)?;
    let mut models = HashMap::new();
    if let Some(value) = field(root, "models") {
        for item in value
            .as_sequence()
            .ok_or_else(|| invalid("models must be a list"))?
        {
            let item = mapping(item)?;
            let id = string(field(item, "id").ok_or_else(|| invalid("missing model id"))?)?;
            let model = string(field(item, "model").ok_or_else(|| invalid("missing model reference"))?)?;
            let (provider, rest) = model
                .split_once('/')
                .ok_or_else(|| invalid("invalid model reference"))?;
            if provider.is_empty()
                || provider.contains('#')
                || rest.is_empty()
                || rest.split('#').count() > 2
                || rest.ends_with('#')
                || models.insert(id.to_owned(), model.to_owned()).is_some()
            {
                return Err(invalid("invalid or duplicate model"));
            }
        }
    }
    let parse_category = |key: &str| -> Result<Vec<Alias>, PriorityError> {
        let Some(category) = field(root, key) else {
            return Ok(Vec::new());
        };
        mapping(category)?
            .iter()
            .map(|(name, value)| {
                let name = string(name)?.to_owned();
                let value = mapping(value)?;
                let template = field(value, "template")
                    .map(string)
                    .transpose()?
                    .map(str::to_owned);
                if key == "agents" && template.is_none() {
                    return Err(invalid("agent needs template"));
                }
                if let Some(profile) = field(value, "profile")
                    && profile.as_str().is_none()
                {
                    return Err(invalid("profile must be a string"));
                }
                let priority = match field(value, "priority") {
                    Some(list) => list
                        .as_sequence()
                        .ok_or_else(|| invalid("priority must be a list"))?
                        .iter()
                        .map(|entry| {
                            let id = string(entry)?;
                            let model = models.get(id).ok_or_else(|| invalid("unknown model id"))?;
                            Ok(Entry {
                                id: id.to_owned(),
                                model: Some(model.clone()),
                            })
                        })
                        .collect::<Result<Vec<_>, PriorityError>>()?,
                    None if key == "agents" => Vec::new(),
                    None => return Err(invalid("profile needs priority")),
                };
                Ok(Alias {
                    name,
                    template,
                    priority,
                })
            })
            .collect()
    };
    let profiles = parse_category("profiles")?;
    let agents = parse_category("agents")?;
    if let Some(value) = field(root, "agents") {
        for (_, agent) in mapping(value)? {
            if let Some(profile) = field(mapping(agent)?, "profile").and_then(Value::as_str)
                && !profile.is_empty()
                && !profiles.iter().any(|p| p.name == profile)
            {
                return Err(invalid("unknown profile"));
            }
        }
    }
    Ok(Priority { agents, profiles })
}

pub fn read_priority(path: &Path) -> Result<Priority, PriorityError> {
    parse(&fs::read_to_string(path)?)
}

// Recognize only unambiguous block-style key lines; reject anything else rather than rewrite it.
fn key_line(line: &str) -> Option<(usize, String)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let text = line[indent..].trim_end_matches(['\r', '\n']);
    let (key, rest) = text.split_once(':')?;
    if !rest.trim().is_empty() && !rest.trim_start().starts_with('#') {
        return None;
    }
    let value: Value = serde_yaml::from_str(key).ok()?;
    Some((indent, value.as_str()?.to_owned()))
}

fn edited(
    content: &str,
    category: Category,
    name: &str,
    index: usize,
    expected_len: usize,
) -> Result<String, PriorityError> {
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let category_name = match category {
        Category::Agents => "agents",
        Category::Profiles => "profiles",
    };
    let mut parent = None;
    let mut alias = None;
    let mut list = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some((indent, key)) = key_line(line) {
            if indent == 0 {
                parent = (key == category_name).then_some(indent);
                alias = None;
            } else if parent.is_some() && alias.is_none() && key == name {
                alias = Some(indent);
            } else if let Some(a) = alias {
                if indent <= a {
                    alias = None;
                } else if key == "priority" {
                    list = Some((i, indent));
                    break;
                }
            }
        }
    }
    let (start, indent) = list.ok_or_else(|| invalid("priority block cannot be located safely"))?;
    let mut entries = Vec::new();
    let mut pending = start + 1;
    let mut entry_indent = None;
    let mut end = None;
    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        let text = line.trim_end_matches(['\r', '\n']);
        let trimmed = text.trim_start_matches(' ');
        let depth = text.len() - trimmed.len();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if depth <= indent {
            end = Some(pending);
            break;
        }
        if trimmed.starts_with("- ") || trimmed == "-" {
            let d = *entry_indent.get_or_insert(depth);
            if depth == d {
                entries.push((pending, i));
                pending = i + 1;
            } else if depth < d {
                return Err(invalid("ambiguous list"));
            }
        }
    }
    if entries.len() != expected_len || index >= entries.len() {
        return Err(invalid("priority list is not safely editable"));
    }
    // Only standalone scalar list items are supported. Reparse each item to map it exactly.
    for &(_, i) in &entries {
        let text = lines[i].trim();
        let value: Value = serde_yaml::from_str(text).map_err(|_| invalid("ambiguous priority item"))?;
        if value
            .as_sequence()
            .and_then(|s| s.first())
            .and_then(Value::as_str)
            .is_none()
        {
            return Err(invalid("ambiguous priority item"));
        }
    }
    let first = entries[0].0;
    let selected = entries[index].0;
    let selected_end = if index + 1 < entries.len() {
        entries[index + 1].0
    } else {
        end.unwrap_or(pending)
    };
    if selected_end <= selected {
        return Err(invalid("ambiguous list boundaries"));
    }
    Ok(lines[..first].concat()
        + &lines[selected..selected_end].concat()
        + &lines[first..selected].concat()
        + &lines[selected_end..].concat())
}

pub fn promote(path: &Path, category: Category, alias: &str, entry_id: &str) -> Result<(), PriorityError> {
    let content = fs::read_to_string(path)?;
    let before = parse(&content)?;
    let aliases = match category {
        Category::Agents => &before.agents,
        Category::Profiles => &before.profiles,
    };
    let selected = aliases
        .iter()
        .find(|a| a.name == alias)
        .ok_or_else(|| invalid("alias not found"))?;
    let index = selected
        .priority
        .iter()
        .position(|e| e.id == entry_id)
        .ok_or_else(|| invalid("entry not found"))?;
    if index == 0 {
        return Ok(());
    }
    if selected
        .priority
        .iter()
        .map(|e| &e.id)
        .collect::<HashSet<_>>()
        .len()
        != selected.priority.len()
    {
        return Err(invalid("duplicate priority entries"));
    }
    let updated = edited(&content, category, alias, index, selected.priority.len())?;
    let mut expected = before.clone();
    let aliases = match category {
        Category::Agents => &mut expected.agents,
        Category::Profiles => &mut expected.profiles,
    };
    let priority = &mut aliases
        .iter_mut()
        .find(|a| a.name == alias)
        .ok_or_else(|| invalid("alias not found"))?
        .priority;
    let entry = priority.remove(index);
    priority.insert(0, entry);
    if parse(&updated)? != expected {
        return Err(invalid("edit validation failed"));
    }
    atomic_replace(path, &content, &updated)
}

fn atomic_replace(path: &Path, original: &str, updated: &str) -> Result<(), PriorityError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .ok_or_else(|| invalid("missing parent directory"))?;
    let mut temp = None;
    for _ in 0..100 {
        let candidate = parent.join(
            [
                ".priority-",
                &std::process::id().to_string(),
                "-",
                &NEXT.fetch_add(1, Ordering::Relaxed).to_string(),
                ".tmp",
            ]
            .concat(),
        );
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                temp = Some((candidate, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let (temp_path, mut file) = temp.ok_or_else(|| invalid("unable to create temporary file"))?;
    let result = (|| -> Result<(), PriorityError> {
        file.set_permissions(fs::metadata(path)?.permissions())?;
        file.write_all(updated.as_bytes())?;
        file.sync_all()?;
        if fs::read_to_string(path)? != original {
            return Err(invalid("priority file changed during edit"));
        }
        fs::rename(&temp_path, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "models:\n  - id: one\n    model: vendor/one\n  - id: two\n    model: vendor/two\nprofiles:\n  first:\n    priority:\n      - one\n      # belongs to two\n      - two\n  second:\n    priority:\n      - two\n      - one\nagents:\n  alpha:\n    template: alpha.md\n    priority:\n      - one\n      - two\n  beta:\n    template: beta.md\n    priority:\n      - two\n      - one\nunrelated: retained\n";

    fn fixture() -> (PathBuf, PathBuf) {
        static NEXT_TEST: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "lexomis-priority-test-{}-{}",
            std::process::id(),
            NEXT_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("priority.yaml");
        fs::write(&path, SOURCE).unwrap();
        (dir, path)
    }

    #[test]
    fn strict_reads_and_aliases() {
        let (dir, path) = fixture();
        let data = read_priority(&path).unwrap();
        assert_eq!(data.agents.len(), 2);
        assert_eq!(data.profiles.len(), 2);
        assert_eq!(data.profiles[0].priority[0].model.as_deref(), Some("vendor/one"));
        fs::write(&path, "profiles: []\n").unwrap();
        assert!(read_priority(&path).is_err());
        fs::remove_file(&path).unwrap();
        assert!(read_priority(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn promote_only_selected_alias_and_attached_comment() {
        let (dir, path) = fixture();
        promote(&path, Category::Profiles, "first", "two").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            SOURCE.replace(
                "      - one\n      # belongs to two\n      - two",
                "      # belongs to two\n      - two\n      - one"
            )
        );
        promote(&path, Category::Agents, "beta", "one").unwrap();
        let data = read_priority(&path).unwrap();
        assert_eq!(data.agents[1].priority[0].id, "one");
        assert_eq!(data.agents[0].priority[0].id, "one");
        assert_eq!(data.profiles[1].priority[0].id, "two");
        let unchanged = fs::read_to_string(&path).unwrap();
        promote(&path, Category::Agents, "beta", "one").unwrap();
        assert!(promote(&path, Category::Agents, "missing", "one").is_err());
        assert!(promote(&path, Category::Agents, "beta", "missing").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), unchanged);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ambiguous_edit_is_rejected_without_writing() {
        let (dir, path) = fixture();
        let content = SOURCE.replace(
            "      - one\n      # belongs to two\n      - two",
            "      - one\n      - two\n      - invalid",
        );
        fs::write(&path, &content).unwrap();
        assert!(promote(&path, Category::Profiles, "first", "two").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn malformed_after_edit_is_not_written() {
        let (dir, path) = fixture();
        let content = "models:\n  - id: one\n    model: v/one\n  - id: two\n    model: v/two\nprofiles:\n  p:\n    priority:\n      - one\n      - two";
        fs::write(&path, content).unwrap();
        assert!(promote(&path, Category::Profiles, "p", "two").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        fs::remove_dir_all(dir).unwrap();
    }
}
