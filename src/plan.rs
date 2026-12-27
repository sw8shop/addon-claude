//! The models and efforts that the window offers for Claude agents, and what stops a draft's setup
//! agent before it starts.

use crate::signed_in;
use anyhow::{Result, bail};
use sw8_contract::agent::{Check, Choice, Model};

const SIGN_IN: &str = "Claude is not signed in on this computer. Sign in, then try again.";
/// The models of Claude's own `/model` menu, in its order, each with the one before it that agents still use.
const MODELS: [(&str, &str); 6] = [
    ("claude-opus-5-6", "Opus 5.6"),
    ("claude-opus-5-5", "Opus 5.5"),
    ("claude-fable-5-2", "Fable 5.2"),
    ("claude-sonnet-5-6", "Sonnet 5.6"),
    ("claude-sonnet-5-5", "Sonnet 5.5"),
    ("claude-haiku-5-5", "Haiku 5.5"),
];
/// Each of the models takes each of them, and so does Claude's default model.
const EFFORTS: [(&str, &str); 5] =
    [("low", "Low"), ("medium", "Medium"), ("high", "High"), ("xhigh", "Extra high"), ("max", "Max")];

pub fn check() -> Check {
    let problem = match signed_in() {
        Ok(Some(false)) => Some(SIGN_IN.to_string()),
        Ok(_) => None,
        Err(e) => Some(format!("{e:#}")),
    };
    let (models, efforts) = models();
    Check { setup: problem.is_some(), problem, models, efforts }
}

/// What the user can choose for a new agent, and later in its chat.
pub fn models() -> (Vec<Model>, Vec<Choice>) {
    let choice = |(id, name): &(&str, &str)| Choice { id: id.to_string(), name: name.to_string() };
    let efforts: Vec<Choice> = EFFORTS.iter().map(choice).collect();
    let models = MODELS
        .iter()
        .map(|(id, name)| Model { id: id.to_string(), name: name.to_string(), efforts: efforts.clone() })
        .collect();
    (models, efforts)
}

/// Claude itself only warns about an unknown effort and then uses its default.
pub fn effort(id: &str) -> Result<()> {
    if !EFFORTS.iter().any(|(known, _)| *known == id) {
        bail!("Claude Code in sw8shop has no effort \"{id}\". Choose another one.");
    }
    Ok(())
}
