//! Claude's requests as questions for the user, and the user's answers as Claude's decisions.

use crate::items::title;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use sw8_contract::agent::Answer;

/// What `answer` leaves for the chat that waits for it.
#[derive(Serialize, Deserialize)]
pub struct Answered {
    pub answers: BTreeMap<String, Answer>,
}

/// The question that Claude's request asks the user, with Claude's own options.
pub fn question(request: &Value) -> Value {
    let input = &request["input"];
    let option = |id: &str, label: &str| json!({ "id": id, "label": label, "description": "" });
    match request["tool_name"].as_str().unwrap_or_default() {
        "AskUserQuestion" => {
            let questions = input["questions"].as_array().cloned().unwrap_or_default();
            let parts: Vec<Value> = questions
                .iter()
                .enumerate()
                .map(|(i, asked)| {
                    let options: Vec<Value> = asked["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|o| json!({ "id": o["label"], "label": o["label"], "description": o["description"].as_str().unwrap_or_default() }))
                        .collect();
                    json!({ "id": i.to_string(), "text": asked["question"], "other": true, "options": options })
                })
                .collect();
            let header = questions.first().and_then(|q| q["header"].as_str()).unwrap_or("Claude asks");
            json!({ "header": header, "text": "", "parts": parts })
        }
        "ExitPlanMode" => {
            let options = [option("allow", "Yes, start"), option("deny", "No, keep planning")];
            let part =
                json!({ "id": "0", "text": "Start with this plan?", "other": true, "options": options });
            json!({ "header": "Claude's plan", "text": input["plan"], "parts": [part] })
        }
        tool => {
            let mut options = vec![option("allow", "Allow")];
            if request["permission_suggestions"].as_array().is_some_and(|all| !all.is_empty()) {
                options.push(option("always", "Always allow"));
            }
            options.push(option("deny", "Deny"));
            let why = "A text answer denies it and tells Claude why.";
            let part = json!({ "id": "0", "text": why, "other": true, "options": options });
            let name = request["display_name"].as_str().unwrap_or(tool);
            json!({ "header": format!("Claude asks to use {name}"), "text": asks(tool, input), "parts": [part] })
        }
    }
}

/// Claude's answer to its own request, from the user's answer.
pub fn decide(request: &Value, answers: &BTreeMap<String, Answer>) -> Value {
    let input = &request["input"];
    if request["tool_name"] == "AskUserQuestion" {
        let mut all = Map::new();
        for (i, asked) in input["questions"].as_array().into_iter().flatten().enumerate() {
            let answer = match answers.get(&i.to_string()) {
                Some(Answer::Option(answer) | Answer::Text(answer)) => answer.as_str(),
                None => "",
            };
            all.insert(asked["question"].as_str().unwrap_or_default().into(), answer.into());
        }
        let mut input = input.clone();
        input["answers"] = Value::Object(all);
        return json!({ "behavior": "allow", "updatedInput": input });
    }
    let deny = |why: &str| json!({ "behavior": "deny", "message": why });
    match answers.get("0") {
        Some(Answer::Option(id)) if id == "allow" => json!({ "behavior": "allow", "updatedInput": input }),
        Some(Answer::Option(id)) if id == "always" => json!({
            "behavior": "allow",
            "updatedInput": input,
            "updatedPermissions": request["permission_suggestions"],
        }),
        Some(Answer::Text(why)) => deny(why),
        _ => deny("The user said no."),
    }
}

/// What a permission is for, such as "Asks to run cargo test". The notification shows only this text.
fn asks(tool: &str, input: &Value) -> String {
    let title = title(tool, input);
    match title.split_once(' ') {
        Some((verb, rest)) if !verb.ends_with(':') => format!("Asks to {} {rest}", verb.to_lowercase()),
        _ => format!("Asks to use {title}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_becomes_claudes_decision() {
        let request = json!({ "tool_name": "Write", "input": { "file_path": "a" },
            "permission_suggestions": [{ "type": "setMode", "mode": "acceptEdits", "destination": "session" }] });
        let always = decide(&request, &[("0".into(), Answer::Option("always".into()))].into());
        assert_eq!(always["updatedPermissions"][0]["mode"], "acceptEdits");
        let no = decide(&request, &[("0".into(), Answer::Text("Use b.".into()))].into());
        assert_eq!(no, json!({ "behavior": "deny", "message": "Use b." }));
        let asked = json!({ "tool_name": "AskUserQuestion", "input": { "questions": [{ "question": "Which color?" }] } });
        let answer = decide(&asked, &[("0".into(), Answer::Option("Blue".into()))].into());
        assert_eq!(answer["updatedInput"]["answers"], json!({ "Which color?": "Blue" }));
    }
}
