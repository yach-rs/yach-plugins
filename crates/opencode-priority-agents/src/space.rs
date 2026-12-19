//! Priority Agents presentation and choice mapping.

use std::path::Path;

use crate::priority::{Alias, Category, Priority, read_priority};
use crate::wire::{Claim, Command, Layer, Node, Opt, Tone};

const COMMAND: &str = "agent-priority.change";

pub fn command() -> Command {
    Command {
        id: COMMAND.into(),
        label: "Change Agents Priority".into(),
        slash: "/change-agents-priority".into(),
        choice: Some(Layer {
            title: "Agent Switcher".into(),
            options: Vec::new(),
        }),
    }
}

pub fn claim() -> Claim {
    Claim {
        command: COMMAND.into(),
        harness_command: "change-agents-priority".into(),
    }
}

fn group(title: &str, aliases: &[Alias]) -> Node {
    let mut children: Vec<_> = aliases
        .iter()
        .filter_map(|alias| {
            let current = alias.priority.first()?;
            // Yach fills the placeholder with the allowance state; the variant suffix is not part of the model's identity.
            let detail = match current
                .model
                .as_deref()
                .map(|model| model.split('#').next().unwrap_or(model))
            {
                Some(model) => [current.id.as_str(), " {{allowance ", model, "}}"].concat(),
                None => current.id.clone(),
            };
            Some(Node::Row {
                label: alias.name.clone(),
                detail: Some(detail),
            })
        })
        .collect();
    if children.is_empty() {
        children.push(Node::Text {
            text: "None".into(),
            tone: Tone::Muted,
        });
    }
    Node::Section {
        title: title.into(),
        collapsible: false,
        collapsed: false,
        children,
    }
}

fn alias_option(category: &str, detail: &str, alias: &Alias) -> Opt {
    let options = alias
        .priority
        .iter()
        .enumerate()
        .map(|(index, entry)| Opt {
            id: entry.id.clone(),
            label: entry.id.clone(),
            detail: entry.model.clone(),
            marked: index == 0,
            next: None,
        })
        .collect();
    Opt {
        id: [category, "/", alias.name.as_str()].concat(),
        label: alias.name.clone(),
        detail: Some(detail.into()),
        marked: false,
        next: Some(Layer {
            title: [alias.name.as_str(), " Priority"].concat(),
            options,
        }),
    }
}

fn choices(priority: &Priority) -> Vec<Opt> {
    priority
        .profiles
        .iter()
        .filter(|a| !a.priority.is_empty())
        .map(|a| alias_option("profiles", "Profile", a))
        .chain(
            priority
                .agents
                .iter()
                .filter(|a| !a.priority.is_empty())
                .map(|a| alias_option("agents", "Priority agent", a)),
        )
        .collect()
}

pub fn contribution(path: &Path) -> (Option<Vec<Node>>, Vec<Command>, Vec<Claim>) {
    let mut command = command();
    let children = match read_priority(path) {
        Ok(priority) => {
            if let Some(layer) = &mut command.choice {
                layer.options = choices(&priority);
            }
            vec![group("Agents", &priority.agents), group("Profiles", &priority.profiles)]
        }
        Err(error) => vec![Node::Text {
            text: error.to_string(),
            tone: Tone::Error,
        }],
    };
    let root = Node::Section {
        title: "Agent Switcher".into(),
        collapsible: true,
        collapsed: false,
        children,
    };
    (Some(vec![root]), vec![command], vec![claim()])
}

pub fn resolve_choice(path: &[String]) -> Option<(Category, String, String)> {
    let [alias_path, entry] = path else {
        return None;
    };
    let (category, alias) = alias_path.split_once('/')?;
    if alias.trim().is_empty() || entry.trim().is_empty() {
        return None;
    }
    let category = match category {
        "agents" => Category::Agents,
        "profiles" => Category::Profiles,
        _ => return None,
    };
    Some((category, alias.to_owned(), entry.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    const SOURCE: &str = "models:\n  - id: one\n    model: vendor/one\n  - id: two\n    model: vendor/two\nagents:\n  alpha:\n    template: a\n    priority: [one, two]\n  beta:\n    template: b\n    priority: [two, one]\n  inherited:\n    template: c\n    profile: first\nprofiles:\n  first:\n    priority: [one, two]\n  second:\n    priority: [two, one]\n";

    fn fixture() -> std::path::PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "lexomis-space-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn aliases_and_choices_preserve_identity_and_order() {
        let dir = fixture();
        let path = dir.join("priority.yaml");
        fs::write(&path, SOURCE).unwrap();
        let (space, commands, claims) = contribution(&path);
        let Node::Section {
            title,
            collapsible,
            children,
            ..
        } = &space.unwrap()[0]
        else {
            panic!()
        };
        assert_eq!(title, "Agent Switcher");
        assert!(*collapsible);
        for group in children {
            let Node::Section { children, .. } = group else {
                panic!()
            };
            assert_eq!(children.len(), 2);
            assert!(
                matches!(&children[0], Node::Row { detail: Some(detail), .. } if detail == "one {{allowance vendor/one}}")
            );
        }
        assert_eq!(claims[0].harness_command, "change-agents-priority");
        let options = &commands[0].choice.as_ref().unwrap().options;
        assert_eq!(options.len(), 4);
        assert_eq!(options[0].label, "first");
        for option in options {
            let entries = &option.next.as_ref().unwrap().options;
            assert!(entries[0].marked && !entries[1].marked);
            let (category, alias, entry) = resolve_choice(&[option.id.clone(), entries[1].id.clone()]).unwrap();
            assert_eq!(alias, option.label);
            assert_eq!(entry, entries[1].id);
            assert!(matches!(
                (category, option.id.starts_with("agents/")),
                (Category::Agents, true) | (Category::Profiles, false)
            ));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn errors_empty_groups_and_invalid_paths() {
        let dir = fixture();
        let path = dir.join("priority.yaml");
        for content in [None, Some("profiles: []"), Some("{}")] {
            if let Some(content) = content {
                fs::write(&path, content).unwrap();
            }
            let (space, _, _) = contribution(&path);
            let nodes = space.unwrap();
            let Node::Section { children, .. } = &nodes[0] else {
                panic!()
            };
            if content == Some("{}") {
                assert!(children.iter().all(|node| matches!(node, Node::Section { children, .. } if matches!(&children[0], Node::Text { text, tone: Tone::Muted } if text == "None"))));
            } else {
                assert!(matches!(&children[0], Node::Text { tone: Tone::Error, .. }));
            }
        }
        for path in [
            vec![],
            vec!["agents/a".into()],
            vec!["other/a".into(), "one".into()],
            vec!["agents/".into(), "one".into()],
            vec!["agents/a".into(), "".into()],
            vec!["agents/a".into(), "one".into(), "extra".into()],
        ] {
            assert!(resolve_choice(&path).is_none());
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
