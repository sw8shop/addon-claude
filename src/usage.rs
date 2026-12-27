//! `usage`: the limit windows of the account without an agent. A Claude of its own answers `get_usage` and
//! ends, without a turn of a model.

use crate::{items, known, request};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use sw8_contract::agent::{UsageAnswer, UsageAsk};

/// sw8shop gives 10 s.
const TIME: Duration = Duration::from_secs(8);

pub fn run() -> Result<()> {
    let ask: UsageAsk = request()?;
    known(ask.contract, 1)?;
    // Nothing of the user starts with it, and it leaves no conversation behind.
    let mut claude = Command::new("claude")
        .args(["-p", "--input-format=stream-json", "--output-format=stream-json", "--verbose"])
        .args([
            "--no-session-persistence",
            "--strict-mcp-config",
            "--settings",
            r#"{"disableAllHooks":true}"#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start Claude")?;
    let mut input = claude.stdin.take().context("the input of Claude")?;
    for (id, request) in [
        ("init", json!({ "subtype": "initialize" })),
        ("usage", json!({ "subtype": "get_usage", "skip_behaviors": true })),
    ] {
        writeln!(input, "{}", json!({ "type": "control_request", "request_id": id, "request": request }))?;
    }
    let output = BufReader::new(claude.stdout.take().context("the output of Claude")?);
    let (say, said) = mpsc::channel();
    thread::spawn(move || output.lines().map_while(Result::ok).try_for_each(|line| say.send(line)));
    let end = Instant::now() + TIME;
    let answer = loop {
        let Ok(line) = said.recv_timeout(end.saturating_duration_since(Instant::now())) else { break None };
        let Ok(mut line) = serde_json::from_str::<Value>(&line) else { continue };
        if line["response"]["request_id"] == "usage" {
            break Some(line["response"]["response"].take());
        }
    };
    drop(input);
    let _ = claude.kill();
    let _ = claude.wait();
    let windows = items::usage(&answer.context("Claude did not tell its usage")?);
    if windows.is_empty() {
        bail!("Claude tells no usage for this account now");
    }
    crate::print(&UsageAnswer { account: None, windows })
}
