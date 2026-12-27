//! The login of Claude on this computer, for the window of sw8shop: it draws the states that this program
//! prints. The official `claude auth login` does all of it. A code of the user only passes through to it.
//! What the CLI says can repeat that code, so no text of the CLI is shown, only the addon's own.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    env, fs,
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    thread,
    time::{Duration, Instant},
};
use sw8_contract::{
    agent::Tone,
    setup::{Control, Hello, SetupAnswer, SetupInput, SetupLink, SetupState},
};

/// Claude opens the browser with `open`, but that would be the screen of this computer. It only notes the
/// address, and the window opens it in front of the user.
#[cfg(unix)]
const OPEN: &str = "#!/bin/sh\nprintf '%s' \"$1\" > \"${0%/*}/opened.new\" && mv \"${0%/*}/opened.new\" \"${0%/*}/opened\"\n";

/// Of the official login, the one with a code and the one for the browser of this computer. The window
/// opens the address in front of the user, so no other text of the CLI becomes a link.
const OFFICIAL: [&str; 2] = ["https://claude.ai/", "https://claude.com/"];

/// The buttons of the page.
const SIGN_IN: (&str, &str) = ("sign_in", "Sign in");
const CHECK: (&str, &str) = ("check", "Check again");
const CANCEL: (&str, &str) = ("cancel", "Cancel");

const NOT_WHOLE: &str = "That was not the whole code. Copy all of it, including the # in the middle.";
const NOT_ACCEPTED: &str = "Claude Code did not accept the code. Copy it again from the browser.";
const REFUSED: &str = "Claude Code could not sign in. Start again and use the code of the new page. Also check \
    that this computer is online.";
const UNKNOWN_ADDRESS: &str = "Claude Code gave a sign-in address that this addon does not know. Update the \
    addon, then try again.";
const NOT_KEPT: &str = "Claude Code ended the sign-in, but it could not keep the login. If the login keychain \
    of this computer is locked, unlock it there and try again.";

#[derive(Clone, Copy, PartialEq)]
pub enum Login {
    SignedIn,
    SignedOut,
    /// This CLI gave no clear answer.
    Unknown,
    NotInstalled,
}

pub struct Status {
    pub login: Login,
    account: Option<String>,
}

pub fn status() -> Result<Status> {
    let mut command = Command::new("claude");
    command.args(["auth", "status"]).stdin(Stdio::null()).stderr(Stdio::null());
    let output = match command.output() {
        Ok(output) => output,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(Status { login: Login::NotInstalled, account: None });
        }
        Err(e) => return Err(e).context("claude auth status"),
    };
    let login = match output.status.code() {
        Some(0) => Login::SignedIn,
        Some(1) => Login::SignedOut,
        _ => Login::Unknown,
    };
    let said: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    let account = said["email"].as_str().filter(|_| login == Login::SignedIn).map(String::from);
    Ok(Status { login, account })
}

#[derive(PartialEq)]
enum Step {
    Rest,
    Starting(Instant),
    Browser,
    Checking,
}

struct Page {
    local: bool,
    status: Status,
    step: Step,
    /// After it the browser shows a code for the user.
    address: Option<String>,
    /// After it the browser of this computer gives the login back without a code.
    here: Option<String>,
    problem: Option<&'static str>,
}

impl Page {
    fn rest(local: bool, problem: Option<&'static str>) -> Result<Page> {
        Ok(Page { local, status: status()?, step: Step::Rest, address: None, here: None, problem })
    }

    fn show(&self) -> SetupState {
        let mut state = match self.step {
            Step::Rest => self.at_rest(),
            Step::Starting(_) => state("Claude Code prepares the sign-in…", Tone::Busy, &[CANCEL]),
            Step::Checking => state("Claude Code checks the code…", Tone::Busy, &[CANCEL]),
            Step::Browser => {
                let text = match self.here {
                    Some(_) => {
                        "Open the sign-in page and approve it in your browser. Then come back, this goes on by itself."
                    }
                    None => {
                        "Open the sign-in page and approve it in your browser. Then copy the code that the browser \
                         shows and paste it here."
                    }
                };
                let mut state = state(text, Tone::Busy, &[CANCEL]);
                let url = self.here.as_ref().or(self.address.as_ref()).cloned().unwrap_or_default();
                state.link = Some(SetupLink { title: "Open the sign-in page".into(), url });
                if self.here.is_none() {
                    state.input =
                        Some(SetupInput { id: "code".into(), label: "Code from the browser".into() });
                }
                state
            }
        };
        if let Some(problem) = self.problem {
            state.text = format!("{problem}\n\n{}", state.text);
            state.tone = Tone::Attention;
        }
        state
    }

    fn at_rest(&self) -> SetupState {
        match self.status.login {
            Login::SignedIn => {
                let account = self.status.account.as_ref().map(|name| format!(" as {name}"));
                let text = format!("Claude Code is signed in{}.", account.unwrap_or_default());
                state(&text, Tone::Ok, &[("sign_in", "Sign in again")])
            }
            Login::SignedOut => state(
                "Claude Code is not signed in. You sign in with your browser, and Claude Code keeps the login on \
                 this computer.",
                Tone::Attention,
                &[SIGN_IN],
            ),
            Login::Unknown => {
                state("Claude Code did not say if it is signed in.", Tone::Unknown, &[SIGN_IN, CHECK])
            }
            Login::NotInstalled => {
                let text =
                    "Claude Code is not installed on this computer. Install it there, then check again.";
                let link = SetupLink {
                    title: "How to install it".into(),
                    url: "https://claude.com/claude-code".into(),
                };
                SetupState { link: Some(link), ..state(text, Tone::Attention, &[CHECK]) }
            }
        }
    }
}

fn state(text: &str, tone: Tone, buttons: &[(&str, &str)]) -> SetupState {
    let button =
        |(id, title): &(&str, &str)| Control { id: id.to_string(), title: title.to_string(), setup: false };
    let buttons = buttons.iter().map(button).collect();
    SetupState { text: text.into(), tone, link: None, input: None, choices: vec![], buttons }
}

/// The number is the login that it comes from. One that the user cancelled can still say something.
enum Event {
    User(SetupAnswer),
    Closed,
    Says(u32, String),
    Complains(u32, String),
    Ends(u32),
}

struct Running {
    child: Child,
    /// What its last complaint means.
    said: Option<&'static str>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Lives as long as the page is open. The current folder is empty and only for it.
pub fn page() -> Result<()> {
    let mut first = String::new();
    io::stdin().read_line(&mut first)?;
    let ask: Hello = serde_json::from_str(&first).context("the request of sw8shop")?;
    crate::known(ask.contract, 1)?;
    let (send, events) = channel();
    let answers = send.clone();
    thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            // A wrong line can be a code, so nothing repeats it.
            if let Ok(answer) = serde_json::from_str(&line) {
                let _ = answers.send(Event::User(answer));
            }
        }
        let _ = answers.send(Event::Closed);
    });
    run(ask.local, &send, &events)
}

fn run(local: bool, send: &Sender<Event>, events: &Receiver<Event>) -> Result<()> {
    let opened = env::current_dir()?.join("opened");
    let mut page = Page::rest(local, None)?;
    let (mut running, mut number) = (None::<Running>, 0);
    let mut shown = None;
    loop {
        let state = Some(page.show());
        if state != shown {
            crate::print(&state)?;
            shown = state;
        }
        let event = match events.recv_timeout(Duration::from_millis(100)) {
            Ok(event) => event,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {
                // It complained and goes on, so it asks for the code again.
                if page.step == Step::Checking
                    && let Some(said) = running.as_ref().and_then(|login| login.said)
                {
                    (page.step, page.problem) = (Step::Browser, Some(said));
                }
                if let Step::Starting(since) = page.step
                    && page.address.is_some()
                {
                    if page.local {
                        let found = fs::read_to_string(&opened).ok();
                        page.here = found.filter(|url| official(url));
                    }
                    // Without its own address for this computer the code works too.
                    if !page.local || page.here.is_some() || since.elapsed() > Duration::from_secs(3) {
                        page.step = Step::Browser;
                    }
                }
                continue;
            }
        };
        match event {
            Event::Closed => return Ok(()),
            Event::User(SetupAnswer::Button { button }) => match &*button {
                "sign_in" if running.is_none() => {
                    number += 1;
                    let _ = fs::remove_file(&opened);
                    (page.address, page.here, page.problem) = (None, None, None);
                    match login_with(number, send) {
                        Ok(child) => {
                            running = Some(Running { child, said: None });
                            page.step = Step::Starting(Instant::now());
                        }
                        Err(_) => {
                            page.problem = Some("Claude Code did not start. Check its installation there.")
                        }
                    }
                }
                "cancel" => {
                    running = None;
                    page = Page::rest(local, None)?;
                }
                "check" if running.is_none() => page = Page::rest(local, None)?,
                _ => {}
            },
            Event::User(SetupAnswer::Input { text, .. }) if page.step == Step::Browser => {
                let code = text.trim();
                // A line break would reach Claude as a second answer.
                if code.contains(['\n', '\r']) {
                    page.problem = Some(NOT_WHOLE);
                } else if let Some(Running { child: Child { stdin: Some(stdin), .. }, said, .. }) =
                    &mut running
                {
                    *said = None;
                    // If Claude is gone, its end says why.
                    let _ = stdin.write_all(format!("{code}\n").as_bytes());
                    (page.step, page.problem) = (Step::Checking, None);
                }
            }
            Event::Says(from, line) if from == number && running.is_some() => {
                let line = line.trim();
                if line.to_lowercase().contains("keychain") {
                    running.iter_mut().for_each(|login| login.said = Some(NOT_KEPT));
                } else if page.address.is_none() && official(line) {
                    page.address = Some(line.into());
                } else if page.address.is_none() && line.starts_with("http") {
                    running = None;
                    page = Page::rest(local, Some(UNKNOWN_ADDRESS))?;
                }
            }
            Event::Complains(from, line) if from == number && !line.trim().is_empty() => {
                let line = line.to_lowercase();
                let means = match () {
                    () if line.contains("keychain") => NOT_KEPT,
                    () if line.contains("full code") => NOT_WHOLE,
                    () => NOT_ACCEPTED,
                };
                running.iter_mut().for_each(|login| login.said = Some(means));
            }
            Event::Ends(from) if from == number => {
                let Some(mut login) = running.take() else { continue };
                let good = login.child.wait()?.success();
                page = Page::rest(local, None)?;
                let not_kept = login.said == Some(NOT_KEPT);
                page.problem = match (good, page.status.login) {
                    (true, Login::SignedIn) => not_kept.then_some(NOT_KEPT),
                    (true, _) => Some(NOT_KEPT),
                    (false, _) => Some(if not_kept { NOT_KEPT } else { REFUSED }),
                };
            }
            _ => {}
        }
    }
}

fn official(address: &str) -> bool {
    OFFICIAL.iter().any(|start| address.starts_with(start)) && !address.contains(char::is_whitespace)
}

fn login_with(number: u32, send: &Sender<Event>) -> Result<Child> {
    let mut command = Command::new("claude");
    command.args(["auth", "login"]);
    // Windows opens the browser with its own handler, which no program in the PATH replaces.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let folder = env::current_dir()?;
        let open = folder.join("open");
        fs::write(&open, OPEN)?;
        fs::set_permissions(&open, fs::Permissions::from_mode(0o700))?;
        let mut path = std::ffi::OsString::from(folder);
        path.push(":");
        path.push(env::var_os("PATH").unwrap_or_default());
        command.env("PATH", path);
    }
    let child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = child.context("claude auth login")?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        bail!("claude has no output");
    };
    let lines = |from: Box<dyn Read + Send>, wrap: fn(u32, String) -> Event| {
        let send = send.clone();
        thread::spawn(move || {
            for line in BufReader::new(from).lines().map_while(Result::ok) {
                let _ = send.send(wrap(number, line));
            }
            send
        })
    };
    let says = lines(Box::new(stdout), Event::Says);
    let complains = lines(Box::new(stderr), Event::Complains);
    thread::spawn(move || {
        let _ = says.join();
        if let Ok(send) = complains.join() {
            let _ = send.send(Event::Ends(number));
        }
    });
    Ok(child)
}
