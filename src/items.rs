//! Claude's lines as the items of the chat, live and from its transcript alike.

use crate::files;
use serde_json::Value;
use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use sw8_contract::chat::{Context, Item, Step, UsageWindow};

/// A page of items must stay far below one frame of the client protocol.
const DETAIL: usize = 64 * 1024;

#[derive(Default)]
pub struct Items {
    /// Claude's folder, for the files that it names relative to it.
    root: PathBuf,
    /// The next block of each message: Claude writes each block as a line of its own.
    blocks: HashMap<String, usize>,
    /// The item of each tool call, for its result.
    tools: HashMap<String, Item>,
}

impl Items {
    /// `root`: where Claude started.
    pub fn new(root: &Path) -> Items {
        Items { root: root.into(), ..Items::default() }
    }

    pub fn line(&mut self, line: &Value) -> Vec<Item> {
        if line["isSidechain"] == true || line["isMeta"] == true {
            return vec![];
        }
        let at = line["timestamp"].as_str().and_then(seconds).unwrap_or_else(now);
        match line["type"].as_str() {
            Some("assistant") => self.assistant(line, at),
            Some("user") => self.user(line, at),
            // A message that came during a turn. Live it is a line of the user.
            Some("attachment") if line["attachment"]["type"] == "queued_command" => {
                let sent = &line["attachment"];
                let id = sent["source_uuid"].as_str().filter(|_| sent["commandMode"] == "prompt");
                id.map(|id| said(id, &sent["prompt"], at)).unwrap_or_default()
            }
            Some("system") if line["subtype"] == "compact_boundary" => {
                let id = line["uuid"].as_str().unwrap_or_default();
                let text = match compaction(line) {
                    (Some(before), Some(after)) => {
                        format!("Compacted from {} to {} tokens", short(before), short(after))
                    }
                    _ => "Claude compacted the conversation.".into(),
                };
                vec![notice(id, &text, at)]
            }
            _ => vec![],
        }
    }

    fn assistant(&mut self, line: &Value, at: u64) -> Vec<Item> {
        let message = line["message"]["id"].as_str().unwrap_or_default().to_string();
        let mut items = vec![];
        for block in line["message"]["content"].as_array().into_iter().flatten() {
            let next = self.blocks.entry(message.clone()).or_default();
            let index = *next;
            *next += 1;
            let name = block["name"].as_str().unwrap_or_default();
            match block["type"].as_str() {
                // Claude writes this itself when it starts again after a turn that was stopped.
                Some("text")
                    if line["message"]["model"] == "<synthetic>"
                        && block["text"] == "No response requested." => {}
                Some("text") => {
                    let text = block["text"].as_str().unwrap_or_default().into();
                    items.push(Item {
                        id: format!("{message}/{index}"),
                        kind: "agent".into(),
                        text,
                        at,
                        ..Item::default()
                    });
                }
                Some("tool_use") if name == "TodoWrite" => items.push(checklist(&block["input"], at)),
                Some("tool_use") if name == "SendUserFile" => {
                    let input = &block["input"];
                    let files = input["files"].as_array().into_iter().flatten().filter_map(Value::as_str);
                    items.push(Item {
                        id: block["id"].as_str().unwrap_or_default().into(),
                        kind: "file".into(),
                        text: input["caption"].as_str().unwrap_or_default().into(),
                        paths: files.map(|file| self.root.join(file)).collect(),
                        at,
                        ..Item::default()
                    });
                }
                Some("tool_use") => {
                    let id = block["id"].as_str().unwrap_or_default().to_string();
                    let text = title(name, &block["input"]);
                    let item = Item {
                        id,
                        kind: "tool".into(),
                        text,
                        state: Some("running".into()),
                        at,
                        ..Item::default()
                    };
                    self.tools.insert(item.id.clone(), item.clone());
                    items.push(item);
                }
                _ => {}
            }
        }
        items
    }

    fn user(&mut self, line: &Value, at: u64) -> Vec<Item> {
        let id = line["uuid"].as_str().unwrap_or_default();
        let content = &line["message"]["content"];
        let mut items = vec![];
        for block in content.as_array().into_iter().flatten() {
            if block["type"] != "tool_result" {
                continue;
            }
            let Some(mut tool) = self.tools.remove(block["tool_use_id"].as_str().unwrap_or_default()) else {
                continue;
            };
            tool.state = Some(if block["is_error"] == true { "failed" } else { "done" }.into());
            let output = output(&block["content"]);
            tool.size = (output.len() > DETAIL).then_some(output.len() as u64);
            tool.detail = Some(cut(output));
            items.push(tool);
        }
        // Claude's summary after a compaction is a line of the user too: live "synthetic", in the transcript its own mark.
        if line["isCompactSummary"] != true && line["isSynthetic"] != true {
            items.extend(said(id, content, at));
        }
        items
    }
}

/// A message of the user, as Claude has it.
fn said(id: &str, content: &Value, at: u64) -> Vec<Item> {
    let (text, paths) = files::split(content);
    // Claude also writes its own commands and the reports of its subagents as lines of the user.
    let own = ["<command-name>", "<task-notification>"].iter().any(|start| text.starts_with(start));
    if text.starts_with("[Request interrupted by user") {
        vec![notice(id, "Interrupted.", at)]
    } else if let Some(printed) = text.strip_prefix("<local-command-stdout>") {
        // What a command of Claude itself printed, such as a model change: not a message of the user.
        let printed = printed.trim_end_matches("</local-command-stdout>").trim();
        // The compaction has its own line, with its numbers.
        if printed.is_empty() || printed == "Compacted" { vec![] } else { vec![notice(id, printed, at)] }
    } else if own || (text.is_empty() && paths.is_empty()) {
        vec![]
    } else {
        vec![Item {
            id: id.into(),
            kind: "user".into(),
            text,
            paths,
            state: Some("sent".into()),
            at,
            ..Item::default()
        }]
    }
}

/// All items of a transcript, oldest first.
pub fn all(text: &str, root: &Path) -> Vec<Item> {
    let mut items = Items::new(root);
    let (mut order, mut all) = (vec![], HashMap::new());
    // The order of the file, so what the user took back with a rewind stays in the chat.
    for line in text.lines() {
        // A last line that Claude is still writing does not parse yet.
        let Ok(line) = serde_json::from_str::<Value>(line) else { continue };
        for item in items.line(&line) {
            if !all.contains_key(&item.id) {
                order.push(item.id.clone());
            }
            all.insert(item.id.clone(), item);
        }
    }
    order.iter().filter_map(|id| all.remove(id)).collect()
}

/// The tokens of the context before and after a compaction, from its boundary line, live or of the transcript.
pub fn compaction(line: &Value) -> (Option<u64>, Option<u64>) {
    let of = |live: &str, kept: &str| {
        line["compact_metadata"][live].as_u64().or_else(|| line["compactMetadata"][kept].as_u64())
    };
    (of("pre_tokens", "preTokens"), of("post_tokens", "postTokens"))
}

fn short(tokens: u64) -> String {
    match tokens {
        0..1000 => tokens.to_string(),
        _ => format!("{}k", (tokens + 500) / 1000),
    }
}

/// The tokens that a request and its answer take in the context, by the usage of the API.
pub fn tokens(usage: &Value) -> u64 {
    ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"]
        .iter()
        .filter_map(|key| usage[*key].as_u64())
        .sum()
}

/// What the transcript tells about the context now: from its last answer, or from a compaction after it.
pub fn context(text: &str) -> Option<Context> {
    let mut found: Option<Context> = None;
    for line in text.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()) {
        if line["isSidechain"] == true {
            continue;
        }
        let at = line["timestamp"].as_str().and_then(seconds);
        let model = line["message"]["model"].as_str().filter(|model| *model != "<synthetic>");
        if line["type"] == "assistant"
            && let Some(model) = model
        {
            let tokens = Some(tokens(&line["message"]["usage"]));
            found = Some(Context { tokens, model: Some(model.into()), at });
        } else if line["subtype"] == "compact_boundary" {
            found.get_or_insert_default().tokens = compaction(&line).1;
        }
    }
    found
}

/// The limit windows of the account, from Claude's answer to `get_usage`, under the names of its `/usage`.
pub fn usage(answer: &Value) -> Vec<UsageWindow> {
    let limits = &answer["rate_limits"];
    let window = |name: String, limit: &Value| {
        let used = limit["utilization"].as_f64().map(|used| used.round().clamp(0.0, 100.0) as u8);
        // Claude gives the time in UTC.
        let resets = limit["resets_at"].as_str().and_then(seconds);
        UsageWindow { name, used, resets }
    };
    let known = [
        ("five_hour", "Current session"),
        ("seven_day", "Current week (all models)"),
        ("seven_day_opus", "Current week (Opus)"),
        ("seven_day_sonnet", "Current week (Sonnet)"),
    ];
    let mut windows: Vec<_> = known
        .iter()
        .filter(|(key, _)| limits[key].is_object())
        .map(|(key, name)| window(name.to_string(), &limits[key]))
        .collect();
    for model in limits["model_scoped"].as_array().into_iter().flatten() {
        let name = model["display_name"].as_str().unwrap_or_default();
        windows.push(window(format!("Current week ({name})"), model));
    }
    windows
}

/// At most `count` items: the newest, or those `before` an item, `around` it or `after` it. Gives where they
/// stand among `all`, and where that item stands among them. `None`: there is no such item.
pub fn page(
    all: &[Item],
    before: Option<&str>,
    around: Option<&str>,
    after: Option<&str>,
    count: usize,
) -> Option<(Range<usize>, usize)> {
    let place = |id: &str| all.iter().position(|item| item.id == id);
    let range = if let Some(id) = around {
        let start = place(id)?.saturating_sub(count / 2);
        let end = (start + count).min(all.len());
        let start = end.saturating_sub(count);
        return Some((start..end, place(id)? - start));
    } else if let Some(id) = after {
        let start = place(id)? + 1;
        return Some((start..(start + count).min(all.len()), 0));
    } else {
        let end = before.map_or(Some(all.len()), place)?;
        end.saturating_sub(count)..end
    };
    let last = range.len().saturating_sub(1);
    Some((range, last))
}

/// One line for a tool call, such as "Run cargo test".
pub fn title(tool: &str, input: &Value) -> String {
    let field =
        |key: &str| input[key].as_str().unwrap_or_default().lines().next().unwrap_or_default().to_string();
    match tool {
        "Bash" => format!("Run {}", field("command")),
        "Read" => format!("Read {}", field("file_path")),
        "Write" => format!("Write {}", field("file_path")),
        "Edit" | "MultiEdit" => format!("Edit {}", field("file_path")),
        "Glob" | "Grep" => format!("Search {}", field("pattern")),
        "WebFetch" => format!("Fetch {}", field("url")),
        "WebSearch" => format!("Search the web for {}", field("query")),
        "Task" | "Agent" => format!("Agent: {}", field("description")),
        _ => tool.to_string(),
    }
}

/// Claude's own checklist, as one item that each new version replaces.
fn checklist(input: &Value, at: u64) -> Item {
    let steps = input["todos"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|todo| Step {
            text: todo["content"].as_str().unwrap_or_default().into(),
            state: match todo["status"].as_str() {
                Some("completed") => "done",
                Some("in_progress") => "running",
                _ => "pending",
            }
            .into(),
        })
        .collect();
    Item { id: "plan".into(), kind: "plan".into(), steps, at, ..Item::default() }
}

pub fn notice(id: &str, text: &str, at: u64) -> Item {
    Item { id: id.into(), kind: "notice".into(), text: text.into(), at, ..Item::default() }
}

/// The text of a tool's result.
fn output(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            blocks.iter().filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

pub fn cut(mut text: String) -> String {
    if text.len() > DETAIL {
        let mut end = DETAIL;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

pub fn now() -> u64 {
    millis() / 1000
}

pub fn millis() -> u64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(time.as_millis()).unwrap_or_default()
}

/// The Unix seconds of a time such as "2026-12-18T21:12:07.310Z", as Claude writes them.
pub fn seconds(time: &str) -> Option<u64> {
    let number = |range: std::ops::Range<usize>| time.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    // The days since 1970 of a date of the Gregorian calendar.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let of_era_days = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    let days = era * 146_097 + of_era_days - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_times_become_unix_seconds() {
        assert_eq!(seconds("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(seconds("2026-12-18T21:12:07.310Z"), Some(1_797_628_327));
        assert_eq!(seconds("2024-02-29T12:00:00Z"), Some(1_709_208_000));
    }

    #[test]
    fn a_tool_call_and_its_result_are_one_item() {
        let mut items = Items::default();
        let call = json!({ "type": "assistant", "message": { "id": "m", "content": [
            { "type": "tool_use", "id": "t", "name": "Bash", "input": { "command": "touch a\nmore" } }
        ] } });
        let result = json!({ "type": "user", "uuid": "u", "message": { "content": [
            { "type": "tool_result", "tool_use_id": "t", "content": "Not now.", "is_error": true }
        ] } });
        let first = items.line(&call);
        assert_eq!((first[0].id.as_str(), first[0].text.as_str()), ("t", "Run touch a"));
        let second = items.line(&result);
        assert_eq!(second.len(), 1);
        assert_eq!(
            (second[0].state.as_deref(), second[0].detail.as_deref()),
            (Some("failed"), Some("Not now."))
        );

        // A file that Claude sends is an item of its own, with the place of the file.
        let mut items = Items::new(Path::new("/shop"));
        let input = json!({ "files": ["out/a.png", "/tmp/b.md"], "caption": "Both." });
        let sent = items.line(&json!({ "type": "assistant", "message": { "id": "m", "content": [
            { "type": "tool_use", "id": "f", "name": "SendUserFile", "input": input }
        ] } }));
        assert_eq!((sent[0].kind.as_str(), sent[0].text.as_str()), ("file", "Both."));
        assert_eq!(sent[0].paths, [PathBuf::from("/shop/out/a.png"), PathBuf::from("/tmp/b.md")]);
    }

    #[test]
    fn claude_usage_becomes_windows() {
        let limit = json!({ "utilization": 33.6, "resets_at": "2026-12-18T21:12:07.000+00:00" });
        let unknown = json!({ "utilization": null, "resets_at": null });
        let answer =
            json!({ "rate_limits": { "five_hour": limit, "seven_day": unknown, "seven_day_opus": null } });
        let said: Vec<_> = usage(&answer).into_iter().map(|one| (one.name, one.used, one.resets)).collect();
        let expected = [
            ("Current session".to_string(), Some(34), Some(1_797_628_327)),
            ("Current week (all models)".to_string(), None, None),
        ];
        assert_eq!(said, expected);
        assert!(usage(&json!({ "rate_limits": null })).is_empty());
    }

    #[test]
    fn a_page_stands_before_around_or_after_an_item() {
        let all: Vec<_> = ["a", "b", "c", "d", "e"].iter().map(|id| notice(id, "", 0)).collect();
        assert_eq!(page(&all, None, None, None, 2), Some((3..5, 1)));
        assert_eq!(page(&all, Some("c"), None, None, 9), Some((0..2, 1)));
        assert_eq!(page(&all, None, Some("c"), None, 3), Some((1..4, 1)));
        assert_eq!(page(&all, None, Some("e"), None, 3), Some((2..5, 2)));
        assert_eq!(page(&all, None, None, Some("c"), 9), Some((3..5, 0)));
        assert_eq!(page(&all, None, Some("x"), None, 3), None);
    }

    /// Claude 2.1.355 stores a message that comes during a turn like this.
    #[test]
    fn a_message_during_a_turn_stays_in_the_history() {
        let line = |mode: &str| {
            json!({ "type": "attachment", "uuid": "other", "attachment": { "type": "queued_command",
                "commandMode": mode, "source_uuid": "u", "prompt": files::content("now", &["/a.txt".into()]) } })
            .to_string()
        };
        let all = all(&[line("prompt"), line("task-notification")].join("\n"), Path::new("/"));
        assert_eq!(all.len(), 1);
        assert_eq!((&*all[0].id, &*all[0].text), ("u", "now"));
        assert_eq!(all[0].paths, [PathBuf::from("/a.txt")]);
    }
}
