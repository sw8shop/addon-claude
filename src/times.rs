//! What Claude's transcript does not say: how long the work took without the wait for the user's answers, as
//! this addon measured it, and who asked for a compaction with what instructions. One line each, beside the transcript.

use crate::disk;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::Path};
use sw8_contract::chat::Item;

#[derive(Serialize, Deserialize)]
pub struct Time {
    /// Of the tool, or of the turn's own item.
    pub id: String,
    /// Seconds.
    pub took: u64,
    pub turn: Option<Turn>,
    /// Of a compaction: what its line says after the numbers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Turn {
    /// The last item of the turn in the transcript.
    pub after: String,
    pub state: String,
    pub thought: Option<u64>,
    /// Unix seconds.
    pub at: u64,
}

impl Time {
    /// The item at the end of the turn.
    pub fn item(self) -> Option<Item> {
        let turn = self.turn?;
        Some(Item {
            id: self.id,
            kind: "turn".into(),
            state: Some(turn.state),
            took: Some(self.took),
            thought: turn.thought,
            at: turn.at,
            ..Item::default()
        })
    }
}

pub fn write(file: &Path, time: &Time) -> Result<()> {
    let mut text = disk::text(file)?.unwrap_or_default();
    text += &serde_json::to_string(time)?;
    text.push('\n');
    Ok(disk::write(file, text.as_bytes())?)
}

/// Puts the times of the file into the items of the transcript.
pub fn add(items: Vec<Item>, file: &Path) -> Vec<Item> {
    let (mut tools, mut turns, mut notes) = (HashMap::new(), HashMap::<_, Vec<_>>::new(), HashMap::new());
    for line in disk::text(file).ok().flatten().unwrap_or_default().lines() {
        let Ok(time) = serde_json::from_str::<Time>(line) else { continue };
        if let Some(after) = time.turn.as_ref().map(|turn| turn.after.clone()) {
            turns.entry(after).or_default().extend(time.item());
        } else if let Some(note) = time.note {
            notes.insert(time.id, note);
        } else {
            tools.insert(time.id, time.took);
        }
    }
    let mut all = Vec::with_capacity(items.len() + turns.len());
    for mut item in items {
        item.took = tools.get(&item.id).copied();
        if let Some(note) = notes.get(&item.id) {
            item.text.push_str(note);
        }
        let after = turns.remove(&item.id).unwrap_or_default();
        all.push(item);
        all.extend(after);
    }
    all
}
