//! `chat`: one agent's Claude in its structured mode, without a terminal. Claude's lines become the chat
//! lines of sw8shop, its questions go to the events file, and its transcript is the history.

use crate::{
    AUTO, AUTOCOMPACT, CHAT, Missing, Prepared, WINDOW, append, controls, disk, files, full_access, imports,
    items::{self, Items, cut, notice, now},
    known, plan, prepare,
    question::{Answered, decide, question},
    remote_signal, servers, times,
    transcript::Store,
    trust,
    work::{Compaction, Doing, State, Unread, change},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use sw8_contract::{
    agent::{Ask, Event, Tone},
    chat::{ChatIn, ChatOut, Choice, Context as Fill, Item, Problem, Settings, UsageWindow, Withdrawn},
};
use uuid::Uuid;

const TRUST: &str =
    "Claude asks whether it may trust this folder. Answer it in the terminal, then come back to the chat.";
const NOT_ALLOWED: &str = "Claude runs without new MCP servers of this project. To allow them, open the \
    terminal, where Claude asks, then come back to the chat. The servers:";
const UNREADABLE: &str = "Claude runs without MCP servers, because sw8shop cannot read a .mcp.json file of this \
    project or of a folder above it.";
const OUTSIDE: &str = "Claude runs without files that a CLAUDE.md imports from outside the agent's folder. To \
    allow them, open the terminal, where Claude asks, then come back to the chat. The files:";
/// The mode in which Claude does everything without a question. A running Claude takes it only if it started
/// with it. Only the user's own choice sets it.
pub const FULL: &str = "bypassPermissions";
const FULL_FROM: &str =
    "Claude gets full access at its next start. Restart the agent to give it now. Its conversation goes on.";
/// Claude's permission modes, under the names of its own help, and full access under its name in sw8shop.
const MODES: [(&str, &str); 6] = [
    ("default", "Manual"),
    ("acceptEdits", "Accept edits"),
    ("plan", "Plan"),
    ("auto", "Auto"),
    ("dontAsk", "Don't ask"),
    (FULL, "Full access"),
];

/// The requests of Claude that wait for the user, by their id.
type Open = Arc<Mutex<HashMap<String, Value>>>;

/// What Claude runs with now. The setter changes it, and Claude's own lines do.
type Shared = Arc<Mutex<Settings>>;

/// The input of the running Claude. It closes when sw8shop closes the chat, and Claude then ends.
#[derive(Clone)]
struct Claude(Arc<Mutex<Option<ChildStdin>>>);

impl Claude {
    fn send(&self, line: &Value) {
        if let Some(input) = self.0.lock().unwrap().as_mut() {
            let _ = writeln!(input, "{line}");
            let _ = input.flush();
        }
    }

    fn control(&self, id: &str, request: Value) {
        self.send(&json!({ "type": "control_request", "request_id": id, "request": request }));
    }
}

pub fn run() -> Result<()> {
    let mut input = BufReader::new(io::stdin());
    let mut first = String::new();
    input.read_line(&mut first)?;
    let ask: Ask = serde_json::from_str(&first).context("the request of sw8shop")?;
    known(ask.contract, 1)?;
    let Prepared {
        mut argv,
        settings: mut own,
        session,
        remote,
        name,
        runtime,
        events,
        transcript,
        source,
        login,
    } = match prepare(&ask) {
        Ok(prepared) => prepared,
        Err(error) => return problem(format!("{error:#}"), error.is::<Missing>(), false),
    };
    // Without a terminal Claude does not ask about trust, so it would run in a folder that its user never trusted.
    if !trust::trusted(&ask.folder)? {
        return problem(TRUST.into(), false, true);
    }
    let servers = servers::of(&ask.folder)?;
    let outside = imports::waiting(&ask.folder)?;
    fs::write(runtime.join(CHAT), "")?;
    let signal = match remote {
        true => remote_signal(true, "Connecting", Tone::Busy),
        false => remote_signal(false, "Off", Tone::Off),
    };
    append(&events, &[login, signal, controls(&["first_run"])])?;

    match &servers {
        Some(servers) => own["disabledMcpjsonServers"] = json!(servers.off),
        None => argv.push("--strict-mcp-config".into()),
    }
    argv.extend(["--settings".into(), own.to_string()]);
    argv.extend(
        [
            "-p",
            "--input-format=stream-json",
            "--output-format=stream-json",
            "--verbose",
            "--replay-user-messages",
            "--include-partial-messages",
            "--permission-prompt-tool=stdio",
        ]
        .map(String::from),
    );
    let log = runtime.join("claude.log");
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(&ask.folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&log)?)
        .spawn()
        .context("start Claude")?;
    let claude = Claude(Arc::new(Mutex::new(child.stdin.take())));
    claude.control("init", json!({ "subtype": "initialize" }));
    let open: Open = Arc::default();
    let closed = Arc::new(AtomicBool::new(false));
    let remote = Arc::new(AtomicBool::new(remote));
    let times = Store(ask.data.clone()).times(session);
    let state: State = Arc::new(Mutex::new(Doing::new(times)));
    let full = full_access(&ask);
    let root = ask.folder;
    let (models, efforts) = plan::models();
    let settings: Shared = Arc::new(Mutex::new(Settings {
        model: ask.agent.model.clone(),
        effort: ask.agent.effort.clone(),
        permissions: MODES
            .iter()
            .map(|(id, name)| Choice { id: id.to_string(), name: name.to_string() })
            .collect(),
        unasked: vec![FULL.into()],
        models,
        efforts,
        ..Settings::default()
    }));
    let (answer, answers) = mpsc::channel();
    let setter = Setter {
        claude: claude.clone(),
        settings: settings.clone(),
        answers,
        full,
        files: ask.files.clone(),
        allowed: RefCell::default(),
    };
    let transcripts = [Some(transcript), source];
    {
        let (claude, closed, root, transcripts) =
            (claude.clone(), closed.clone(), root.clone(), transcripts.clone());
        let state = state.clone();
        thread::spawn(move || requests(input, &claude, &transcripts, &root, &closed, &state, &setter));
    }
    {
        let (claude, open, events) = (claude.clone(), open.clone(), events.clone());
        let (remote, name) = (remote.clone(), name.clone());
        let state = state.clone();
        thread::spawn(move || inbox(&runtime, &claude, &open, &events, &remote, &name, &state));
    }

    let mut chat = Chat {
        claude,
        open,
        events,
        remote,
        name,
        items: Items::new(&root),
        message: String::new(),
        context: Fill::default(),
        usage: Vec::new(),
        transcript: transcripts.into_iter().flatten().find(|file| file.exists()),
        session: session.to_string(),
        state,
        settings,
        answer,
        withdrawn: HashMap::new(),
    };
    let left_out = match servers {
        None => Some(UNREADABLE.into()),
        Some(servers) if servers.new.is_empty() => None,
        Some(servers) => {
            Some(cut(format!("{NOT_ALLOWED} {}", servers.new.into_iter().collect::<Vec<_>>().join(", "))))
        }
    };
    if let Some(text) = left_out {
        emit(&ChatOut::Item(notice("mcp-servers", &text, now())));
    }
    if !outside.is_empty() {
        let files: Vec<_> = outside.iter().map(|file| file.display().to_string()).collect();
        let text = cut(format!("{OUTSIDE} {}", files.join(", ")));
        emit(&ChatOut::Item(notice("claude-md-imports", &text, now())));
    }
    let output = child.stdout.take().context("the output of Claude")?;
    for line in BufReader::new(output).lines() {
        if let Ok(line) = serde_json::from_str::<Value>(&line?) {
            chat.line(&line)?;
        }
    }
    let status = child.wait()?;
    if closed.load(Ordering::SeqCst) {
        return Ok(());
    }
    let log = fs::read_to_string(&log).unwrap_or_default();
    let last = log.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("it said nothing");
    problem(format!("Claude ended ({status}): {last}"), false, false)
}

fn problem(text: String, missing: bool, terminal: bool) -> Result<()> {
    emit(&ChatOut::Problem(Problem { text, missing, terminal }));
    Ok(())
}

/// One line for sw8shop. Each takes the lock of stdout once, so lines of two threads never mix.
pub fn emit(line: &ChatOut) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_string(line).unwrap_or_default());
    let _ = out.flush();
}

/// The lines of sw8shop.
fn requests(
    input: impl BufRead,
    claude: &Claude,
    transcripts: &[Option<PathBuf>],
    root: &Path,
    closed: &AtomicBool,
    state: &State,
    setter: &Setter,
) {
    for line in input.lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<ChatIn>(&line) else { continue };
        match request {
            ChatIn::Send { id, text, paths } => {
                emit(&ChatOut::Item(Item {
                    id: id.clone(),
                    kind: "user".into(),
                    text: text.clone(),
                    paths: paths.clone(),
                    state: Some("queued".into()),
                    at: now(),
                    ..Item::default()
                }));
                setter.allow(&paths);
                let message = json!({ "role": "user", "content": files::content(&text, &paths) });
                change(state, |doing| {
                    doing.sent += 1;
                    let message = Withdrawn { text, paths };
                    doing.unread.insert(id.clone(), Unread { message, started: false, place: doing.sent });
                });
                claude.send(&json!({ "type": "user", "uuid": id, "session_id": "", "parent_tool_use_id": null, "message": message }));
            }
            // Claude's own Stop. It ends the turn and the subagents, and it withdraws the messages that still
            // wait. A plain interrupt leaves those, and Claude starts the next turn with them at once.
            ChatIn::Interrupt { keep: false } => {
                claude.control("interrupt", json!({ "subtype": "interrupt", "cancel_queued": true }))
            }
            // Send now: a plain interrupt, after which Claude takes all that wait into its next turn. A message
            // that Claude took already waits for nothing, and the stop would leave it without an answer.
            ChatIn::Interrupt { keep: true } => {
                let mut doing = state.lock().unwrap();
                if doing.unread.values().any(|message| !message.started) {
                    doing.keeping = true;
                    claude.control("keep", json!({ "subtype": "interrupt" }));
                } else {
                    emit(&ChatOut::Interrupted { withdrawn: vec![] });
                }
            }
            // It waits for Claude, so a message after it runs with the new values.
            ChatIn::Set { model, effort, permission, auto_compact } => {
                let limit = auto_compact.as_deref().filter(|limit| !limit.is_empty());
                let small =
                    limit.is_some_and(|limit| limit.parse().is_ok_and(|limit: u64| limit < AUTOCOMPACT));
                let set = match small {
                    true => Err("Claude's smallest auto-compact limit is 100k tokens.".into()),
                    false => setter.set([permission, model, effort]).and_then(|later| {
                        auto_compact.map_or(Ok(()), |limit| setter.limit(&limit)).map(|()| later)
                    }),
                };
                let later = matches!(set, Ok(true));
                emit(&ChatOut::Set { problem: set.err(), later });
            }
            ChatIn::Compact { instructions, by } => {
                let id = Uuid::new_v4().to_string();
                let instructions = instructions.filter(|text| !text.is_empty());
                let by = by.map_or(String::new(), |by| format!(", by {by}"));
                let with = instructions.as_ref().map_or(String::new(), |text| format!(": {text}"));
                let command = match instructions {
                    Some(text) => format!("/compact {text}"),
                    None => "/compact".into(),
                };
                change(state, |doing| {
                    doing.compaction = Some(Compaction { id: id.clone(), note: by + &with, done: None });
                    doing.turn = true;
                });
                claude.send(&json!({ "type": "user", "uuid": id, "session_id": "", "parent_tool_use_id": null, "message": { "role": "user", "content": command } }));
            }
            ChatIn::History { before, count, around, after } => {
                // The first that is there: a fork has none of its own before its first message.
                let transcript = transcripts.iter().flatten().find(|file| file.exists());
                let transcript = transcript.map_or(Path::new(""), PathBuf::as_path);
                let times = state.lock().unwrap().times.clone();
                let anchors = [before.as_deref(), around.as_deref(), after.as_deref()];
                let (items, more, later) = history(transcript, &times, root, anchors, count as usize);
                emit(&ChatOut::History { items, more, later });
            }
            // Only for an addon with `calls` in its manifest.
            ChatIn::CallStart { .. } | ChatIn::CallEnd { .. } => {}
        }
    }
    closed.store(true, Ordering::SeqCst);
    claude.0.lock().unwrap().take();
}

/// Changes the settings of the running Claude, only for this conversation.
struct Setter {
    claude: Claude,
    settings: Shared,
    /// Claude's answers to these requests.
    answers: Receiver<Value>,
    /// Claude started with full access, so it can leave it and take it again while it runs.
    full: bool,
    /// Claude reads everything in this folder since its start.
    files: PathBuf,
    /// Its rules for the user's other files.
    allowed: RefCell<BTreeSet<String>>,
}

impl Setter {
    /// The new permission, model and effort. `None` keeps one, and "" is the default. All of them or none.
    /// `true`: Claude has the permission only at its next start.
    fn set(&self, mut new: [Option<String>; 3]) -> Result<bool, String> {
        let old = {
            let settings = self.settings.lock().unwrap();
            // Claude takes an unknown model or effort without a word.
            let known = |id: &String, all: &[Choice]| id.is_empty() || all.iter().any(|one| one.id == *id);
            let models = settings.models.iter().any(|one| Some(&one.id) == new[1].as_ref());
            let same = new[1] == settings.model;
            if new[1].as_ref().is_some_and(|id| !id.is_empty() && !models && !same) {
                return Err(format!("Claude has no model {}.", new[1].as_deref().unwrap_or_default()));
            }
            if let Some(id) = new[2].as_ref().filter(|id| !known(id, &settings.efforts)) {
                return Err(format!("Claude has no effort {id}."));
            }
            if let Some(id) = new[0].as_ref().filter(|id| !known(id, &settings.permissions)) {
                return Err(format!("Claude has no permission mode {id}."));
            }
            [settings.permission.clone(), settings.model.clone(), settings.effort.clone()]
        };
        let later = !self.full && new[0].as_deref() == Some(FULL);
        if later {
            new[0] = None;
        }
        for (field, value) in new.iter().enumerate() {
            let Some(value) = value else { continue };
            if let Err(problem) = self.apply(field, value) {
                // Also the refused one: without an answer Claude may have taken it.
                for (field, _) in new.iter().enumerate().take(field + 1).filter(|(_, new)| new.is_some()) {
                    let _ = self.apply(field, old[field].as_deref().unwrap_or_default());
                }
                return Err(problem);
            }
        }
        let mut settings = self.settings.lock().unwrap();
        let [permission, model, effort] = new;
        if let Some(mode) = permission {
            settings.permission = Some(if mode.is_empty() { AUTO.into() } else { mode });
        }
        if let Some(model) = model {
            settings.model = Some(model).filter(|id| !id.is_empty());
        }
        if let Some(effort) = effort {
            settings.effort = Some(effort).filter(|id| !id.is_empty());
        }
        emit(&ChatOut::Settings(settings.clone()));
        if later {
            emit(&ChatOut::Item(notice(&Uuid::new_v4().to_string(), FULL_FROM, now())));
        }
        Ok(later)
    }

    /// The limit of Claude's own compaction, in tokens. "" is Claude's default.
    fn limit(&self, tokens: &str) -> Result<(), String> {
        let settings = json!({ "env": { WINDOW: tokens } });
        self.ask(json!({ "subtype": "apply_flag_settings", "settings": settings })).map(drop)
    }

    /// The user chose these files, so Claude reads them without a question. If it refuses that, it asks.
    fn allow(&self, paths: &[PathBuf]) {
        let others = paths.iter().filter(|path| !path.starts_with(&self.files));
        let new: Vec<_> = others.flat_map(|path| files::rules(path)).collect();
        if new.is_empty() {
            return;
        }
        let mut allowed = self.allowed.borrow_mut();
        allowed.extend(new);
        // It replaces the rules of the last request.
        let settings = json!({ "permissions": { "allow": *allowed } });
        let _ = self.ask(json!({ "subtype": "apply_flag_settings", "settings": settings }));
    }

    fn apply(&self, field: usize, value: &str) -> Result<(), String> {
        let id = Some(value).filter(|id| !id.is_empty());
        let request = match field {
            0 => json!({ "subtype": "set_permission_mode", "mode": id.unwrap_or(AUTO) }),
            // Claude's own reset leads to the default of the account, not to the model that the user's
            // settings name and that a start without a model takes.
            1 if id.is_none() => {
                let found = self.ask(json!({ "subtype": "get_settings" }))?;
                let model = found["effective"]["model"].as_str().unwrap_or("default");
                json!({ "subtype": "set_model", "model": model })
            }
            1 => json!({ "subtype": "set_model", "model": id }),
            _ => json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": id } }),
        };
        self.ask(request).map(drop)
    }

    fn ask(&self, request: Value) -> Result<Value, String> {
        let id = format!("set/{}", Uuid::new_v4());
        self.claude.control(&id, request);
        // sw8shop waits 40 s for a whole Set, with its undo. Claude answers at once, also in a turn.
        let end = Instant::now() + Duration::from_secs(5);
        while let Ok(mut answer) = self.answers.recv_timeout(end.saturating_duration_since(Instant::now())) {
            // An older one came too late for its request.
            if answer["request_id"] != id.as_str() {
                continue;
            }
            return match answer["subtype"].as_str() {
                Some("error") => {
                    Err(format!("Claude refused it: {}", answer["error"].as_str().unwrap_or("no reason")))
                }
                _ => Ok(answer["response"].take()),
            };
        }
        Err("Claude did not answer.".into())
    }
}

/// What `answer` and `control` leave in the runtime folder.
fn inbox(
    runtime: &Path,
    claude: &Claude,
    open: &Open,
    events: &Path,
    remote: &AtomicBool,
    name: &str,
    state: &State,
) {
    let folder = runtime.join("answers");
    loop {
        thread::sleep(Duration::from_millis(200));
        let switch = runtime.join("remote");
        if let Some(on) = fs::read(&switch).ok().and_then(|bytes| serde_json::from_slice::<bool>(&bytes).ok())
        {
            let _ = fs::remove_file(&switch);
            remote.store(on, Ordering::SeqCst);
            remote_control(claude, on, name);
            if on {
                let _ = append(events, &[remote_signal(true, "Connecting", Tone::Busy)]);
            }
        }
        let Ok(entries) = fs::read_dir(&folder) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let answer =
                fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<Answered>(&bytes).ok());
            let _ = fs::remove_file(&path);
            let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else { continue };
            let Some(answer) = answer else { continue };
            let mut open = open.lock().unwrap();
            // A late answer finds no open question: Claude or its app took another one first.
            let Some(request) = open.remove(id) else { continue };
            let response = json!({ "subtype": "success", "request_id": id, "response": decide(&request, &answer.answers) });
            claude.send(&json!({ "type": "control_response", "response": response }));
            let _ = append(events, &[Event::QuestionEnd { id: id.into() }]);
            change(state, |doing| doing.answered(&request, open.len()));
        }
    }
}

/// Turns Remote Control on or off in the running Claude.
fn remote_control(claude: &Claude, on: bool, name: &str) {
    let request = match on {
        true => json!({ "subtype": "remote_control", "enabled": true, "name": name }),
        false => json!({ "subtype": "remote_control", "enabled": false }),
    };
    claude.control(if on { "remote/on" } else { "remote/off" }, request);
}

struct Chat {
    claude: Claude,
    open: Open,
    events: PathBuf,
    /// Where the user put the switch.
    remote: Arc<AtomicBool>,
    name: String,
    items: Items,
    /// The message that Claude streams now.
    message: String,
    /// Of the request that Claude answers now.
    context: Fill,
    /// What the chat said last about the account.
    usage: Vec<UsageWindow>,
    /// Of the conversation as it was at the start.
    transcript: Option<PathBuf>,
    session: String,
    state: State,
    settings: Shared,
    /// To the setter, which waits for it.
    answer: Sender<Value>,
    /// The messages that a stop withdrew, by their id, with their place, until Claude confirms that stop.
    withdrawn: HashMap<String, (usize, Withdrawn)>,
}

impl Chat {
    fn line(&mut self, line: &Value) -> Result<()> {
        match line["type"].as_str().unwrap_or_default() {
            "control_response" => self.response(&line["response"]),
            "control_request" => self.request(line)?,
            "control_cancel_request" => {
                let id = line["request_id"].as_str().unwrap_or_default();
                let mut open = self.open.lock().unwrap();
                if let Some(request) = open.remove(id) {
                    append(&self.events, &[Event::QuestionEnd { id: id.into() }])?;
                    change(&self.state, |doing| doing.answered(&request, open.len()));
                }
            }
            // Only of the turn itself: a subagent writes its own, also after the turn.
            "stream_event" if line["parent_tool_use_id"].is_null() => self.stream(&line["event"]),
            "system" => self.system(line)?,
            "command_lifecycle" => {
                let id = line["command_uuid"].as_str().unwrap_or_default();
                let mut doing = self.state.lock().unwrap();
                match line["state"].as_str() {
                    Some("started") => {
                        if let Some(unread) = doing.unread.get_mut(id) {
                            unread.started = true;
                        }
                    }
                    Some("completed") => drop(doing.unread.remove(id)),
                    Some("cancelled") => {
                        if let Some(Unread { message, started: false, place }) = doing.unread.remove(id) {
                            let names = message.paths.iter().filter_map(|path| path.file_name());
                            let names = names.map(|name| name.to_string_lossy().into_owned());
                            let all: Vec<_> = Some(message.text.clone())
                                .into_iter()
                                .chain(names)
                                .filter(|part| !part.is_empty())
                                .collect();
                            let said = format!("Stopped before Claude read this message: {}", all.join("\n"));
                            emit(&ChatOut::Item(notice(id, &said, now())));
                            self.withdrawn.insert(id.into(), (place, message));
                        }
                    }
                    _ => {}
                }
                doing.tell();
            }
            // Claude says in its own name why it did not compact. `Compacted` carries that.
            "assistant"
                if line["message"]["model"] == "<synthetic>"
                    && self.state.lock().unwrap().compaction.is_some() => {}
            "user" | "assistant" => {
                // Claude took this message into a turn.
                if let Some(id) = line["uuid"].as_str().filter(|_| line["type"] == "user") {
                    change(&self.state, |doing| drop(doing.unread.remove(id)));
                }
                // A subagent works beside the turn, so its thinking is not a part of it.
                let own = line["parent_tool_use_id"].is_null();
                if let Some(thought) = line["thinking_duration_ms"].as_u64().filter(|_| own)
                    && let Some(clock) = &mut self.state.lock().unwrap().clock
                {
                    clock.thought += thought;
                }
                for mut item in self.items.line(line) {
                    if own {
                        self.state.lock().unwrap().saw(&mut item);
                    }
                    emit(&ChatOut::Item(item));
                }
            }
            "result" if self.compaction_ended(line) => {}
            "result" => {
                let stopped = line["terminal_reason"].as_str().is_some_and(|why| why.starts_with("aborted"));
                if line["is_error"] == true && !stopped {
                    let text = line["result"].as_str().unwrap_or("The turn failed.");
                    let id = line["uuid"].as_str().unwrap_or_default();
                    emit(&ChatOut::Item(notice(id, text, now())));
                }
                change(&self.state, |doing| {
                    // A step that "Send now" ended is no stop: the work goes on.
                    let kept = std::mem::take(&mut doing.keeping);
                    if let Some(clock) = &mut doing.clock {
                        clock.stopped |= stopped && !kept;
                    }
                    (doing.turn, doing.thinking) = (false, false);
                });
                self.state.lock().unwrap().finish();
                self.ask_usage();
            }
            // The state of a limit changed in the middle of a turn.
            "rate_limit_event" => self.ask_usage(),
            _ => {}
        }
        Ok(())
    }

    /// The result of the compaction that sw8shop asked for. It is no turn of the chat.
    fn compaction_ended(&mut self, line: &Value) -> bool {
        let mut doing = self.state.lock().unwrap();
        let ours = |asked: &mut Compaction| line["user_message_uuid"] == asked.id.as_str();
        let Some(asked) = doing.compaction.take_if(ours) else { return false };
        let (before, after) = asked.done.unwrap_or_default();
        let said = line["result"].as_str().filter(|said| !said.is_empty());
        let problem = asked.done.is_none().then(|| said.unwrap_or("Claude did not compact.").to_string());
        emit(&ChatOut::Compacted { before, after, problem });
        doing.clock = None;
        (doing.turn, doing.thinking) = (false, false);
        doing.tell();
        true
    }

    /// Claude reads its plan's usage itself, without a call of the model.
    fn ask_usage(&self) {
        self.claude.control("usage", json!({ "subtype": "get_usage", "skip_behaviors": true }));
    }

    fn response(&mut self, response: &Value) {
        let id = response["request_id"].as_str().unwrap_or_default();
        if id.starts_with("set/") {
            let _ = self.answer.send(response.clone());
            return;
        }
        if id == "usage" {
            // An older Claude refuses the request, and an account without a plan has no windows.
            let windows = items::usage(&response["response"]);
            if !windows.is_empty() && windows != self.usage {
                self.usage = windows.clone();
                emit(&ChatOut::Usage { account: None, windows });
            }
            return;
        }
        let reason = response["error"].as_str().unwrap_or("no reason");
        if response["subtype"] == "error" {
            if id.starts_with("remote/") {
                let _ = append(&self.events, &[remote_signal(id == "remote/on", reason, Tone::Attention)]);
            }
            return;
        }
        if id == "keep" {
            emit(&ChatOut::Interrupted { withdrawn: vec![] });
        } else if id == "init" {
            // The first line: Claude runs, and this is its conversation, also before its first message.
            emit(&ChatOut::Session { id: self.session.clone() });
            let body = &response["response"];
            {
                let mut settings = self.settings.lock().unwrap();
                settings.permission = body["current_permission_mode"].as_str().map(String::from);
                emit(&ChatOut::Settings(settings.clone()));
            }
            let text = self.transcript.as_deref().and_then(|file| disk::text(file).ok().flatten());
            if let Some(context) = text.and_then(|text| items::context(&text)) {
                emit(&ChatOut::Context(context));
            }
            // It takes a message from now on, also from another agent before the user wrote anything.
            change(&self.state, |_| {});
            self.ask_usage();
            if self.remote.load(Ordering::SeqCst) {
                remote_control(&self.claude, true, &self.name);
            }
        } else if id == "interrupt" {
            // Claude stopped what ran. Without a turn no result follows.
            let running = self.state.lock().unwrap().turn;
            change(&self.state, |doing| {
                if let Some(clock) = &mut doing.clock {
                    clock.stopped = true;
                }
                (doing.turn, doing.thinking) = (false, false);
            });
            if !running {
                self.state.lock().unwrap().finish();
            }
            // Only what this stop withdrew, by Claude's own list: its app can withdraw messages too.
            let ids = response["response"]["cancelled"].as_array().into_iter().flatten();
            let mut gone: Vec<_> =
                ids.filter_map(|id| self.withdrawn.remove(id.as_str().unwrap_or_default())).collect();
            gone.sort_by_key(|(place, _)| *place);
            self.withdrawn.clear();
            emit(&ChatOut::Interrupted { withdrawn: gone.into_iter().map(|(_, message)| message).collect() });
        } else if id == "remote/off" {
            let _ = append(&self.events, &[remote_signal(false, "Off", Tone::Off)]);
        }
    }

    fn request(&mut self, line: &Value) -> Result<()> {
        let request = &line["request"];
        let Some(id) = line["request_id"].as_str() else { return Ok(()) };
        if request["subtype"] != "can_use_tool" {
            return Ok(());
        }
        let mut question = question(request);
        question["id"] = json!(id);
        append(&self.events, &[Event::Question(question)])?;
        let mut open = self.open.lock().unwrap();
        open.insert(id.into(), request.clone());
        change(&self.state, |doing| {
            if let Some(tool) = request["tool_use_id"].as_str() {
                doing.tools.insert(tool.into(), None);
            }
            doing.questions = open.len();
        });
        Ok(())
    }

    fn stream(&mut self, event: &Value) {
        let index = event["index"].as_u64().unwrap_or_default();
        match event["type"].as_str() {
            Some("message_start") => {
                let message = &event["message"];
                self.message = message["id"].as_str().unwrap_or_default().into();
                let model = message["model"].as_str().map(String::from);
                self.context = Fill { tokens: Some(items::tokens(&message["usage"])), model, at: None };
            }
            // The answer ended: its last count of tokens in place of the first one.
            Some("message_delta") => {
                let start = self.context.tokens.unwrap_or_default();
                let output = event["usage"]["output_tokens"].as_u64().unwrap_or_default();
                // The first count already had one token of the answer.
                let tokens = Some(start + output.saturating_sub(1));
                emit(&ChatOut::Context(Fill { tokens, at: Some(now()), ..self.context.clone() }));
            }
            Some("content_block_start") => {
                let block = event["content_block"]["type"].as_str();
                change(&self.state, |doing| (doing.turn, doing.thinking) = (true, block == Some("thinking")));
                if block == Some("text") {
                    let id = format!("{}/{index}", self.message);
                    emit(&ChatOut::Item(Item { id, kind: "agent".into(), at: now(), ..Item::default() }));
                }
            }
            Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                let text = event["delta"]["text"].as_str().unwrap_or_default().to_string();
                emit(&ChatOut::Append { id: format!("{}/{index}", self.message), text });
            }
            _ => {}
        }
    }

    fn system(&mut self, line: &Value) -> Result<()> {
        match line["subtype"].as_str() {
            Some("init") => {
                let id = line["session_id"].as_str().unwrap_or_default();
                if id != self.session {
                    self.session = id.into();
                    self.state.lock().unwrap().times.set_file_name(format!("{id}.jsonl"));
                    emit(&ChatOut::Session { id: id.into() });
                }
            }
            Some("status") => {
                let mode = line["permissionMode"].as_str().map(String::from);
                let mut settings = self.settings.lock().unwrap();
                if mode.is_some() && mode != settings.permission {
                    settings.permission = mode;
                    emit(&ChatOut::Settings(settings.clone()));
                }
                drop(settings);
                if line["status"] == "requesting" {
                    change(&self.state, |doing| (doing.turn, doing.thinking) = (true, false));
                }
            }
            // Only subagents count as work: a shell in the background can be a server that never ends.
            Some("background_tasks_changed") => {
                let tasks = line["tasks"].as_array().into_iter().flatten();
                let shells = tasks.clone().any(|task| task["task_type"] != "local_agent");
                let agents = tasks.filter(|task| task["task_type"] == "local_agent");
                let agents = agents.filter_map(|task| task["task_id"].as_str().map(String::from)).collect();
                change(&self.state, |doing| (doing.agents, doing.shells) = (agents, shells));
            }
            // Claude reports the work of a subagent in a turn that it starts by itself.
            Some("task_notification") if line["status"] == "completed" => {
                let id = line["task_id"].as_str().unwrap_or_default();
                change(&self.state, |doing| doing.turn |= doing.agents.contains(id));
            }
            // Claude's own state, live. Once the user turned it off, the bridge's last words do not count.
            Some("bridge_state") if self.remote.load(Ordering::SeqCst) => {
                let (text, tone) = match line["state"].as_str() {
                    Some("connected") => ("Connected", Tone::Ok),
                    Some("ready" | "connecting" | "reconnecting") => ("Connecting", Tone::Busy),
                    state => (line["detail"].as_str().or(state).unwrap_or("Not connected"), Tone::Attention),
                };
                append(&self.events, &[remote_signal(true, text, tone)])?;
            }
            Some("compact_boundary") => {
                let mut doing = self.state.lock().unwrap();
                for mut item in self.items.line(line) {
                    doing.compacted(&mut item);
                    emit(&ChatOut::Item(item));
                }
                if let Some(asked) = &mut doing.compaction {
                    asked.done = Some(items::compaction(line));
                }
            }
            _ => {
                for item in self.items.line(line) {
                    emit(&ChatOut::Item(item));
                }
            }
        }
        Ok(())
    }
}

/// A page of a transcript, and whether there are items before it and, around or after an item, after it.
/// An item that is not there gives an empty page.
fn history(
    transcript: &Path,
    times: &Path,
    root: &Path,
    [before, around, after]: [Option<&str>; 3],
    count: usize,
) -> (Vec<Item>, bool, bool) {
    let mut all =
        times::add(items::all(&disk::text(transcript).ok().flatten().unwrap_or_default(), root), times);
    let Some((range, _)) = items::page(&all, before, around, after, count) else {
        return (vec![], false, false);
    };
    let (more, later) = (range.start > 0, (around.is_some() || after.is_some()) && range.end < all.len());
    (all.drain(range).collect(), more, later)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_of_claude_is_no_message_and_no_work() {
        let mut chat = Chat {
            claude: Claude(Arc::default()),
            open: Open::default(),
            events: PathBuf::new(),
            remote: Arc::default(),
            name: String::new(),
            items: Items::default(),
            message: String::new(),
            context: Fill::default(),
            usage: Vec::new(),
            transcript: None,
            session: String::new(),
            state: State::default(),
            settings: Shared::default(),
            answer: mpsc::channel().0,
            withdrawn: HashMap::new(),
        };
        chat.state.lock().unwrap().said = "idle".into();
        let state = chat.state.clone();
        let state = move || state.lock().unwrap().said.clone();
        // What Claude 2.1.353 writes for a model change, in and outside a turn.
        let printed = "<local-command-stdout>Set model to `claude-fable-5-2`</local-command-stdout>";
        let model =
            json!({ "type": "user", "uuid": "u", "isReplay": true, "message": { "content": printed } });
        chat.line(&model).unwrap();
        assert_eq!(state(), "idle");
        let shown = Items::default().line(&model);
        assert_eq!(
            (shown[0].kind.as_str(), shown[0].text.as_str()),
            ("notice", "Set model to `claude-fable-5-2`")
        );
        let command = "<command-name>/model</command-name>\n<command-args>claude-fable-5-2</command-args>";
        let command = json!({ "type": "user", "uuid": "c", "message": { "content": command } });
        assert!(Items::default().line(&command).is_empty());

        let system = |subtype: &str, more: Value| {
            let mut line = json!({ "type": "system", "subtype": subtype });
            line.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            line
        };
        let requesting = system("status", json!({ "status": "requesting" }));
        let result = json!({ "type": "result", "is_error": false });
        chat.line(&requesting).unwrap();
        assert_eq!(state(), "working");
        // While a question is open the agent waits. After its answer the allowed tool runs.
        chat.events = std::env::temp_dir().join(format!("sw8-chat-{}", uuid::Uuid::new_v4()));
        let tool = json!({ "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "ls" } });
        chat.line(&json!({ "type": "control_request", "request_id": "q", "request": tool })).unwrap();
        assert_eq!(state(), "waiting");
        chat.line(&json!({ "type": "control_cancel_request", "request_id": "q" })).unwrap();
        assert_eq!(state(), "working");
        fs::remove_file(&chat.events).unwrap();

        // A subagent works on after the turn that started it, and Claude reports its work by itself.
        let agent = json!({ "task_id": "a", "task_type": "local_agent" });
        let shell = json!({ "task_id": "s", "task_type": "local_bash" });
        chat.line(&system("background_tasks_changed", json!({ "tasks": [agent, shell] }))).unwrap();
        chat.line(&result).unwrap();
        assert_eq!(state(), "working");
        chat.line(&system("task_notification", json!({ "task_id": "a", "status": "completed" }))).unwrap();
        chat.line(&system("background_tasks_changed", json!({ "tasks": [shell] }))).unwrap();
        assert_eq!(state(), "working");
        chat.line(&result).unwrap();
        assert_eq!(state(), "idle");

        // A message that waits keeps the agent at work, also over the end of the turn before it.
        let later = || Withdrawn { text: "later".into(), paths: vec!["/a.txt".into()] };
        let unread = |id: &str| (id.to_string(), Unread { message: later(), started: false, place: 1 });
        chat.state.lock().unwrap().unread.extend([unread("m"), unread("n")]);
        chat.line(&requesting).unwrap();
        chat.line(&result).unwrap();
        assert_eq!(state(), "working");
        let taken =
            json!({ "type": "user", "uuid": "m", "isReplay": true, "message": { "content": "later" } });
        chat.line(&taken).unwrap();
        // A Stop withdraws the other one. What a stopped subagent still writes is no work.
        chat.line(&json!({ "type": "command_lifecycle", "command_uuid": "n", "state": "cancelled" }))
            .unwrap();
        assert_eq!(chat.withdrawn["n"], (1, later()));
        let stopped =
            json!({ "subtype": "success", "request_id": "interrupt", "response": { "cancelled": ["n"] } });
        chat.line(&json!({ "type": "control_response", "response": stopped })).unwrap();
        assert!(chat.withdrawn.is_empty());
        let late = json!({ "type": "user", "uuid": "r", "parent_tool_use_id": "t", "message": { "content": [
            { "type": "tool_result", "tool_use_id": "t", "content": "rejected" }
        ] } });
        chat.line(&late).unwrap();
        assert_eq!(state(), "idle");
    }
}
