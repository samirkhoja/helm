//! Learning what an agent offers with each of its models.

use async_channel::Receiver;
use helm_core::{
    ConfigOption, ModelSettings, SlashCommand, ThreadEvent, learn_model_settings, model_setting,
};

use crate::{AgentCommand, AgentHandle, AgentOutput};

/// At most this many models are tried, so an agent that lists hundreds
/// (one per provider and model) doesn't keep Helm waiting.
pub const MAX_LEARNED_MODELS: usize = 40;

/// What a session only for learning found out.
#[derive(Debug, Default)]
pub struct Learned {
    /// The settings the agent offers with each of its models.
    pub models: ModelSettings,
    /// Its slash commands, if it listed them meanwhile. It may still, or
    /// list more: some look for theirs once the session is open.
    pub commands: Option<Vec<SlashCommand>>,
}

/// The slash commands an agent has after `events`, if any of them say.
pub fn offered_commands(events: &[ThreadEvent]) -> Option<&[SlashCommand]> {
    events.iter().rev().find_map(|event| match event {
        ThreadEvent::AvailableCommands { commands } => Some(commands.as_slice()),
        _ => None,
    })
}

/// Learns the settings an agent offers with each of its models, such as
/// their reasoning levels, in the session `handle` drives, which first
/// offered `offered`. It chooses each other model in turn and keeps what the
/// agent answers. Nothing is prompted, and the session is left on the last
/// model: it's only for learning. The first model isn't chosen again, since
/// agents carry values over from the model before (Neon would come back on
/// the level the last model left), and `offered` already says what it has.
/// A model the agent refuses is left out, and it stops early if the agent
/// does.
pub async fn learn_models(
    handle: &AgentHandle,
    outputs: &Receiver<AgentOutput>,
    offered: &[ConfigOption],
) -> Learned {
    let mut learned = Learned::default();
    learn_model_settings(&mut learned.models, offered);
    let Some(setting) = model_setting(offered) else {
        return learned;
    };
    // Agents that list their models the old way have no settings that depend
    // on them, and don't answer with any.
    if setting.id == helm_core::LEGACY_MODEL_OPTION_ID {
        return learned;
    }
    let Some(first) = setting.current_value().map(str::to_string) else {
        return learned;
    };
    let others: Vec<String> = setting
        .choices()
        .iter()
        .map(|choice| choice.value.clone())
        .filter(|model| *model != first)
        .take(MAX_LEARNED_MODELS)
        .collect();
    if others.is_empty() {
        return learned;
    }
    for model in others {
        let command = AgentCommand::SetConfig {
            option_id: setting.id.clone(),
            value: model.clone(),
            shown: None,
        };
        if !handle.send(command) || !answered(outputs, &model, &mut learned).await {
            break;
        }
    }
    learned
}

/// Waits for the agent's answer to choosing `model`: its settings with that
/// model, or Helm's notice that it refused or stayed on another. Settings are
/// kept under whichever model they're for. Those of an earlier one aren't the
/// answer: Codex and Google Antigravity report each change twice. False once
/// the agent has stopped.
async fn answered(outputs: &Receiver<AgentOutput>, model: &str, learned: &mut Learned) -> bool {
    while let Ok(output) = outputs.recv().await {
        let events = match output {
            AgentOutput::Events(events) => events,
            AgentOutput::Failed { .. } | AgentOutput::Exited { .. } => return false,
            _ => continue,
        };
        if let Some(commands) = offered_commands(&events) {
            learned.commands = Some(commands.to_vec());
        }
        let mut answer = false;
        for event in events {
            match event {
                ThreadEvent::ConfigOptions { options } => {
                    learn_model_settings(&mut learned.models, &options);
                    let on = model_setting(&options).and_then(ConfigOption::current_value);
                    answer |= on == Some(model);
                }
                ThreadEvent::Notice { .. } => answer = true,
                _ => {}
            }
        }
        if answer {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use helm_core::{ConfigCategory, ConfigChoice, ConfigKind, NoticeSeverity};

    use super::*;

    /// What an agent offers on a model: the model setting, and its levels.
    fn on(model: &str) -> Vec<ConfigOption> {
        let select = |id: &str, category, current: &str, values: &[&str]| ConfigOption {
            id: id.into(),
            name: id.into(),
            description: None,
            category: Some(category),
            kind: ConfigKind::Select {
                current: current.into(),
                choices: values
                    .iter()
                    .map(|value| ConfigChoice {
                        value: value.to_string(),
                        name: value.to_string(),
                        description: None,
                        group: None,
                    })
                    .collect(),
            },
        };
        let level = format!("{model}-level");
        vec![
            select(
                "model",
                ConfigCategory::Model,
                model,
                &["a", "b", "c", "d", "e"],
            ),
            select("effort", ConfigCategory::ThoughtLevel, &level, &[&level]),
        ]
    }

    #[test]
    fn learns_every_model_of_an_agent_that_reports_each_change_twice() {
        for times in [1, 2, 3] {
            let (handle, commands) = AgentHandle::channel(0);
            let (say, outputs) = async_channel::unbounded();
            let agent = std::thread::spawn(move || {
                while let Ok(AgentCommand::SetConfig { value, .. }) = commands.recv_blocking() {
                    let options = |model: &str| ThreadEvent::ConfigOptions { options: on(model) };
                    // It won't go on this one, as Helm then notes.
                    if value == "d" {
                        let note = ThreadEvent::Notice {
                            severity: NoticeSeverity::Warning,
                            text: "Model: the agent set c instead of d.".into(),
                        };
                        let _ = say.send_blocking(AgentOutput::Events(vec![options("c"), note]));
                        continue;
                    }
                    for _ in 0..times {
                        let _ = say.send_blocking(AgentOutput::Events(vec![options(&value)]));
                    }
                }
            });
            let learned = futures::executor::block_on(learn_models(&handle, &outputs, &on("a")));
            for model in ["a", "b", "c", "e"] {
                let settings = &learned.models[model];
                let level = helm_core::reasoning_setting(settings).unwrap();
                assert_eq!(
                    level.current_value(),
                    Some(format!("{model}-level").as_str()),
                    "{times}"
                );
            }
            assert!(!learned.models.contains_key("d"));
            handle.shutdown();
            drop(handle);
            agent.join().unwrap();
        }
    }
}
