//! Runs the installed Claude Code as an agent of sw8shop, also as the setup agent of a draft. The daemon
//! calls the verbs in `main`, except `hook`: Claude itself calls that one for its hooks. The addon never sees a
//! login: the official CLI signs in and reads its own credentials.

mod account;
mod chat;
mod disk;
mod files;
mod import;
mod imports;
mod items;
mod plan;
mod question;
mod read;
mod search;
mod servers;
mod times;
mod transcript;
mod trust;
mod update;
mod usage;
mod work;

use account::Login;
use anyhow::{Context, Result, anyhow, bail};
use question::Answered;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};
use sw8_contract::agent::{Ask, CheckAsk, Controlled, Event, Launch, Plain, Switch, Tone};
use sw8_contract::free::{Shell, free_line};
use transcript::Store;
use uuid::Uuid;

/// The smallest limit that Claude takes for its own compaction.
pub const AUTOCOMPACT: u64 = 100_000;
/// Claude's variable for that limit.
pub const WINDOW: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";

/// What to do after signing in: `[0]` for an agent of a project, `[1]` for a draft's setup agent.
const NOT_SIGNED_IN: [&str; 2] = [
    "Claude is not signed in on this computer. Use \"Sign in\", then choose \"Try again\".",
    "Claude is not signed in on this computer. Use \"Sign in\", then turn the draft on again.",
];
/// Both stay until the next start or the next good turn, also after a new login.
const SIGNED_OUT: [&str; 2] = [
    "Not signed in at the last start. After you sign in, choose \"Try again\".",
    "Not signed in at the last start. After you sign in, turn the draft on again.",
];
const REFUSED: [&str; 2] = [
    "Claude refused the login at the last turn. After you sign in, send a message. If it is refused again, \
     type /exit in its terminal: sw8shop starts it again in the same conversation, or offers \"Try again\".",
    "Claude refused the login at the last turn. After you sign in, send a message. If it is refused again, \
     turn the draft off and on.",
];
/// The permission mode of an agent whose user chose none.
const AUTO: &str = "auto";
/// The mark of a chat in its runtime folder, for the hooks and the controls of its Claude.
const CHAT: &str = "chat";
/// The hook events that `hook` understands.
const HOOKS: [&str; 6] =
    ["SessionStart", "UserPromptSubmit", "Stop", "StopFailure", "Interrupt", "Notification"];
const SETUP: &str = "Claude asks a question before it opens the conversation. Answer it with the arrow keys \
    and Enter. If this is Claude's first start on this computer, use \"Open Claude's first-time setup\".";

/// What every start of Claude needs, in its terminal and in the chat.
struct Prepared {
    argv: Vec<String>,
    /// For `--settings`.
    settings: Value,
    session: Uuid,
    /// Remote Control is on only when the agent's own option says so, not by the user's setting of Claude.
    remote: bool,
    /// What the Claude app shows for it with Remote Control.
    name: String,
    runtime: PathBuf,
    events: PathBuf,
    /// The file of the conversation.
    transcript: PathBuf,
    /// The one that it forks, until Claude writes its own.
    source: Option<PathBuf>,
    /// The signal of the login, for the events file.
    login: Event,
}

/// The stored conversation of the agent is not on this computer.
#[derive(Debug)]
struct Missing(String);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Missing {}

/// What the hooks of one launch must know.
#[derive(Serialize, Deserialize)]
struct Run {
    /// Where Claude starts.
    folder: PathBuf,
    events: PathBuf,
    data: PathBuf,
    session: Uuid,
    remote: bool,
    /// A draft's conversations stay in this folder of Claude, so that the user's history keeps them
    /// when the draft goes.
    native: Option<PathBuf>,
    free: Vec<Vec<String>>,
    program: PathBuf,
}

/// A command that Claude is about to run.
#[derive(Deserialize)]
struct Tool {
    tool_name: String,
    tool_input: Value,
}

#[derive(Deserialize)]
struct Hook {
    hook_event_name: String,
    session_id: Uuid,
    transcript_path: PathBuf,
    source: Option<String>,
    error: Option<String>,
    last_assistant_message: Option<String>,
    notification_type: Option<String>,
    /// Of a subagent.
    agent_id: Option<String>,
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = match args[..] {
        ["launch"] => ask().and_then(|ask| print(&launch(&ask)?)),
        ["control", id] => ask().and_then(|ask| print(&control(&ask, id)?)),
        ["chat"] => chat::run(),
        ["answer"] => ask().and_then(|ask| answer(&ask)).and_then(|()| print(&json!({}))),
        ["plan", "check"] => check_ask().and_then(|()| print(&plan::check())),
        ["search"] => search::run(),
        ["usage"] => usage::run(),
        ["history"] => import::history().and_then(|kept| print(&kept)),
        ["import"] => import::import().and_then(|imported| print(&imported)),
        ["read"] => read::run(),
        ["setup"] => account::page(),
        ["update"] => update::run(),
        // It prints nothing: Claude would read it.
        ["hook", run] => hook(Path::new(run)),
        ["free", run] => free(Path::new(run)),
        _ => Err(anyhow!(
            "use launch, chat, answer, control ID, plan check, history, import, read, setup, update, hook FILE or free FILE"
        )),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e:#}");
            // 2 would stop Claude's turn in a hook.
            ExitCode::from(1)
        }
    }
}

fn print(answer: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string(answer)?);
    Ok(())
}

/// The one request on stdin.
fn request<T: DeserializeOwned>() -> Result<T> {
    serde_json::from_reader(io::stdin()).context("the request of sw8shop")
}

fn known(contract: u32, ours: u32) -> Result<()> {
    if contract != ours {
        bail!("this addon does not know contract {contract}");
    }
    Ok(())
}

fn ask() -> Result<Ask> {
    let ask: Ask = request()?;
    known(ask.contract, 1)?;
    Ok(ask)
}

fn check_ask() -> Result<()> {
    known(request::<CheckAsk>()?.contract, 2)
}

/// The user chose full access for this agent.
fn full_access(ask: &Ask) -> bool {
    ask.options.get("permission").is_some_and(|mode| mode == chat::FULL)
}

fn launch(ask: &Ask) -> Result<Launch> {
    let prepared = prepare(ask)?;
    let mut argv = prepared.argv;
    argv.extend(["--settings".into(), prepared.settings.to_string()]);
    // Otherwise Claude asks whether it may use the browser, before it opens the conversation.
    if !trust::browser() {
        argv.push("--no-chrome".into());
    }
    // Remote Control shows this name in the Claude app. Without it the app shows a title that Claude takes
    // from the conversation.
    argv.push(format!("--name={}", prepared.name));
    if prepared.remote {
        argv.push("--remote-control".into());
    }
    let remote = remote_state(prepared.remote, false, true);
    append(&prepared.events, &[prepared.login, remote, controls(&["first_run"])])?;
    Ok(Launch {
        argv,
        env: BTreeMap::new(),
        session: prepared.session.to_string(),
        setup: Some(SETUP.into()),
    })
}

fn prepare(ask: &Ask) -> Result<Prepared> {
    // sw8shop made both folders itself. Only one launch gets new_folder, so the trust comes before
    // anything that can stop the launch.
    if (ask.new_folder || ask.draft.is_some())
        && let Err(error) = trust::folder(&ask.project.root)
    {
        eprintln!("Claude asks about the trust of this folder itself: {error:#}");
    }

    let (Some(runtime), Some(events)) = (&ask.runtime, &ask.events) else {
        bail!("a launch needs its runtime folder");
    };
    let signed = match signed_in()? {
        Some(true) => login("Signed in", Tone::Ok),
        Some(false) => {
            let draft = usize::from(ask.draft.is_some());
            let lines = [login(SIGNED_OUT[draft], Tone::Attention), controls(&["sign_in"])];
            append(events, &lines)?;
            bail!(NOT_SIGNED_IN[draft]);
        }
        None => login("Claude did not say", Tone::Unknown),
    };

    let store = Store(ask.data.clone());
    let folder = transcript::folder(&ask.folder)?;
    let (session, opens) = conversation(ask, &store, &folder, events)?;
    let mut argv = vec!["claude".to_string()];
    argv.extend(opens);

    let role = runtime.join("role.md");
    fs::write(&role, role_text(ask))?;
    // Otherwise a resumed conversation keeps the role of its first start.
    argv.extend(["--system-prompt-snapshot", "off", "--append-system-prompt-file"].map(String::from));
    argv.push(utf8(&role)?);

    // Without a plugin.json, Claude names the plugin, and so the skills' namespace, after this folder.
    let plugin = runtime.join("sw8shop");
    for (name, text) in &ask.prompts.skills {
        let skill = plugin.join("skills").join(name);
        fs::create_dir_all(&skill)?;
        fs::write(skill.join("SKILL.md"), text)?;
    }
    argv.extend(["--plugin-dir".into(), utf8(&plugin)?]);

    // Claude sends an unknown model to the API, which refuses it.
    if let Some(model) = &ask.agent.model {
        argv.push(format!("--model={model}"));
    }
    if let Some(effort) = &ask.agent.effort {
        plan::effort(effort)?;
        argv.push(format!("--effort={effort}"));
    }
    // Claude refuses a mode that it does not know. Auto unless the user chose another one.
    let mode = ask.options.get("permission").map_or(AUTO, String::as_str);
    argv.push(format!("--permission-mode={mode}"));

    let remote = ask.options.get("remote_control").is_some_and(|choice| choice == "on");
    let run = runtime.join("run.json");
    let native = ask.draft.as_ref().map(|_| folder.clone());
    let transcript = match &native {
        Some(native) => native.join(format!("{session}.jsonl")),
        None => store.file(session),
    };
    let source = store.source(session)?.map(|from| store.file(from));
    let state = Run {
        folder: ask.folder.clone(),
        events: events.clone(),
        data: ask.data.clone(),
        session,
        remote,
        native,
        free: ask.free.clone(),
        program: ask.program.clone(),
    };
    fs::write(&run, serde_json::to_vec(&state)?)?;
    let settings = settings(ask, &run, remote, &store.memory()?)?;
    // Claude updates itself, but a running one keeps the version of its start.
    if let Some(version) = update::installed() {
        append(events, &[Event::Version { version }])?;
    }
    let name = match &ask.draft {
        Some(draft) => draft.title.clone(),
        None => format!("{}/{}", ask.project.name, ask.agent.name),
    };
    Ok(Prepared {
        argv,
        settings,
        session,
        remote,
        name,
        runtime: runtime.clone(),
        events: events.clone(),
        transcript,
        source,
        login: signed,
    })
}

/// The id of the conversation that this start opens, and the arguments that open it.
fn conversation(ask: &Ask, store: &Store, folder: &Path, events: &Path) -> Result<(Uuid, Vec<String>)> {
    let known = ask.session.as_deref().map(Uuid::parse_str).transpose();
    let known = known.context("the id of the conversation")?;
    if ask.draft.is_some() {
        let id = known.unwrap_or_else(Uuid::new_v4);
        let file = folder.join(format!("{id}.jsonl"));
        let flag = if file.is_file() {
            "--resume"
        } else {
            may_be_new(ask, store, id, &file, events)?;
            "--session-id"
        };
        return Ok((id, vec![flag.into(), id.to_string()]));
    }
    let id = known.filter(|_| !ask.fork).unwrap_or_else(Uuid::new_v4);
    let old = known.unwrap_or(id);
    store.link(folder, id)?;
    let mut argv = vec![];
    match store.source(old)? {
        Some(from) if from == id => return Ok((id, vec!["--resume".into(), id.to_string()])),
        Some(mut from) => {
            if old != id {
                from = store.snapshot(from)?;
                store.forks(id, from)?;
            }
            argv.extend(["--resume".into(), utf8(&store.file(from))?, "--fork-session".into()]);
        }
        None => may_be_new(ask, store, old, &store.file(old), events)?,
    }
    argv.extend(["--session-id".into(), id.to_string()]);
    Ok((id, argv))
}

/// What Claude gets beside its own system prompt.
fn role_text(ask: &Ask) -> String {
    let Some(draft) = &ask.draft else { return ask.prompts.identity.clone() };
    let addons = draft.addons.iter().map(|addon| match &addon.description {
        Some(text) => format!("- {}: {}. {text}", addon.id, addon.name),
        None => format!("- {}: {}", addon.id, addon.name),
    });
    let file = include_str!("../notes/prompts/claude-setup.md");
    let (_, prompt) = file.split_once("\n<!-- prompt -->\n").expect("the file has the line <!-- prompt -->");
    prompt.replace("{addons}", &addons.collect::<Vec<_>>().join("\n"))
}

/// Hands the user's answer to the chat that waits for it. A late one finds no open question there.
fn answer(ask: &Ask) -> Result<()> {
    let (Some(runtime), Some(question), Some(answers)) = (&ask.runtime, &ask.question, &ask.answers) else {
        bail!("an answer needs the runtime folder, the question and the answers");
    };
    // The id becomes a file name.
    if question.is_empty() || !question.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("the question id {question:?} is not one of this addon");
    }
    let folder = runtime.join("answers");
    fs::create_dir_all(&folder)?;
    let temp = folder.join(format!(".{question}"));
    fs::write(&temp, serde_json::to_vec(&Answered { answers: answers.clone() })?)?;
    Ok(fs::rename(temp, folder.join(format!("{question}.json")))?)
}

/// Fails if the conversation had content, so that a lost one never opens blank. The window can then
/// offer a new one.
fn may_be_new(ask: &Ask, store: &Store, id: Uuid, file: &Path, events: &Path) -> Result<()> {
    if ask.used && !store.is_empty(id) {
        append(events, &[Event::ConversationMissing])?;
        let text = format!("the conversation {id} of this agent is missing: {}", file.display());
        return Err(Missing(text).into());
    }
    Ok(())
}

/// `None`: this CLI gave no clear answer.
fn signed_in() -> Result<Option<bool>> {
    match account::status()?.login {
        Login::SignedIn => Ok(Some(true)),
        Login::SignedOut => Ok(Some(false)),
        Login::Unknown => Ok(None),
        Login::NotInstalled => {
            bail!("Claude Code is not installed on this computer, or \"claude\" is not in the PATH")
        }
    }
}

/// Claude adds these to the settings of the user.
fn settings(ask: &Ask, run: &Path, remote: bool, memory: &Path) -> Result<Value> {
    let program = utf8(&env::current_exe()?)?;
    // Claude waits for a hook before it goes on, so one that hangs, for example on a project disk that does
    // not answer, would hold the turn for Claude's much longer default. The hook only writes a few files.
    let run = utf8(run)?;
    let hook =
        |verb: &str| json!({ "type": "command", "command": program, "args": [verb, run], "timeout": 10 });
    let mut hooks: BTreeMap<&str, Value> =
        HOOKS.iter().map(|event| (*event, json!([{ "hooks": [hook("hook")] }]))).collect();
    let shell = if cfg!(windows) { "Bash|PowerShell" } else { "Bash" };
    hooks.insert("PreToolUse", json!([{ "matcher": shell, "hooks": [hook("free")] }]));
    // An agent can start in a folder that does not contain the files that the user sent.
    let allow = files::rules(&ask.files);
    let mut all = json!({
        "hooks": hooks,
        "autoMemoryDirectory": utf8(memory)?,
        "permissions": { "allow": allow },
    });
    // Here and not as `--autocompact`: a running chat replaces this value, and "" is then Claude's default.
    if let Some(limit) = ask.agent.auto_compact {
        all["env"] = json!({ WINDOW: limit.max(AUTOCOMPACT).to_string() });
    }
    // Otherwise Claude asks whether to try its new renderer.
    if !update::settings().iter().any(|own| own.get("tui").is_some()) {
        all["tui"] = json!("default");
    }
    // The user already chose full access in sw8shop. Claude's own warning would stop the start again.
    if full_access(ask) {
        all["skipDangerousModePermissionPrompt"] = json!(true);
    }
    // Otherwise the user's own setting of Claude would turn it on.
    if !remote {
        all["remoteControlAtStartup"] = json!(false);
    }
    Ok(all)
}

fn control(ask: &Ask, id: &str) -> Result<Controlled> {
    let remote = |on: bool| -> Result<Controlled> {
        // A chat tells the running Claude. In a terminal Claude has no command that only turns it off,
        // and a typed one can open a dialog, so Claude starts again.
        let chat = ask.runtime.as_deref().filter(|runtime| runtime.join(CHAT).exists());
        if let Some(runtime) = chat {
            let temp = runtime.join(".remote");
            fs::write(&temp, json!(on).to_string())?;
            fs::rename(temp, runtime.join("remote"))?;
        }
        let value = if on { "on" } else { "off" };
        let options = [("remote_control".into(), Some(value.into()))].into();
        Ok(Controlled { options, restart: chat.is_none(), ..Controlled::default() })
    };
    let terminal = |argv: &[&str]| {
        let argv = argv.iter().map(|part| part.to_string()).collect();
        Ok(Controlled { terminal: Some(Plain { argv }), ..Controlled::default() })
    };
    match id {
        "sign_in" => terminal(&["claude", "auth", "login"]),
        "first_run" => terminal(&["claude"]),
        "remote_on" => remote(true),
        "remote_off" => remote(false),
        _ => bail!("there is no control {id:?}"),
    }
}

/// Allows a free command of sw8shop and names its program by the path. For any other Claude decides as usual.
fn free(run: &Path) -> Result<()> {
    let Tool { tool_name, tool_input: mut input } =
        serde_json::from_reader(io::stdin()).context("the event of Claude")?;
    // On Windows this is Git Bash.
    let shell = if tool_name == "Bash" { Shell::Posix } else { Shell::PowerShell };
    let run: Run = serde_json::from_slice(&fs::read(run)?)?;
    let line = input["command"].as_str().and_then(|line| free_line(line, &run.free, &run.program, shell));
    let Some(line) = line else { return Ok(()) };
    if shell == Shell::PowerShell && restricted(input["command"].as_str().unwrap_or_default(), &run.folder)? {
        return Ok(());
    }
    input["command"] = line.into();
    print(&json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "allow",
        "updatedInput": input,
    } }))
}

/// A deny or ask rule of the user can hold for this PowerShell line. Claude compares its PowerShell rules with the
/// new line only, which begins with the path, so it must see the line as it was. Its Bash rules hold for both.
fn restricted(line: &str, folder: &Path) -> Result<bool> {
    let line = line.trim_start().to_lowercase();
    let settings: Option<Vec<Value>> = servers::settings(&folder.canonicalize()?)?.into_iter().collect();
    // A file that cannot be read here can hold such a rule.
    let Some(settings) = settings else { return Ok(true) };
    let rules = settings.iter().flat_map(|one| [&one["permissions"]["deny"], &one["permissions"]["ask"]]);
    Ok(rules.filter_map(Value::as_array).flatten().filter_map(Value::as_str).any(|rule| {
        let start = rule.strip_prefix("PowerShell(").and_then(|rule| rule.split(['*', ':', ')']).next());
        start.is_some_and(|start| line.starts_with(start.trim().to_lowercase().as_str()))
    }))
}

fn hook(run: &Path) -> Result<()> {
    let mut input = vec![];
    io::stdin().read_to_end(&mut input)?;
    let hook: Hook = serde_json::from_slice(&input).context("the event of Claude")?;
    let started = fs::metadata(run)?.modified()?;
    // In a chat Claude does not tell its hooks about Remote Control, and the chat says it itself.
    let chat = run.parent().is_some_and(|runtime| runtime.join(CHAT).exists());
    let run: Run = serde_json::from_slice(&fs::read(run)?)?;
    let connected =
        (!chat).then(|| env::var_os("CLAUDE_CODE_BRIDGE_SESSION_ID").is_some_and(|id| !id.is_empty()));

    let store = Store(run.data.clone());
    let folder = hook.transcript_path.parent().context("the transcript has no folder")?;
    // In any other case the user took one of their own conversations, for example with `/resume`.
    let made_here = matches!(hook.source.as_deref(), Some("clear" | "fork"));
    let mut adopted = Ok(());
    let ours = match &run.native {
        Some(native) => folder == native,
        None => {
            if hook.hook_event_name == "SessionStart" && made_here && !store.owns(folder, hook.session_id) {
                adopted = store.adopt(folder, hook.session_id, started);
            }
            store.owns(folder, hook.session_id)
        }
    };
    append(&run.events, &lines(&hook, &run, connected, ours))?;
    adopted?;
    if ours {
        let turn = !matches!(&*hook.hook_event_name, "SessionStart" | "Notification");
        let written = match &run.native {
            Some(native) => native.join(format!("{}.jsonl", hook.session_id)).is_file(),
            None => store.has(hook.session_id)?,
        };
        store.mark(hook.session_id, !turn && !written)?;
    }
    Ok(())
}

fn lines(hook: &Hook, run: &Run, connected: Option<bool>, ours: bool) -> Vec<Event> {
    let turn = |state: &str| Event::Turn { state: state.into() };
    let start = hook.hook_event_name == "SessionStart";
    let refused = matches!(hook.error.as_deref(), Some("authentication_failed" | "oauth_org_not_allowed"));
    let mut lines = match &*hook.hook_event_name {
        // A subagent that fails, also at a limit, ends nothing: the main turn goes on or ended well.
        "StopFailure" if hook.agent_id.is_some() => return vec![],
        "SessionStart" if !ours => {
            let text = "Claude opened one that is not from this project. It stays where it is, and the next \
                start opens the last one of the project.";
            vec![signal("conversation", "Conversation", text, Tone::Attention)]
        }
        "SessionStart" => {
            let from = (hook.source.as_deref() == Some("fork")).then(|| run.session.to_string());
            let found = Event::Signal {
                id: "conversation".into(),
                label: String::new(),
                text: None,
                tone: Tone::Unknown,
                switch: None,
            };
            vec![Event::Session { id: hook.session_id.to_string(), from }, found]
        }
        "UserPromptSubmit" => return vec![turn("started")],
        "Interrupt" => return vec![turn("ended")],
        "Stop" => vec![turn("ended"), login("Signed in", Tone::Ok)],
        "StopFailure" if refused => {
            let text = REFUSED[usize::from(run.native.is_some())];
            vec![turn("ended"), login(text, Tone::Attention)]
        }
        "StopFailure" => {
            let mut lines = vec![turn("ended")];
            // Claude's own sentence, with the time of the reset. The API can also refuse one request for its
            // rate, and then Claude passes that error on.
            if let Some(text) = &hook.last_assistant_message
                && hook.error.as_deref() == Some("rate_limit")
                && !text.starts_with("API Error")
            {
                let text = format!("Stopped at a limit of Claude. {text}");
                lines.push(Event::Limit { text, resets: resets(&hook.transcript_path) });
            }
            lines
        }
        "Notification" if hook.notification_type.as_deref() == Some("auth_success") => {
            vec![login("Signed in", Tone::Ok)]
        }
        _ => return vec![],
    };
    if let Some(connected) = connected {
        lines.push(remote_state(run.remote, connected, start));
    }
    lines.push(controls(if refused { &["sign_in"] } else { &[] }));
    lines
}

/// When the limit resets, from the line of the refused request. The hook gets only Claude's sentence.
fn resets(transcript: &Path) -> Option<u64> {
    let text = String::from_utf8_lossy(&fs::read(transcript).ok()?).into_owned();
    let line = text.lines().rev().find(|line| line.contains("\"isApiErrorMessage\""))?;
    let line: Value = serde_json::from_str(line).ok()?;
    // A time that passed is of an earlier limit.
    line["quotaLimits"]["resetsAt"].as_u64().filter(|resets| *resets > items::now())
}

/// Claude tells only its hooks if Remote Control is connected, so this is as old as the last turn.
fn remote_state(on: bool, connected: bool, start: bool) -> Event {
    let (text, tone) = match (connected, on) {
        (true, _) => ("Connected at the last check", Tone::Ok),
        (false, true) if start => ("Turned on, not checked yet", Tone::Unknown),
        (false, true) => ("Not connected at the last check", Tone::Attention),
        (false, false) if start => ("Not checked yet", Tone::Unknown),
        (false, false) => ("Off at the last check", Tone::Off),
    };
    remote_signal(on, text, tone)
}

/// The switch stands where the user put it, and the tone says what Claude does.
fn remote_signal(on: bool, text: &str, tone: Tone) -> Event {
    Event::Signal {
        id: "remote_control".into(),
        label: "Remote Control".into(),
        text: Some(text.into()),
        tone,
        switch: Some(Switch { on, control: if on { "remote_off" } else { "remote_on" }.into() }),
    }
}

fn login(text: &str, tone: Tone) -> Event {
    signal("login", "Login", text, tone)
}

fn signal(id: &str, label: &str, text: &str, tone: Tone) -> Event {
    Event::Signal { id: id.into(), label: label.into(), text: Some(text.into()), tone, switch: None }
}

fn controls(ids: &[&str]) -> Event {
    Event::Controls { ids: ids.iter().map(|id| id.to_string()).collect() }
}

/// With one write, because two hooks can run at the same time.
fn append(events: &Path, lines: &[Event]) -> Result<()> {
    let mut text = String::new();
    for line in lines {
        text += &serde_json::to_string(line)?;
        text.push('\n');
    }
    let mut file = fs::OpenOptions::new().create(true).append(true).open(events)?;
    Ok(file.write_all(text.as_bytes())?)
}

fn utf8(path: &Path) -> Result<String> {
    Ok(path.to_str().with_context(|| format!("{} is not UTF-8", path.display()))?.to_string())
}
