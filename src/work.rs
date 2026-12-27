//! What the agent of a chat does now, and how long its work took. The status of the chat follows from it.

use crate::{
    chat::emit,
    items::millis,
    times::{self, Time, Turn},
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};
use sw8_contract::chat::{ChatOut, Item, Status, Withdrawn};
use uuid::Uuid;

/// Shared by the threads that read Claude's lines, sw8shop's lines and the user's answers.
pub type State = Arc<Mutex<Doing>>;

#[derive(Default)]
pub struct Doing {
    /// What the chat said last.
    pub said: String,
    /// Claude runs a turn, or owes one: it reports the work of a subagent by itself.
    pub turn: bool,
    /// The model thinks in that turn.
    pub thinking: bool,
    /// Claude's requests that wait for the user.
    pub questions: usize,
    /// The subagents that work in the background, by their task. In this mode Claude ends the turn that
    /// started one at once, and the subagent works on.
    pub agents: HashSet<String>,
    /// A shell works in the background. It is no work of the agent, but a restart would end it.
    pub shells: bool,
    /// What the chat said last of that, and when its state began.
    background: bool,
    since: u64,
    /// The messages that Claude did not take yet, by their id. No "idle" comes while one waits, so the end
    /// of the turn before it does not look like the end of the work.
    pub unread: HashMap<String, Unread>,
    /// How many messages sw8shop sent.
    pub sent: usize,
    /// "Send now" interrupted the turn, until its result.
    pub keeping: bool,
    /// The compaction that sw8shop asked for, until Claude's result.
    pub compaction: Option<Compaction>,
    /// Of the work that runs, from the message until Claude waits for the next one.
    pub clock: Option<Clock>,
    /// The tools that run, with their start in Unix milliseconds. `None`: it is not known when the tool
    /// started, because the user has its question or another tool ran before it.
    pub tools: HashMap<String, Option<u64>>,
    /// The last item that Claude's transcript has too.
    last: String,
    /// The file of the times of this conversation.
    pub times: PathBuf,
}

/// All in Unix milliseconds, because the window counts on from the wall clock.
pub struct Clock {
    start: u64,
    /// How long Claude waited for the user, before the question that is open now.
    waited: u64,
    question: Option<u64>,
    pub thought: u64,
    pub stopped: bool,
    end: Option<u64>,
}

pub struct Compaction {
    /// Of the message that asked Claude for it.
    pub id: String,
    /// What the line of the compaction says after the numbers: who asked, and with what instructions.
    pub note: String,
    /// The tokens before and after, once Claude did it.
    pub done: Option<(Option<u64>, Option<u64>)>,
}

pub struct Unread {
    pub message: Withdrawn,
    /// Claude starts a turn for it. Before that a Stop withdraws it.
    pub started: bool,
    /// Its place among the messages of this chat.
    pub place: usize,
}

impl Doing {
    pub fn new(times: PathBuf) -> Doing {
        Doing { times, ..Doing::default() }
    }

    /// Says the status once per change.
    pub fn tell(&mut self) {
        let new = if self.questions > 0 {
            "waiting"
        } else if self.turn && self.thinking {
            "thinking"
        } else if self.turn || !self.agents.is_empty() || !self.unread.is_empty() {
            "working"
        } else {
            "idle"
        };
        let background = new == "idle" && self.shells;
        let at = millis();
        if self.said == new {
            if self.background != background {
                self.background = background;
                emit(&ChatOut::Status(Status {
                    state: new.into(),
                    since: self.since,
                    turn: self.turn_since(),
                    background,
                }));
            }
            return;
        }
        self.said = new.into();
        (self.background, self.since) = (background, at / 1000);
        if new != "idle" {
            self.finish();
            let clock = self.clock.get_or_insert(Clock {
                start: at,
                waited: 0,
                question: None,
                thought: 0,
                stopped: false,
                end: None,
            });
            clock.waited += clock.question.take().map_or(0, |since| at.saturating_sub(since));
            clock.question = (new == "waiting").then_some(at);
        }
        let turn = self.turn_since();
        emit(&ChatOut::Status(Status { state: new.into(), since: at / 1000, turn, background }));
        if new == "idle"
            && let Some(clock) = &mut self.clock
        {
            clock.waited += clock.question.take().map_or(0, |since| at.saturating_sub(since));
            clock.end = Some(at);
            // After a stop Claude still says what became of the tools.
            if !clock.stopped {
                self.finish();
            }
        }
    }

    fn turn_since(&self) -> Option<u64> {
        self.clock.as_ref().filter(|_| self.said != "idle").map(|c| (c.start + c.waited) / 1000)
    }

    /// Says how long the work took, if it ended.
    pub fn finish(&mut self) {
        let Some(clock) = self.clock.take_if(|clock| clock.end.is_some()) else { return };
        self.tools.clear();
        let end = clock.end.unwrap_or_default();
        if self.last.is_empty() {
            return;
        }
        let turn = Turn {
            after: self.last.clone(),
            state: if clock.stopped { "stopped" } else { "done" }.into(),
            thought: Some(clock.thought / 1000).filter(|seconds| *seconds > 0),
            at: end / 1000,
        };
        let took = end.saturating_sub(clock.start + clock.waited) / 1000;
        self.record(Time { id: format!("turn/{}", Uuid::new_v4()), took, turn: Some(turn), note: None });
    }

    /// Adds who asked for the compaction and with what to its item, and keeps that for the history.
    pub fn compacted(&mut self, item: &mut Item) {
        let Some(compaction) = &self.compaction else { return };
        if !compaction.note.is_empty() {
            item.text.push_str(&compaction.note);
            let note = Some(compaction.note.clone());
            let time = Time { id: item.id.clone(), took: 0, turn: None, note };
            // Without the file only this part of the line is missing after a restart.
            let _ = times::write(&self.times, &time);
        }
    }

    fn record(&self, time: Time) {
        // Without the file the time is only missing after a restart.
        let _ = times::write(&self.times, &time);
        if let Some(item) = time.item() {
            emit(&ChatOut::Item(item));
        }
    }

    /// An item that Claude's transcript has too. Gives a tool that ended its time.
    pub fn saw(&mut self, item: &mut Item) {
        if item.kind != "tool" {
            // The checklist keeps its first place.
            if item.kind != "plan" {
                self.last = item.id.clone();
            }
        } else if item.state.as_deref() == Some("running") {
            let start = self.tools.is_empty().then(millis);
            self.tools.entry(item.id.clone()).or_insert(start);
            self.last = item.id.clone();
        } else if let Some(Some(start)) = self.tools.remove(&item.id) {
            item.took = Some(millis().saturating_sub(start) / 1000).filter(|seconds| *seconds > 0);
            if let Some(took) = item.took {
                self.record(Time { id: item.id.clone(), took, turn: None, note: None });
            }
        }
    }

    /// The question about this tool has its answer, so the tool starts now. `open` others still wait.
    pub fn answered(&mut self, request: &Value, open: usize) {
        self.questions = open;
        if let Some(start) = request["tool_use_id"].as_str().and_then(|id| self.tools.get_mut(id)) {
            *start = Some(millis());
        }
    }
}

pub fn change(state: &State, change: impl FnOnce(&mut Doing)) {
    let mut doing = state.lock().unwrap();
    change(&mut doing);
    doing.tell();
}
