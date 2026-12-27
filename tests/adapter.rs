//! The program of the addon against a fake `claude`, without an account.
//! The fake is a shell script, which Windows does not run as `claude`.
#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    env, fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

const PROGRAM: &str = env!("CARGO_BIN_EXE_sw8shop-claude");

/// What the installed one does in `auth login`, with the code "good#1" and without a browser.
const LOGIN: &str = r##"#!/bin/sh
if [ "$2" = status ]; then
    [ -e "$HOME/signed-in" ] && echo '{"loggedIn":true,"email":"me@example.com"}'
    exit
fi
echo 'Opening browser to sign in…'
open 'https://claude.com/here'
printf "If the browser didn't open, visit:\n$([ -e "$HOME/odd" ] && echo https://claude.ai.example/x || echo https://claude.ai/code)\nPaste code here if prompted > "
echo $$ > "$HOME/pid"
while read -r code; do
    case $code in
        good#1) touch "$HOME/signed-in"; echo 'Login successful.'; exit 0 ;;
        locked#1) echo 'Your new credentials could not be saved to the macOS Keychain'; exit 0 ;;
        *#*) echo "Couldn't log in: $code https://claude.ai/code" >&2; exit 1 ;;
        *) echo "That doesn't look like the full code: $code" >&2 ;;
    esac
done
"##;

/// One computer: a home with a Claude that is signed in while the file `signed-in` exists.
struct Computer(PathBuf);

impl Drop for Computer {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Computer {
    fn new() -> Computer {
        let home = env::temp_dir().canonicalize().unwrap().join(format!("sw8-claude-{}", Uuid::new_v4()));
        fs::create_dir_all(home.join("bin")).unwrap();
        fs::write(home.join("signed-in"), "").unwrap();
        let claude = home.join("bin/claude");
        fs::write(&claude, "#!/bin/sh\n[ \"$*\" = 'auth status' ] && [ -e \"$HOME/signed-in\" ]\n").unwrap();
        fs::set_permissions(claude, fs::Permissions::from_mode(0o755)).unwrap();
        Computer(home)
    }

    /// The program on this computer, with its input and output here.
    fn command(&self) -> Command {
        let mut command = Command::new(PROGRAM);
        command.env("HOME", &self.0).env_remove("CLAUDE_CONFIG_DIR");
        command.env("PATH", format!("{}:/usr/bin:/bin", self.0.join("bin").display()));
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        command
    }

    fn run(&self, args: &[&str], input: &Value, bridge: &str) -> Output {
        let mut command = self.command();
        command.args(args).env("CLAUDE_CODE_BRIDGE_SESSION_ID", bridge).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }

    fn project(&self, name: &str) -> PathBuf {
        let root = self.0.join(name);
        fs::create_dir_all(root.join("data")).unwrap();
        root
    }

    fn ask(root: &Path, runtime: &Path) -> Value {
        json!({
            "contract": 1, "project": { "id": Uuid::nil(), "name": "shop", "root": root },
            "folder": root, "agent": { "id": Uuid::nil(), "name": "tester" },
            "session": null, "fork": false, "used": false, "options": {},
            "data": root.join("data"), "files": root.join("files"), "free": [["agent", "ls"]], "program": "/opt/sw8 shop/sw8shop",
            "runtime": runtime, "events": runtime.join("events"),
            "prompts": {
                "identity": "You are \"tester\" in this sw8shop project.",
                "skills": {
                    "sw8shop": "---\nname: sw8shop\n---\n",
                    "sw8shop-draft": "---\nname: sw8shop-draft\n---\n",
                },
            },
        })
    }

    fn launch(&self, root: &Path, change: Value) -> Result<Launch, (String, Vec<Value>)> {
        let runtime = self.0.join(Uuid::new_v4().to_string());
        fs::create_dir(&runtime).unwrap();
        let events = runtime.join("events");
        let mut ask = Self::ask(root, &runtime);
        ask.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        let output = self.run(&["launch"], &ask, "");
        if !output.status.success() {
            return Err((String::from_utf8(output.stderr).unwrap(), read(&events)));
        }
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        let argv = answer["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().into()).collect();
        Ok(Launch { argv, session: answer["session"].as_str().unwrap().into(), runtime, events })
    }

    /// What Claude does with one hook of the launch.
    fn hook(&self, launch: &Launch, bridge: &str, event: Value) -> Vec<Value> {
        let settings: Value = serde_json::from_str(launch.after("--settings")).unwrap();
        let name = event["hook_event_name"].as_str().unwrap();
        let hook = &settings["hooks"][name][0]["hooks"][0];
        assert_eq!(hook["command"], PROGRAM);
        let before = read(&launch.events).len();
        let args: Vec<&str> = hook["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
        let output = self.run(&args, &event, bridge);
        assert!(output.status.success() && output.stdout.is_empty(), "{output:?}");
        read(&launch.events).split_off(before)
    }

    /// Claude's own path of a conversation.
    fn transcript(&self, root: &Path, id: &str) -> PathBuf {
        let name: String =
            root.to_str().unwrap().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        self.0.join(".claude/projects").join(name).join(format!("{id}.jsonl"))
    }
}

#[derive(Debug)]
struct Launch {
    argv: Vec<String>,
    session: String,
    runtime: PathBuf,
    events: PathBuf,
}

impl Launch {
    fn after(&self, flag: &str) -> &str {
        &self.argv[self.argv.iter().position(|a| a == flag).unwrap() + 1]
    }
}

fn read(events: &Path) -> Vec<Value> {
    let text = fs::read_to_string(events).unwrap_or_default();
    text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

fn event(name: &str, id: &str, transcript: &Path) -> Value {
    json!({ "hook_event_name": name, "session_id": id, "transcript_path": transcript })
}

fn ids(lines: &[Value]) -> Vec<&str> {
    let line = lines.iter().rfind(|line| line["type"] == "controls").unwrap();
    line["ids"].as_array().unwrap().iter().map(|id| id.as_str().unwrap()).collect()
}

#[test]
fn a_conversation_moves_with_the_project_and_a_copy_is_independent() {
    let mac = Computer::new();
    let root = mac.project("one");
    let first = mac.launch(&root, json!({})).unwrap();
    let id = first.session.clone();
    assert_eq!(first.after("--session-id"), id);
    let role = fs::read_to_string(first.runtime.join("role.md")).unwrap();
    assert!(role.contains("You are \"tester\" in this sw8shop project."));
    let plugin = Path::new(first.after("--plugin-dir"));
    assert_eq!(plugin, first.runtime.join("sw8shop"));
    for name in ["sw8shop", "sw8shop-draft"] {
        let skill = fs::read_to_string(plugin.join(format!("skills/{name}/SKILL.md"))).unwrap();
        assert!(skill.starts_with(&format!("---\nname: {name}\n")));
    }
    let claude = mac.transcript(&root, &id);
    fs::write(&claude, "hello\n").unwrap();
    assert_eq!(fs::read_to_string(root.join(format!("data/transcripts/{id}.jsonl"))).unwrap(), "hello\n");
    let used = json!({ "session": id, "used": true });
    assert_eq!(mac.launch(&root, used.clone()).unwrap().after("--resume"), id);

    // Another computer gets the same conversation.
    let other = Computer::new();
    let moved = other.0.join("two");
    let copy = |to: &Path| {
        assert!(Command::new("cp").arg("-R").args([&root, to]).status().unwrap().success());
    };
    copy(&moved);
    assert_eq!(other.launch(&moved, used.clone()).unwrap().after("--resume"), id);
    assert_eq!(fs::read_to_string(other.transcript(&moved, &id)).unwrap(), "hello\n");

    // A copy on the same one continues under its own id.
    let twin = mac.0.join("twin");
    copy(&twin);
    let fork = mac.launch(&twin, json!({ "session": id, "used": true, "fork": true })).unwrap();
    assert!(fork.argv.contains(&"--fork-session".into()) && fork.session != id);
    assert_eq!(fork.after("--session-id"), fork.session);
    // The fork takes a copy of its own, so what the original writes later is not a part of it.
    let taken = Path::new(fork.after("--resume"));
    assert!(taken.starts_with(&twin) && !taken.ends_with(format!("{id}.jsonl")));
    assert_eq!(fs::read_to_string(taken).unwrap(), "hello\n");

    // A lost one never opens blank.
    fs::remove_file(root.join(format!("data/transcripts/{id}.jsonl"))).unwrap();
    let (error, lines) = mac.launch(&root, used).unwrap_err();
    assert!(error.contains("is missing") && lines.contains(&json!({ "type": "conversation_missing" })));
}

#[test]
fn conversations_that_claude_starts_itself_come_into_the_project() {
    let mac = Computer::new();
    let root = mac.project("one");
    let launch = mac.launch(&root, json!({})).unwrap();
    let old = launch.session.clone();
    let start = |id: &str, source: &str| {
        let mut start = event("SessionStart", id, &mac.transcript(&root, id));
        start["source"] = json!(source);
        mac.hook(&launch, "", start)
    };

    // `/clear` writes a file before the hook runs, and Claude can have it open.
    let new = Uuid::new_v4().to_string();
    let mut open = fs::File::create(mac.transcript(&root, &new)).unwrap();
    assert_eq!(start(&new, "clear")[0], json!({ "type": "session", "id": new, "from": null }));
    open.write_all(b"new\n").unwrap();
    assert_eq!(fs::read_to_string(root.join(format!("data/transcripts/{new}.jsonl"))).unwrap(), "new\n");

    // Claude's own copy for another account says what it continues.
    let copy = Uuid::new_v4().to_string();
    assert_eq!(start(&copy, "fork")[0]["from"], json!(old));
    // Nobody sent a message, so nothing is lost. After a message something is.
    let again = json!({ "session": copy, "used": true });
    assert_eq!(mac.launch(&root, again.clone()).unwrap().after("--session-id"), copy);
    assert_eq!(
        mac.hook(&launch, "", event("UserPromptSubmit", &copy, &mac.transcript(&root, &copy))),
        [json!({ "type": "turn", "state": "started" })]
    );
    assert!(mac.launch(&root, again).is_err());
}

#[test]
fn conversations_of_the_user_stay_as_they_are() {
    let mac = Computer::new();
    let root = mac.project("one");
    let launch = mac.launch(&root, json!({})).unwrap();
    let refused = |id: &str| {
        let (error, _) = mac.launch(&root, json!({ "session": id, "used": true })).unwrap_err();
        assert!(error.contains("is not from this project"), "{error}");
    };
    let ours = |id: &str| root.join(format!("data/transcripts/{id}.jsonl"));

    // A file, also when the project has one with the same id.
    let id = Uuid::new_v4().to_string();
    let file = mac.transcript(&root, &id);
    fs::write(&file, "private\n").unwrap();
    refused(&id);
    assert!(!ours(&id).exists());
    fs::write(ours(&id), "claimed\n").unwrap();
    refused(&id);
    assert!(!file.is_symlink() && !file.with_extension("").exists());
    assert_eq!(fs::read_to_string(&file).unwrap(), "private\n");

    // Only the folder of a conversation.
    let id = Uuid::new_v4().to_string();
    let folder = mac.transcript(&root, &id).with_extension("");
    fs::create_dir(&folder).unwrap();
    refused(&id);
    assert!(!folder.is_symlink() && !mac.transcript(&root, &id).is_symlink());

    // A link, also to a disk that is not there now.
    let id = Uuid::new_v4().to_string();
    let link = mac.transcript(&root, &id);
    symlink("/Volumes/away/x.jsonl", &link).unwrap();
    refused(&id);
    assert_eq!(fs::read_link(&link).unwrap(), Path::new("/Volumes/away/x.jsonl"));

    // The user opens one of their own in the running Claude. A wrong source changes nothing.
    let id = Uuid::new_v4().to_string();
    let file = mac.transcript(&root, &id);
    fs::write(&file, "private\n").unwrap();
    let old = SystemTime::now() - Duration::from_secs(3600);
    fs::File::options().write(true).open(&file).unwrap().set_modified(old).unwrap();
    for source in ["resume", "clear"] {
        let mut start = event("SessionStart", &id, &file);
        start["source"] = json!(source);
        let settings: Value = serde_json::from_str(launch.after("--settings")).unwrap();
        let run = settings["hooks"]["Stop"][0]["hooks"][0]["args"][1].as_str().unwrap();
        let before = read(&launch.events).len();
        mac.run(&["hook", run], &start, "");
        let lines = read(&launch.events).split_off(before);
        assert!(lines.iter().all(|line| line["type"] != "session"), "{lines:?}");
        assert_eq!((&lines[0]["id"], &lines[0]["tone"]), (&json!("conversation"), &json!("attention")));
        assert!(!file.is_symlink() && !ours(&id).exists());
    }
}

#[test]
fn login_and_remote_control_are_told_apart() {
    let mac = Computer::new();
    let root = mac.project("one");
    let launch = mac.launch(&root, json!({ "options": { "remote_control": "on" } })).unwrap();
    let last = ["--no-chrome", "--name=shop/tester", "--remote-control"].map(String::from);
    assert!(launch.argv.ends_with(&last));
    assert_eq!(ids(&read(&launch.events)), ["first_run"]);
    let claude = mac.transcript(&root, &launch.session);
    let stop = event("Stop", &launch.session, &claude);
    let tone = |lines: &[Value], id: &str| {
        lines.iter().rfind(|line| line["id"] == id).map(|line| line["tone"].as_str().unwrap().to_string())
    };
    let lines = mac.hook(&launch, "bridge", stop.clone());
    assert_eq!(lines[0], json!({ "type": "turn", "state": "ended" }));
    assert_eq!(tone(&lines, "remote_control").unwrap(), "ok");
    let remote = lines.iter().find(|line| line["id"] == "remote_control").unwrap();
    assert_eq!(remote["switch"], json!({ "on": true, "control": "remote_off" }));
    assert!(ids(&lines).is_empty());
    assert_eq!(tone(&mac.hook(&launch, "", stop.clone()), "remote_control").unwrap(), "attention");
    let mut failure = event("StopFailure", &launch.session, &claude);
    // A subagent at a limit, while the main turn goes on or after it ended well.
    failure["agent_id"] = json!("a1");
    failure["error"] = json!("rate_limit");
    failure["last_assistant_message"] = json!("You've hit your limit");
    assert!(mac.hook(&launch, "", failure.clone()).is_empty());
    failure.as_object_mut().unwrap().remove("agent_id");
    let lines = mac.hook(&launch, "", failure.clone());
    assert!(lines.iter().any(|line| line["type"] == "limit"));
    failure["error"] = json!("authentication_failed");
    let lines = mac.hook(&launch, "", failure);
    assert_eq!(tone(&lines, "login").unwrap(), "attention");
    assert_eq!(ids(&lines), ["sign_in"]);

    // In a terminal the switch starts Claude again. A chat tells its running Claude, whose hooks then say
    // nothing about Remote Control.
    let control = |id: &str| -> Value {
        let output = mac.run(&["control", id], &Computer::ask(&root, &launch.runtime), "");
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let off = control("remote_off");
    assert_eq!((&off["options"], &off["restart"]), (&json!({ "remote_control": "off" }), &json!(true)));
    fs::write(launch.runtime.join("chat"), "").unwrap();
    let off = control("remote_off");
    assert_eq!((&off["options"], &off["restart"]), (&json!({ "remote_control": "off" }), &json!(false)));
    assert_eq!(fs::read_to_string(launch.runtime.join("remote")).unwrap(), "false");
    assert_eq!(tone(&mac.hook(&launch, "", stop), "remote_control"), None);

    // Off also without the option, whatever the user's own setting of Claude says.
    for options in [json!({ "remote_control": "off" }), json!({})] {
        let off = mac.launch(&root, json!({ "options": options })).unwrap();
        assert!(off.after("--settings").contains(r#""remoteControlAtStartup":false"#));
        let settings: Value = serde_json::from_str(off.after("--settings")).unwrap();
        assert_eq!(settings["autoMemoryDirectory"], root.join("data/memory").to_str().unwrap());
        assert!(root.join("data/memory").is_dir());
        assert!(off.argv.contains(&"--name=shop/tester".into()));
        assert!(!off.argv.iter().any(|a| a.starts_with("--remote-control")));
    }

    fs::remove_file(mac.0.join("signed-in")).unwrap();
    let (error, lines) = mac.launch(&root, json!({})).unwrap_err();
    assert!(error.contains("not signed in"));
    assert!(!lines.contains(&json!({ "type": "conversation_missing" })));
    assert_eq!(ids(&lines), ["sign_in"]);
}

#[test]
fn a_draft_starts_its_setup_agent_with_its_choices() {
    let mac = Computer::new();
    let root = mac.project("draft");
    let addons = json!([
        { "id": "notes", "name": "Notes", "description": "Plans in Markdown." },
        { "id": "plain", "name": "Plain", "description": null },
    ]);
    let draft = |effort: &str| {
        let agent =
            json!({ "id": Uuid::nil(), "name": "setup", "model": "claude-fable-5-2", "effort": effort });
        json!({ "agent": agent, "draft": { "title": "Invoices", "addons": addons } })
    };
    let first = mac.launch(&root, draft("xhigh")).unwrap();
    assert!(
        ["--model=claude-fable-5-2", "--effort=xhigh"]
            .iter()
            .all(|flag| first.argv.contains(&flag.to_string()))
    );
    assert!(first.argv.ends_with(&["--name=Invoices".into()]));
    let role = fs::read_to_string(first.runtime.join("role.md")).unwrap();
    assert!(
        role.starts_with("You are the setup agent of sw8shop")
            && role.contains("\n- notes: Notes. Plans in Markdown.\n- plain: Plain\n")
    );
    assert!(!role.contains("{addons}") && !role.contains("tester"));

    // The conversation stays in Claude's own folder, so the user's history keeps it after the draft.
    let id = first.session.clone();
    let claude = mac.transcript(&root, &id);
    assert!(
        claude.symlink_metadata().is_err() && !root.join(format!("data/transcripts/{id}.jsonl")).exists()
    );
    let mut start = event("SessionStart", &id, &claude);
    start["source"] = json!("startup");
    assert_eq!(mac.hook(&first, "", start)[0]["type"], "session");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::write(&claude, "hello\n").unwrap();
    mac.hook(&first, "", event("UserPromptSubmit", &id, &claude));
    let mut used = draft("max");
    used.as_object_mut().unwrap().extend([("session".into(), json!(id)), ("used".into(), json!(true))]);
    let again = mac.launch(&root, used.clone()).unwrap();
    assert_eq!(again.after("--resume"), id);
    assert!(claude.symlink_metadata().unwrap().is_file());
    fs::remove_file(&claude).unwrap();
    let (error, lines) = mac.launch(&root, used).unwrap_err();
    assert!(error.contains("is missing") && lines.contains(&json!({ "type": "conversation_missing" })));

    let mut on = draft("max");
    on["options"] = json!({ "remote_control": "on" });
    assert!(mac.launch(&root, on).unwrap().argv.ends_with(&["--remote-control".into()]));
    assert!(mac.launch(&root, draft("very high")).unwrap_err().0.contains("no effort \"very high\""));
    let defaults = json!({ "draft": { "title": "Invoices", "addons": [] } });
    let defaults = mac.launch(&root, defaults).unwrap();
    assert!(!defaults.argv.iter().any(|a| a.starts_with("--model") || a.starts_with("--effort")));
    assert!(defaults.argv.contains(&"--permission-mode=auto".to_string()));

    // Every agent gets its own choice, and a model that starts like a flag stays a model.
    let agent = json!({
        "agent": { "id": Uuid::nil(), "name": "tester", "model": "-x", "effort": "low" },
        "options": { "permission": "plan" },
    });
    let plain = mac.launch(&mac.project("plain"), agent).unwrap();
    assert!(
        ["--model=-x", "--effort=low", "--permission-mode=plan"]
            .iter()
            .all(|flag| plain.argv.contains(&flag.to_string()))
    );
}

#[test]
fn plan_check_gives_the_choices_or_the_problem() {
    let mac = Computer::new();
    let check = || -> Value {
        serde_json::from_slice(&mac.run(&["plan", "check"], &json!({ "contract": 2 }), "").stdout).unwrap()
    };
    let choices = check();
    assert_eq!((&choices["setup"], &choices["problem"]), (&json!(false), &Value::Null));
    let models = choices["models"].as_array().unwrap();
    assert!(!models.is_empty() && !choices["efforts"].as_array().unwrap().is_empty());
    assert!(models.iter().all(|model| model["efforts"] == choices["efforts"]));
    fs::remove_file(mac.0.join("signed-in")).unwrap();
    assert!(check()["problem"].as_str().unwrap().contains("not signed in"));
    assert_eq!(check()["setup"], true);
    fs::remove_file(mac.0.join("bin/claude")).unwrap();
    assert!(check()["problem"].as_str().unwrap().contains("not installed"));
}

/// The program behind the page of this addon, as the daemon runs it.
struct Page {
    child: std::process::Child,
    states: std::sync::mpsc::Receiver<Value>,
}

impl Page {
    fn open(mac: &Computer, local: bool) -> Page {
        let folder = mac.0.join(Uuid::new_v4().to_string());
        fs::create_dir(&folder).unwrap();
        let mut child = mac.command().arg("setup").current_dir(folder).spawn().unwrap();
        let lines = std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().unwrap()));
        let (send, states) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            lines.map_while(Result::ok).for_each(|line| drop(send.send(serde_json::from_str(&line).unwrap())))
        });
        let mut page = Page { child, states };
        page.send(json!({ "contract": 1, "local": local }));
        page
    }

    fn send(&mut self, line: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{line}").unwrap();
    }

    fn until(&self, text: &str) -> Value {
        loop {
            let state = self.states.recv_timeout(Duration::from_secs(30)).expect(text);
            // What the CLI repeats never comes into a text.
            let shown = state["text"].as_str().unwrap();
            assert!(!shown.contains("secret") && !shown.contains("https://"), "{shown}");
            if shown.contains(text) {
                return state;
            }
        }
    }
}

#[test]
fn the_user_signs_in_from_the_page() {
    let mac = Computer::new();
    fs::write(mac.0.join("bin/claude"), LOGIN).unwrap();
    fs::remove_file(mac.0.join("signed-in")).unwrap();
    let button = |id: &str| json!({ "button": id });
    let code = |text: &str| json!({ "input": "code", "text": text });

    let mut page = Page::open(&mac, false);
    assert_eq!(page.until("is not signed in")["buttons"][0]["id"], "sign_in");
    assert!(!mac.0.join("pid").exists());
    // The fake browser of the other computer is not there, so only the address comes.
    page.send(button("sign_in"));
    let state = page.until("paste it here");
    assert_eq!(
        (&state["link"]["url"], &state["input"]["id"]),
        (&json!("https://claude.ai/code"), &json!("code"))
    );
    // A line break would reach Claude as a second answer.
    page.send(code("good#1\nbad#1"));
    assert!(page.until("not the whole code")["input"].is_object());
    page.send(code("half-secret"));
    assert!(page.until("not the whole code")["input"].is_object());
    page.send(code("bad#secret"));
    assert_eq!(page.until("could not sign in")["buttons"][0]["id"], "sign_in");
    page.send(button("sign_in"));
    page.until("paste it here");
    page.send(code("locked#1"));
    page.until("login keychain");

    // Only an address of the official login becomes a link.
    fs::write(mac.0.join("odd"), "").unwrap();
    page.send(button("sign_in"));
    assert!(page.until("does not know")["link"].is_null());
    fs::remove_file(mac.0.join("odd")).unwrap();

    // Cancel ends Claude.
    page.send(button("sign_in"));
    page.until("paste it here");
    let pid = fs::read_to_string(mac.0.join("pid")).unwrap();
    page.send(button("cancel"));
    page.until("is not signed in");
    assert!(!Command::new("/bin/kill").args(["-0", pid.trim()]).status().unwrap().success());

    page.send(button("sign_in"));
    page.until("paste it here");
    page.send(code(" good#1 "));
    assert_eq!(page.until("signed in as me@example.com")["tone"], "ok");
    drop(page.child.stdin.take());
    assert!(page.child.wait().unwrap().success());

    // At the same computer the browser gives the login back, and no code is needed.
    let mut page = Page::open(&mac, true);
    page.until("signed in as");
    page.send(button("sign_in"));
    let state = page.until("goes on by itself");
    assert_eq!((&state["link"]["url"], &state["input"]), (&json!("https://claude.com/here"), &Value::Null));
    drop(page.child.stdin.take());
    assert!(page.child.wait().unwrap().success());
}

#[test]
fn a_folder_that_sw8shop_made_is_trusted_for_claude() {
    let mac = Computer::new();
    let root = mac.project("fresh");
    let config = mac.0.join(".claude.json");
    let before = json!({ "theme": "dark", "oauthAccount": { "id": 1 }, "projects": { "/other": { "allowedTools": [] } } });
    fs::write(&config, before.to_string()).unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();

    mac.launch(&root, json!({})).unwrap();
    assert_eq!(fs::read_to_string(&config).unwrap(), before.to_string());

    // Claude holds its lock for a moment; the addon waits for it.
    let lock = mac.0.join(".claude.json.lock");
    fs::create_dir(&lock).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        fs::remove_dir(lock).unwrap();
    });
    // Only the first launch gets new_folder, so the trust stays also when that launch fails.
    fs::remove_file(mac.0.join("signed-in")).unwrap();
    assert!(mac.launch(&root, json!({ "new_folder": true })).is_err());
    fs::write(mac.0.join("signed-in"), "").unwrap();
    release.join().unwrap();
    let after: Value = serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    let mut expected = before.clone();
    expected["projects"][root.to_str().unwrap()] = json!({ "hasTrustDialogAccepted": true });
    assert_eq!(after, expected);
    assert_eq!(fs::metadata(&config).unwrap().permissions().mode() & 0o777, 0o600);
    let left: Vec<_> = fs::read_dir(&mac.0).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(!left.iter().any(|name| name.to_string_lossy().starts_with(".claude.json.")), "{left:?}");

    // A link anywhere on the way makes it another folder than the one sw8shop made.
    symlink(mac.project("made"), mac.0.join("link")).unwrap();
    symlink(&mac.0, mac.0.join("via")).unwrap();
    for changed in [mac.0.join("link"), mac.0.join("via/made")] {
        let _ = mac.launch(&changed, json!({ "new_folder": true }));
        assert_eq!(serde_json::from_str::<Value>(&fs::read_to_string(&config).unwrap()).unwrap(), after);
    }

    // Each start of a draft's setup agent trusts the draft's folder, also after a restart of the daemon.
    let draft = mac.project("draft");
    let setup = json!({ "draft": { "title": "Invoices", "addons": [] } });
    mac.launch(&draft, setup.clone()).unwrap();
    mac.launch(&draft, setup).unwrap();
    let mut after = after;
    after["projects"][draft.to_str().unwrap()] = json!({ "hasTrustDialogAccepted": true });
    assert_eq!(serde_json::from_str::<Value>(&fs::read_to_string(&config).unwrap()).unwrap(), after);

    // With Claude's old config file the addon does not know which one Claude reads.
    fs::create_dir_all(mac.0.join(".claude")).unwrap();
    fs::write(mac.0.join(".claude/.config.json"), "{}").unwrap();
    let other = mac.project("other");
    mac.launch(&other, json!({ "new_folder": true })).unwrap();
    let last: Value = serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(last, after);
}

#[test]
fn an_old_conversation_comes_into_the_project_as_a_copy() {
    let mac = Computer::new();
    let root = mac.project("shop");
    let tree = root.join("work/one");
    fs::create_dir_all(&tree).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(tree.join(".git"), format!("gitdir: {}/.git/worktrees/one\n", root.display())).unwrap();
    let kept = root.join(".git/worktrees/one");
    fs::create_dir_all(&kept).unwrap();
    fs::write(kept.join("gitdir"), format!("{}\n", tree.join(".git").display())).unwrap();
    let kept = |folder: &Path| {
        let kept = mac.transcript(folder, "").parent().unwrap().to_path_buf();
        fs::create_dir_all(&kept).unwrap();
        kept
    };
    let write = |folder: &Path, lines: &[Value]| {
        let file = kept(folder).join(format!("{}.jsonl", Uuid::new_v4()));
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        fs::write(&file, text).unwrap();
        file
    };
    let user = |cwd: &Path, text: &str| json!({ "type": "user", "uuid": "u", "cwd": cwd, "timestamp": "2026-12-20T10:00:00Z", "message": { "content": text } });
    let answer = |model: &str, time: &str| json!({ "type": "assistant", "effort": "low", "timestamp": time, "message": { "id": "m", "model": model, "content": [] } });
    let old =
        write(&root, &[user(&root, "Fix the\ncart"), answer("claude-haiku-5-5", "2026-12-20T11:00:00Z")]);
    let title = json!({ "type": "ai-title", "aiTitle": "Checkout" });
    let new = [
        user(&tree, "Hi"),
        title,
        answer("claude-opus-5-5", "2026-12-21T10:00:00Z"),
        answer("<synthetic>", "2026-12-21T10:00:01Z"),
    ];
    let new = write(&tree, &new);
    // A neighbour with the same start, an empty one, and one of a sw8shop project.
    let next = mac.project("shop-next");
    write(&next, &[user(&next, "Not here")]);
    write(&root, &[json!({ "type": "system", "cwd": root })]);
    symlink(&old, kept(&root).join(format!("{}.jsonl", Uuid::new_v4()))).unwrap();
    // The first runs, and the second was killed: this process is not as old.
    let id = |file: &Path| file.file_stem().unwrap().to_str().unwrap().to_string();
    let me = std::process::id();
    let ps = ["-o", "lstart=", "-p", &me.to_string()];
    let start = Command::new("/bin/ps").args(ps).envs([("LC_ALL", "C"), ("TZ", "UTC")]).output().unwrap();
    fs::create_dir_all(mac.0.join(".claude/sessions")).unwrap();
    for (file, start) in
        [(&old, String::from_utf8(start.stdout).unwrap().trim()), (&new, "Mon Dec 1 10:00:00 2025")]
    {
        let session = json!({ "pid": me, "sessionId": id(file), "procStart": start });
        fs::write(mac.0.join(format!(".claude/sessions/{}.json", id(file))), session.to_string()).unwrap();
    }

    let run = |verb: &str, input: Value| -> Value {
        let output = mac.run(&[verb], &input, "");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let list = run("history", json!({ "contract": 1, "folder": root }));
    let list = list["conversations"].as_array().unwrap();
    let line = |i: usize, key: &str| list[i][key].clone();
    assert_eq!(list.len(), 2);
    assert_eq!([line(0, "id"), line(1, "id")], [id(&new), id(&old)]);
    assert_eq!([line(0, "title"), line(1, "title")], ["Checkout", "Fix the cart"]);
    assert_eq!([line(0, "model"), line(1, "effort")], ["claude-opus-5-5", "low"]);
    assert_eq!(line(0, "folder"), json!(tree));
    assert_eq!([line(0, "running"), line(1, "running")], [false, true]);

    // The worktree has the memory of the repository. What the project has there stays.
    let memory = kept(&root).join("memory");
    fs::create_dir_all(&memory).unwrap();
    fs::write(memory.join("a.md"), "theirs").unwrap();
    fs::write(memory.join("b.md"), "theirs").unwrap();
    let data = root.join("data");
    fs::create_dir_all(data.join("memory")).unwrap();
    fs::write(data.join("memory/a.md"), "ours").unwrap();
    let more = new.with_extension("").join("subagents");
    fs::create_dir_all(&more).unwrap();
    fs::write(more.join("agent-1.jsonl"), "{}\n").unwrap();
    symlink("/etc/hosts", more.join("link")).unwrap();
    let ask = json!({ "contract": 1, "folder": root, "session": id(&new), "data": data });
    let copy = data.join("transcripts").join(new.file_name().unwrap());
    let whole = fs::read_to_string(&new).unwrap();
    run("import", ask.clone());
    // The original went on, and Claude is in the middle of a line.
    fs::write(&new, format!("{whole}{{}}\n{{\"type")).unwrap();
    assert_eq!(run("import", ask)["conversation"]["id"], json!(id(&new)));
    assert_eq!(fs::read_to_string(&copy).unwrap(), format!("{whole}{{}}\n"));
    assert!(fs::read_to_string(&new).unwrap().ends_with("{\"type"));
    let more = copy.with_extension("").join("subagents");
    assert!(more.join("agent-1.jsonl").is_file() && more.join("link").symlink_metadata().is_err());
    assert_eq!(fs::read_to_string(data.join("memory/a.md")).unwrap(), "ours");
    assert_eq!(fs::read_to_string(data.join("memory/b.md")).unwrap(), "theirs");
    assert_eq!(fs::read_dir(data.join("transcripts")).unwrap().count(), 2);

    let mut start = Computer::ask(&root, &root.join("runtime"));
    fs::create_dir_all(root.join("runtime")).unwrap();
    for (key, value) in [("session", json!(id(&new))), ("fork", json!(true)), ("used", json!(true))] {
        start[key] = value;
    }
    let launch = run("launch", start.clone());
    let forks = |argv: &Value| {
        let args: Vec<_> = argv.as_array().unwrap().iter().map(|one| one.as_str().unwrap()).collect();
        let taken = args[args.iter().position(|one| *one == "--resume").unwrap() + 1];
        assert!(args.contains(&"--fork-session") && taken != copy.to_str().unwrap(), "{args:?}");
        assert_eq!(fs::read_to_string(taken).unwrap(), fs::read_to_string(&copy).unwrap());
    };
    forks(&launch["argv"]);
    // Until its first message a fork has no transcript. It still opens the old one after a restart, and
    // its chat shows that.
    start["session"] = launch["session"].clone();
    start["fork"] = json!(false);
    let again = run("launch", start.clone());
    assert_eq!(again["session"], launch["session"]);
    forks(&again["argv"]);
    let claude = "#!/bin/sh\n[ \"$*\" = 'auth status' ] || cat > /dev/null\n";
    fs::write(mac.0.join("bin/claude"), claude).unwrap();
    let trusted = json!({ "projects": { root.to_str().unwrap(): { "hasTrustDialogAccepted": true } } });
    fs::write(mac.0.join(".claude.json"), trusted.to_string()).unwrap();
    let mut chat = mac.command().arg("chat").spawn().unwrap();
    let history = json!({ "type": "history", "before": null, "count": 20 });
    write!(chat.stdin.take().unwrap(), "{start}\n{history}\n").unwrap();
    let said = String::from_utf8(chat.wait_with_output().unwrap().stdout).unwrap();
    let said: Vec<Value> = said.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let page = said.iter().find(|line| line["type"] == "history").unwrap();
    assert_eq!(page["items"][0]["text"], "Hi");
}

#[test]
fn claude_updates_itself_and_each_start_says_its_version() {
    let mac = Computer::new();
    let home = &mac.0;
    let versions = home.join(".local/share/claude/versions");
    fs::create_dir_all(&versions).unwrap();
    let fake = r#"#!/bin/sh
case "$*" in
    'auth status') ;;
    --version) echo "$(cat "$HOME/version") (Claude Code)" ;;
    update) [ -e "$HOME/offline" ] && { echo 'Checking'; echo 'Try again in a moment' >&2; exit 1; }
        echo 2.1.2 > "$HOME/version" ;;
esac
"#;
    fs::write(versions.join("2.1.1"), fake).unwrap();
    fs::set_permissions(versions.join("2.1.1"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_file(home.join("bin/claude")).unwrap();
    std::os::unix::fs::symlink(versions.join("2.1.1"), home.join("bin/claude")).unwrap();
    fs::write(home.join("version"), "2.1.1").unwrap();
    // So the check asks nobody.
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(home.join(".claude/settings.json"), r#"{"env":{"DISABLE_AUTOUPDATER":"1"}}"#).unwrap();
    let update = |ask: &str| -> Value {
        let output = mac.run(&["update"], &json!({ "do": ask }), "");
        let said = String::from_utf8(output.stdout).unwrap();
        serde_json::from_str(said.lines().last().unwrap()).unwrap()
    };

    let check = update("check");
    assert_eq!((&check["title"], &check["installed"]), (&json!("Claude"), &json!("2.1.1")));
    assert_eq!((&check["newest"], &check["command"]), (&Value::Null, &Value::Null));
    fs::write(home.join("offline"), "").unwrap();
    let failed = json!({ "installed": "2.1.1", "problem": "Checking Try again in a moment" });
    assert_eq!(update("install"), failed);
    fs::remove_file(home.join("offline")).unwrap();
    assert_eq!(update("install"), json!({ "installed": "2.1.2", "problem": null }));

    let launch = mac.launch(&mac.project("one"), json!({})).unwrap();
    assert!(read(&launch.events).contains(&json!({ "type": "version", "version": "2.1.2" })));
}

#[test]
fn the_chat_of_an_agent_that_does_not_run_can_be_read() {
    let mac = Computer::new();
    // Nothing of Claude is needed for it, also no login.
    fs::remove_file(mac.0.join("bin/claude")).unwrap();
    fs::remove_file(mac.0.join("signed-in")).unwrap();
    let data = mac.0.join("data");
    fs::create_dir_all(data.join("transcripts")).unwrap();
    let id = Uuid::new_v4().to_string();
    let read = |before: Option<&str>, count: u32| -> Result<Value, String> {
        let ask = json!({ "contract": 1, "folder": "/gone", "data": data, "session": id, "before": before,
            "count": count });
        let output = mac.run(&["read"], &ask, "");
        assert!(output.stdout.len() < 1 << 20);
        match output.status.success() {
            true => Ok(serde_json::from_slice(&output.stdout).unwrap()),
            false => Err(String::from_utf8(output.stderr).unwrap()),
        }
    };
    let texts = |page: &Value| -> Vec<String> {
        page["items"].as_array().unwrap().iter().map(|i| i["text"].as_str().unwrap()[..2].into()).collect()
    };

    assert!(read(None, 9).unwrap_err().contains("is missing"));
    fs::create_dir_all(data.join("empty")).unwrap();
    fs::write(data.join("empty").join(&id), "").unwrap();
    assert_eq!(read(None, 9).unwrap(), json!({ "items": [], "more": false }));

    let said = |n: usize, long: usize| {
        let text = format!("m{n}{}", "x".repeat(long));
        json!({ "type": "user", "uuid": format!("u{n}"), "timestamp": "2026-12-18T21:12:07.310Z",
            "message": { "role": "user", "content": text } })
        .to_string()
    };
    let lines = [said(0, 0), said(1, 3 << 20), said(2, 600_000), said(3, 600_000), said(4, 0)];
    fs::write(data.join("transcripts").join(format!("{id}.jsonl")), lines.join("\n")).unwrap();
    let page = read(None, 9).unwrap();
    assert_eq!((texts(&page), &page["more"]), (vec!["m3".into(), "m4".into()], &json!(true)));
    // The one that alone is too large comes with its text cut.
    let page = read(Some("u3"), 9).unwrap();
    assert_eq!((texts(&page), &page["more"]), (vec!["m0".into(), "m1".into(), "m2".into()], &json!(false)));
    let page = read(Some("u2"), 1).unwrap();
    assert_eq!((texts(&page), &page["more"]), (vec!["m1".into()], &json!(true)));
    assert!(read(Some("other"), 9).unwrap_err().contains("no item other"));
}

#[test]
fn a_chat_starts_only_the_servers_that_the_user_allowed() {
    let mac = Computer::new();
    let claude = "#!/bin/sh\n[ \"$*\" = 'auth status' ] || { printf '%s\\n' \"$@\" > \"$HOME/argv\"; cat > /dev/null; }\n";
    fs::write(mac.0.join("bin/claude"), claude).unwrap();
    let above = mac.0.join("above");
    let root = mac.project("above/shop");
    fs::create_dir_all(root.join(".claude")).unwrap();
    fs::write(above.join(".mcp.json"), r#"{"mcpServers":{"outer":{}}}"#).unwrap();
    fs::write(root.join(".mcp.json"), "\u{feff}{\"mcpServers\":{\"new\":{},\"yes\":{},\"no\":{}}}").unwrap();
    let answers = r#"{"enabledMcpjsonServers":["yes"],"disabledMcpjsonServers":["no"]}"#;
    fs::write(root.join(".claude/settings.local.json"), answers).unwrap();
    let trust = |folder: &Path| {
        let config = json!({ "projects": { folder.to_str().unwrap(): { "hasTrustDialogAccepted": true } } });
        fs::write(mac.0.join(".claude.json"), config.to_string()).unwrap();
    };
    let chat = || {
        let runtime = mac.0.join(Uuid::new_v4().to_string());
        fs::create_dir(&runtime).unwrap();
        let _ = fs::remove_file(mac.0.join("argv"));
        let input = format!("{}\n", Computer::ask(&root, &runtime));
        let mut chat = mac.command().arg("chat").spawn().unwrap();
        chat.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let said = String::from_utf8(chat.wait_with_output().unwrap().stdout).unwrap();
        (said, fs::read_to_string(mac.0.join("argv")).unwrap_or_default())
    };
    let off = |argv: &str| {
        let settings = argv.lines().skip_while(|line| *line != "--settings").nth(1).unwrap();
        serde_json::from_str::<Value>(settings).unwrap()["disabledMcpjsonServers"].clone()
    };

    trust(&root);
    let (said, argv) = chat();
    assert_eq!(off(&argv), json!(["new", "no", "outer"]));
    assert!(said.contains("The servers: new, outer\""), "{said}");

    // Here the project itself is not trusted, so its own answers do not count.
    trust(&above);
    assert_eq!(off(&chat().1), json!(["new", "no", "outer", "yes"]));

    // A repository needs a trust of its own.
    fs::create_dir(root.join(".git")).unwrap();
    let (said, argv) = chat();
    assert!(said.contains("\"terminal\":true") && !argv.contains("stream-json"), "{said}");

    // Only a worktree that the main repository names too has its trust.
    let main = mac.0.join("main");
    let kept = main.join(".git/worktrees/shop");
    fs::create_dir_all(&kept).unwrap();
    fs::remove_dir(root.join(".git")).unwrap();
    fs::write(root.join(".git"), format!("gitdir: {}\n", kept.display())).unwrap();
    trust(&main);
    assert!(chat().0.contains("\"terminal\":true"));
    fs::write(kept.join("gitdir"), format!("{}\n", root.join(".git").display())).unwrap();
    assert_eq!(off(&chat().1), json!(["new", "no", "outer"]));

    // Claude keeps the answer about imports from outside at the main repository.
    fs::write(above.join("out.md"), "").unwrap();
    fs::write(root.join("CLAUDE.md"), "See @in.md").unwrap();
    fs::write(root.join("in.md"), "@../out.md").unwrap();
    let waits = format!("The files: {}\"", above.join("out.md").display());
    assert!(chat().0.contains(&waits));
    let answered = json!({ "hasTrustDialogAccepted": true, "hasClaudeMdExternalIncludesWarningShown": true });
    let config = json!({ "projects": { main.to_str().unwrap(): answered } });
    fs::write(mac.0.join(".claude.json"), config.to_string()).unwrap();
    assert!(!chat().0.contains("The files:"));

    trust(&root);
    fs::write(root.join(".mcp.json"), "{").unwrap();
    let (said, argv) = chat();
    assert!(said.contains("cannot read a .mcp.json") && argv.contains("--strict-mcp-config"), "{said}");
}

#[cfg(unix)]
#[test]
fn a_free_command_runs_our_program_and_any_other_asks() {
    let mac = Computer::new();
    let launch = mac.launch(&mac.project("one"), json!({})).unwrap();
    let settings: Value = serde_json::from_str(launch.after("--settings")).unwrap();
    let hook = &settings["hooks"]["PreToolUse"][0];
    assert_eq!(hook["matcher"], "Bash");
    let args = hook["hooks"][0]["args"].as_array().unwrap();
    let args: Vec<&str> = args.iter().map(|arg| arg.as_str().unwrap()).collect();
    let run = |tool: &str, line: &str| {
        let input = json!({ "command": line, "description": "Look" });
        let output = mac.run(&args, &json!({ "tool_name": tool, "tool_input": input }), "");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let said = |line: &str| run("Bash", line);
    let free: Value = serde_json::from_str(&said("sw8shop agent ls --json")).unwrap();
    let input = json!({ "command": "'/opt/sw8 shop/sw8shop' agent ls --json", "description": "Look" });
    let free = &free["hookSpecificOutput"];
    assert_eq!((&free["permissionDecision"], &free["updatedInput"]), (&json!("allow"), &input));
    assert_eq!(said("sw8shop agent ls; touch x") + &said("sw8shop project off") + &said("ls"), "");

    // Claude would not find the user's PowerShell rule for the new line.
    fs::create_dir_all(mac.0.join(".claude")).unwrap();
    for (rule, free) in [
        ("PowerShell(SW8shop *)", false),
        ("PowerShell(sw8shop agent ls)", false),
        ("PowerShell(sw8shop agent remove *)", true),
        ("Bash(sw8shop *)", true),
    ] {
        let settings = json!({ "permissions": { "deny": [rule] } });
        fs::write(mac.0.join(".claude/settings.json"), settings.to_string()).unwrap();
        assert_eq!(!run("PowerShell", "sw8shop agent ls").is_empty(), free, "{rule}");
    }
}
