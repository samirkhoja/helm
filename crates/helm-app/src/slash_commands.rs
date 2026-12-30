//! The slash commands each agent offers, remembered from its last sessions.
//!
//! An agent lists its commands once it runs, and it starts with the first
//! message. Until then a thread offers what the agent offered before. Some of
//! that depends on the folder (a project can have commands of its own), so
//! it's kept by folder.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use helm_core::SlashCommand;
use serde::{Deserialize, Serialize};

/// The most folders remembered for an agent: the last ones it ran in.
const MOST_FOLDERS: usize = 10;
/// How much of a description is kept. The menu shows a line of it, and some
/// are pages long.
const LONGEST_DESCRIPTION: usize = 200;

/// What each agent offered, by its id: the folder it last ran in first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct KnownCommands(HashMap<String, Vec<Offered>>);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Offered {
    folder: PathBuf,
    commands: Vec<SlashCommand>,
}

impl KnownCommands {
    /// Keeps `commands`, all that `harness` offers in `folder` now. True when
    /// that's news.
    pub fn remember(&mut self, harness: &str, folder: &Path, commands: &[SlashCommand]) -> bool {
        // It's saved as text.
        if folder.to_str().is_none() {
            return false;
        }
        let offered = Offered {
            folder: folder.to_path_buf(),
            commands: commands.iter().map(shortened).collect(),
        };
        let known = self.0.entry(harness.to_string()).or_default();
        if known.first() == Some(&offered) {
            return false;
        }
        known.retain(|other| other.folder != folder);
        known.insert(0, offered);
        known.truncate(MOST_FOLDERS);
        true
    }

    /// What `harness` last offered in `folder`, if it ran there.
    pub fn in_folder(&self, harness: &str, folder: &Path) -> Option<&[SlashCommand]> {
        let known = self.0.get(harness)?;
        known
            .iter()
            .find(|offered| offered.folder == folder)
            .map(|offered| offered.commands.as_slice())
    }

    /// What `harness` likely offers in a folder it hasn't run in: what it
    /// offered in both of the last two, since a command it had in only one
    /// may be that project's own.
    pub fn anywhere(&self, harness: &str) -> Cow<'_, [SlashCommand]> {
        match self.0.get(harness).map(Vec::as_slice) {
            None | Some([]) => Cow::Borrowed(&[]),
            Some([only]) => Cow::Borrowed(&only.commands),
            Some([last, before, ..]) => {
                let before: HashSet<&str> = before
                    .commands
                    .iter()
                    .map(|command| command.name.as_str())
                    .collect();
                last.commands
                    .iter()
                    .filter(|command| before.contains(command.name.as_str()))
                    .cloned()
                    .collect()
            }
        }
    }
}

fn shortened(command: &SlashCommand) -> SlashCommand {
    let description = &command.description;
    let end = description
        .char_indices()
        .nth(LONGEST_DESCRIPTION)
        .map_or(description.len(), |(end, _)| end);
    SlashCommand {
        name: command.name.clone(),
        description: description[..end].to_string(),
        input_hint: command.input_hint.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(names: &[&str]) -> Vec<SlashCommand> {
        names
            .iter()
            .map(|name| SlashCommand {
                name: name.to_string(),
                description: format!("Does {name}"),
                input_hint: None,
            })
            .collect()
    }

    fn names(commands: &[SlashCommand]) -> Vec<&str> {
        commands.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn each_folder_keeps_its_own() {
        let (site, app) = (Path::new("/work/site"), Path::new("/work/app"));
        let mut known = KnownCommands::default();
        assert!(known.anywhere("claude").is_empty());
        assert!(known.remember("claude", site, &commands(&["review", "deploy"])));
        assert!(!known.remember("claude", site, &commands(&["review", "deploy"])));
        // All there is to go by.
        assert_eq!(names(&known.anywhere("claude")), ["review", "deploy"]);
        assert_eq!(known.in_folder("claude", app), None);

        assert!(known.remember("claude", app, &commands(&["init", "review", "seed"])));
        assert_eq!(
            names(known.in_folder("claude", site).unwrap()),
            ["review", "deploy"]
        );
        assert_eq!(names(&known.anywhere("claude")), ["review"]);
        assert!(known.anywhere("codex").is_empty(), "each agent has its own");

        // One that has none anymore says so.
        assert!(known.remember("claude", app, &[]));
        assert_eq!(known.in_folder("claude", app), Some(&[][..]));
    }

    #[test]
    fn it_comes_back_and_stays_small() {
        let mut known = KnownCommands::default();
        for n in 0..30 {
            let folder = PathBuf::from(format!("/work/{n}"));
            known.remember("claude", &folder, &commands(&["review"]));
        }
        assert_eq!(known.0["claude"].len(), MOST_FOLDERS);
        assert!(known.in_folder("claude", Path::new("/work/29")).is_some());
        assert!(known.in_folder("claude", Path::new("/work/0")).is_none());

        let long = SlashCommand {
            name: "docs".into(),
            description: "é".repeat(3_000),
            input_hint: Some("topic".into()),
        };
        known.remember("claude", Path::new("/work/29"), &[long]);
        let kept = &known.in_folder("claude", Path::new("/work/29")).unwrap()[0];
        assert_eq!(kept.description.chars().count(), LONGEST_DESCRIPTION);
        assert_eq!(kept.input_hint.as_deref(), Some("topic"));

        let json = serde_json::to_string(&known).unwrap();
        assert_eq!(serde_json::from_str::<KnownCommands>(&json).unwrap(), known);
    }
}
