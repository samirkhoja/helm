//! Learning what an agent offers with each of its models.

use async_channel::Receiver;
use helm_core::{ConfigOption, ModelSettings, ThreadEvent, learn_model_settings, model_setting};

use crate::{AgentCommand, AgentHandle, AgentOutput};

/// At most this many models are tried, so an agent that lists hundreds
/// (one per provider and model) doesn't keep Helm waiting.
pub const MAX_LEARNED_MODELS: usize = 40;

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
) -> ModelSettings {
    let mut learned = ModelSettings::new();
    learn_model_settings(&mut learned, offered);
    let Some(setting) = model_setting(offered) else {
        return learned;
    };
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
            value: model,
            shown: None,
        };
        if !handle.send(command) || !answered(outputs, &mut learned).await {
            break;
        }
    }
    learned
}

/// Waits for the agent's answer to choosing a model: its settings, kept
/// under whichever model they're for (an agent that stays on another model
/// doesn't hold things up), or Helm's notice that it refused. False once
/// the agent has stopped.
async fn answered(outputs: &Receiver<AgentOutput>, learned: &mut ModelSettings) -> bool {
    while let Ok(output) = outputs.recv().await {
        let events = match output {
            AgentOutput::Events(events) => events,
            AgentOutput::Failed { .. } | AgentOutput::Exited { .. } => return false,
            _ => continue,
        };
        for event in events {
            match event {
                ThreadEvent::ConfigOptions { options } => {
                    learn_model_settings(learned, &options);
                    return true;
                }
                ThreadEvent::Notice { .. } => return true,
                _ => {}
            }
        }
    }
    false
}
