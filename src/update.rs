//! `update`: which Claude Code is installed, which one is the newest, and the update itself, in the way
//! that Anthropic offers for this kind of install.

use crate::transcript::config;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use sw8_contract::agent::{CliVersion, InstallLine, Update};

const RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";
const NPM: &str = "https://registry.npmjs.org/-/package/@anthropic-ai/claude-code/dist-tags";
const BREW: &str = "https://formulae.brew.sh/api/cask";
/// Each of them turns off Claude's own updates, so the addon does not ask for a newer version either.
const NO_UPDATES: [&str; 3] =
    ["DISABLE_UPDATES", "DISABLE_AUTOUPDATER", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"];

#[derive(Debug, PartialEq)]
enum Kind {
    /// Anthropic's installer. Each version has its own file.
    Native,
    Npm,
    /// The cask. `brew` replaces the old version in place, so an update that is killed could leave none.
    Brew(String),
    Winget,
    Other,
}

impl Kind {
    /// `claude`: the file behind the command.
    fn of(claude: &Path) -> Kind {
        let parts: Vec<&str> = claude.iter().filter_map(|part| part.to_str()).collect();
        let has = |names: &[&str]| parts.windows(names.len()).any(|found| found == names);
        if let Some(at) = parts.iter().position(|part| *part == "Caskroom")
            && let Some(cask) = parts.get(at + 1)
        {
            return Kind::Brew(cask.to_string());
        }
        // On Windows the installer copies the program to its place in `.local/bin`.
        if has(&["share", "claude", "versions"]) || cfg!(windows) && has(&[".local", "bin", "claude.exe"]) {
            Kind::Native
        } else if has(&["node_modules", "@anthropic-ai"]) {
            Kind::Npm
        } else if has(&["WinGet"]) {
            Kind::Winget
        } else {
            Kind::Other
        }
    }

    /// `claude update` updates it.
    fn updates(&self) -> bool {
        matches!(self, Kind::Native | Kind::Npm)
    }

    /// What the user runs for it.
    fn command(&self) -> String {
        match self {
            Kind::Native | Kind::Other => "claude update".into(),
            Kind::Npm => "npm install -g @anthropic-ai/claude-code@latest".into(),
            Kind::Brew(cask) => format!("brew upgrade --cask {cask}"),
            Kind::Winget => "winget upgrade Anthropic.ClaudeCode".into(),
        }
    }

    /// `None`: not known, or the user turned off Claude's updates, so nobody is asked.
    fn newest(&self) -> Option<String> {
        let settings = settings();
        if turned_off(&settings) {
            return None;
        }
        let stable = settings.iter().find_map(|one| one["autoUpdatesChannel"].as_str()) == Some("stable");
        let channel = if stable { "stable" } else { "latest" };
        let version = match self {
            Kind::Npm => json_of(NPM)?[channel].as_str()?.to_string(),
            Kind::Brew(cask) => json_of(&format!("{BREW}/{cask}.json"))?["version"].as_str()?.to_string(),
            Kind::Native | Kind::Winget | Kind::Other => get(&format!("{RELEASES}/{channel}"))?,
        };
        let version = version.trim();
        version.starts_with(|c: char| c.is_ascii_digit()).then(|| version.to_string())
    }
}

pub fn run() -> Result<()> {
    match crate::request()? {
        Update::Check => crate::print(&check()),
        Update::Install => {
            crate::print(&InstallLine::Step { step: "Downloading".into() })?;
            let problem = update(installed().as_deref()).err().map(|e| format!("{e:#}"));
            crate::print(&InstallLine::Installed { installed: installed(), problem })
        }
    }
}

fn check() -> CliVersion {
    let kind = kind();
    let newest = kind.as_ref().and_then(Kind::newest);
    let command = kind.filter(|kind| !kind.updates()).map(|kind| kind.command());
    CliVersion {
        title: "Claude".into(),
        installed: installed(),
        newest,
        command,
        stops: false,
        outside: None,
    }
}

fn update(before: Option<&str>) -> Result<()> {
    let kind = kind().context("Claude Code is not installed on this computer")?;
    if !kind.updates() {
        bail!("sw8shop cannot update this install. Run: {}", kind.command());
    }
    let output = Command::new("claude")
        .arg("update")
        .stdin(Stdio::null())
        .output()
        .context("the update did not start")?;
    let Some(now) = installed() else {
        bail!("Claude does not start after the update. Run: {}", kind.command())
    };
    // Claude also updates itself, so it can be the newest already.
    let done = || Some(now.as_str()) != before || kind.newest().is_none_or(|newest| newest == now);
    if output.status.success() && done() {
        return Ok(());
    }
    let said = [output.stdout, output.stderr].concat();
    let said = String::from_utf8_lossy(&said);
    let said: Vec<&str> = said.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    bail!("{}", said[said.len().saturating_sub(3)..].join(" "))
}

/// The version of the `claude` in the PATH.
pub fn installed() -> Option<String> {
    let output = Command::new("claude").arg("--version").stdin(Stdio::null()).output().ok()?;
    let said = String::from_utf8(output.stdout).ok()?;
    said.split_whitespace().next().filter(|_| output.status.success()).map(String::from)
}

fn kind() -> Option<Kind> {
    let names: &[&str] = if cfg!(windows) { &["claude.exe", "claude.cmd"] } else { &["claude"] };
    let folders = env::var_os("PATH")?;
    let found = env::split_paths(&folders)
        .flat_map(|folder| names.iter().map(move |name| folder.join(name)))
        .find(|file| file.is_file())?;
    // npm's own starter on Windows stands beside the package.
    if found.extension().is_some_and(|end| end == "cmd") {
        return Some(Kind::Npm);
    }
    Some(Kind::of(&fs::canonicalize(found).ok()?))
}

/// The organization's settings.
pub const MANAGED: &str = if cfg!(windows) {
    r"C:\Program Files\ClaudeCode\managed-settings.json"
} else {
    "/Library/Application Support/ClaudeCode/managed-settings.json"
};

/// The organization's settings, then the user's.
pub fn settings() -> Vec<Value> {
    let user = config().map(|folder| folder.join("settings.json")).ok();
    let files = [Some(PathBuf::from(MANAGED)), user].into_iter().flatten();
    files.filter_map(|file| serde_json::from_slice(&fs::read(file).ok()?).ok()).collect()
}

/// Any value counts, as `0` also does for Claude's own switch of its traffic.
fn turned_off(settings: &[Value]) -> bool {
    let set = |name: &&str| {
        env::var_os(name).is_some_and(|value| !value.is_empty())
            || settings.iter().any(|one| one["env"][name].as_str().is_some_and(|value| !value.is_empty()))
    };
    NO_UPDATES.iter().any(set)
}

/// Says nothing about the user or the computer. `-q`: also not by the user's own curl settings.
fn get(url: &str) -> Option<String> {
    let mut curl = sw8_platform::system("curl");
    let output =
        curl.args(["-q", "-fsSL", "--max-time", "8", "-A", "curl", url]).stdin(Stdio::null()).output();
    String::from_utf8(output.ok().filter(|output| output.status.success())?.stdout).ok()
}

fn json_of(url: &str) -> Option<Value> {
    serde_json::from_str(&get(url)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_place_of_claude_tells_how_it_was_installed() {
        let of = |path: &str| Kind::of(Path::new(path));
        assert_eq!(of("/Users/a/.local/share/claude/versions/2.1.346"), Kind::Native);
        let app = "/Users/a/.local/share/claude/versions/bundles/2.1.354@b8/claude.app/Contents/MacOS/claude";
        assert_eq!(of(app), Kind::Native);
        assert_eq!(of("/opt/homebrew/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe"), Kind::Npm);
        let brew = Kind::Brew("claude-code@latest".into());
        assert_eq!(of("/opt/homebrew/Caskroom/claude-code@latest/2.1.353/claude"), brew);
        assert_eq!(brew.command(), "brew upgrade --cask claude-code@latest");
        assert_eq!(of("/usr/local/bin/claude"), Kind::Other);
    }
}
