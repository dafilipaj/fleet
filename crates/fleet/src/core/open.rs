//! `fleet open`: show a session in iTerm2. An iTerm2 tab or window that already shows it is
//! brought to the front; otherwise iTerm2 attaches to the session's tmux session through its
//! tmux integration (`tmux -CC attach`). Contract: Lookout's `docs/contracts/fleet-open.md`.
//!
//! - **Never closes anything.** No window, tab or session of iTerm2 is closed, hidden or
//!   detached, and no tmux client is detached: a scripted close of a `-CC` window kills the
//!   session it shows (C7).
//! - **Types nothing** into the session's pane and takes no session lock: it reads tmux and
//!   iTerm2, then selects or creates.
//! - **iTerm2 by bundle id**, and only once Launch Services says it's installed, so macOS never
//!   asks where it is (C4).

use std::time::{Duration, Instant};

use crate::core::backend::osa;
use crate::error::{Error, Result};

/// iTerm2's bundle id: every script addresses it by this, never by name (C4).
pub const ITERM_BUNDLE: &str = "com.googlecode.iterm2";

/// How long a new tab gets to attach (C3 step 3).
const ATTACH_WAIT: Duration = Duration::from_secs(10);
/// How often tmux is asked whether it has.
const ATTACH_POLL: Duration = Duration::from_millis(200);

/// A tmux client attached to the session's tmux session (`list-clients`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    /// Attached through iTerm2's tmux integration (`#{client_control_mode}`).
    pub control: bool,
    pub tty: String,
    pub pid: i64,
}

/// One iTerm2 session, as the listing script reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItermSession {
    pub id: String,
    pub tty: String,
    /// The `tmuxRole` variable: `client` for a window the integration draws, `gateway` for the
    /// session that runs `tmux -CC`, empty otherwise.
    pub role: String,
    /// The `pid` variable: for a `client`, the tmux pane's process (Verified 2026-10-30).
    pub pid: Option<i64>,
}

/// What C3 step 2 decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Bring this iTerm2 session to the front.
    Focus(String),
    /// iTerm2's integration is attached, but no window shows the pane.
    AlreadyAttached,
    /// Nothing in iTerm2 shows it: attach.
    Attach,
}

/// C3 step 2: a plain client in an iTerm2 session first, then the integration's window for the
/// pane, then an integration attached with no such window. Anything else (no client, clients
/// only in other apps) attaches.
pub fn pick(clients: &[Client], iterm: &[ItermSession], pane_pid: i64) -> Pick {
    let in_iterm = |tty: &str| iterm.iter().find(|s| !tty.is_empty() && s.tty == tty);
    if let Some(s) = clients
        .iter()
        .filter(|c| !c.control)
        .find_map(|c| in_iterm(&c.tty))
    {
        return Pick::Focus(s.id.clone());
    }
    if let Some(s) = iterm
        .iter()
        .find(|s| s.role == "client" && s.pid == Some(pane_pid))
    {
        return Pick::Focus(s.id.clone());
    }
    if clients
        .iter()
        .any(|c| c.control && in_iterm(&c.tty).is_some())
    {
        return Pick::AlreadyAttached;
    }
    Pick::Attach
}

/// `list-clients -F '#{client_control_mode}\t#{client_tty}\t#{client_pid}'`, line by line; a
/// line that doesn't read is skipped.
pub fn parse_clients(listing: &str) -> Vec<Client> {
    listing
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let control = f.next()?.trim() == "1";
            let tty = f.next()?.trim().to_string();
            let pid = f.next()?.trim().parse().ok()?;
            Some(Client { control, tty, pid })
        })
        .collect()
}

/// The listing script's answer: `None` when iTerm2 isn't running, else one session per line,
/// `id \t tty \t tmuxRole \t pid`.
pub fn parse_iterm_sessions(out: &str) -> Option<Vec<ItermSession>> {
    let out = out.trim_end_matches(['\n', '\r']);
    if out.trim() == NOT_RUNNING {
        return None;
    }
    Some(
        out.lines()
            .filter_map(|l| {
                let mut f = l.split('\t');
                let id = f.next()?.trim().to_string();
                if id.is_empty() {
                    return None;
                }
                // AppleScript writes an unset value as `missing value`: the integration's
                // windows have no tty, most sessions no `tmuxRole`.
                let text = |v: Option<&str>| match v.unwrap_or("").trim() {
                    "missing value" => String::new(),
                    v => v.to_string(),
                };
                let tty = text(f.next());
                let role = text(f.next());
                let pid = f.next().and_then(|p| p.trim().parse().ok());
                Some(ItermSession { id, tty, role, pid })
            })
            .collect(),
    )
}

/// What the listing script answers while iTerm2 isn't running.
const NOT_RUNNING: &str = "not running";

/// A word for a POSIX shell, single-quoted: iTerm2 splits a session's `command` as a shell
/// would.
fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// C3 step 3: the new tab's command, `<tmux> -u -S <socket> -CC attach -t =<name>`, each of the
/// three quoted. `=` makes tmux match the name exactly, never as a prefix.
pub fn attach_command(tmux: &str, socket: &str, name: &str) -> String {
    format!(
        "{} -u -S {} -CC attach -t {}",
        sq(tmux),
        sq(socket),
        sq(&format!("={name}"))
    )
}

/// `bin` as an absolute path: as is when it names one, else the first match on `PATH`. iTerm2
/// runs a session's command with its own environment, whose `PATH` may lack tmux's directory.
pub fn absolute(bin: &str) -> String {
    if bin.contains('/') {
        return bin.to_string();
    }
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|d| d.join(bin))
                .find(|p| p.is_file())
        })
        .map_or_else(|| bin.to_string(), |p| p.display().to_string())
}

/// An `osascript` failure, by kind: macOS refusing the Apple events (-1743) is `not_permitted`,
/// anything else `backend_failed`. A refusal of `FLEET_PATH_ONLY` keeps its own.
pub fn script_failure(e: Error) -> Error {
    if crate::core::tools::is_refusal(&e) {
        return e;
    }
    let msg = e.to_string();
    if msg.contains("-1743") || msg.contains("Not authorized to send Apple events") {
        Error::tagged(
            "not_permitted",
            format!(
                "macOS doesn't let this app control iTerm2 (System Settings › Privacy & Security › Automation): {msg}"
            ),
        )
    } else {
        Error::tagged("backend_failed", format!("iTerm2: {msg}"))
    }
}

/// C4: iTerm2 is installed, by its bundle id, asked of Launch Services (iTerm2 itself gets no
/// Apple event, so no prompt and no "where is" dialog).
pub fn ensure_installed() -> Result<()> {
    let found = osa_js(
        r#"ObjC.import("AppKit");
function run() {
  const u = $.NSWorkspace.sharedWorkspace.URLForApplicationWithBundleIdentifier("com.googlecode.iterm2");
  return u.isNil() ? "" : ObjC.unwrap(u.path);
}"#,
    )
    .map_err(script_failure)?;
    if found.trim().is_empty() {
        return Err(Error::tagged(
            "iterm_missing",
            "iTerm2 isn't installed (no app with bundle id com.googlecode.iterm2)",
        ));
    }
    Ok(())
}

/// A JavaScript for Automation script, through the same refusals as [`osa`].
fn osa_js(script: &str) -> Result<String> {
    crate::core::tools::deny_path_only("the iTerm backend")?;
    let out = std::process::Command::new("osascript")
        .args(["-l", "JavaScript", "-e", script])
        .output()
        .map_err(|e| Error::tagged("io", format!("osascript: {e}")))?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "osascript: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// C3 step 2: every iTerm2 session, or `None` when iTerm2 isn't running (it isn't launched).
pub fn iterm_sessions() -> Result<Option<Vec<ItermSession>>> {
    let out = osa(
        r#"on run argv
  if application id "com.googlecode.iterm2" is not running then return "not running"
  -- Outside iTerm2's tell: inside it, `tab` names iTerm2's tab class, not the character.
  set sep to character id 9
  tell application id "com.googlecode.iterm2"
    set out to ""
    repeat with w in windows
      repeat with t in tabs of w
        repeat with s in sessions of t
          set r to ""
          set p to ""
          try
            tell s to set r to (variable named "tmuxRole") as text
          end try
          try
            tell s to set p to (variable named "pid") as text
          end try
          set y to ""
          try
            set y to (tty of s) as text
          end try
          set out to out & (id of s) & sep & y & sep & r & sep & p & linefeed
        end repeat
      end repeat
    end repeat
    return out
  end tell
end run"#,
        &[],
    )
    .map_err(script_failure)?;
    Ok(parse_iterm_sessions(&out))
}

/// Bring iTerm2 forward with this session's window, tab and session selected. A session iTerm2
/// no longer has is `target_not_found`.
pub fn select(id: &str) -> Result<()> {
    let out = osa(
        r#"on run argv
  set theId to item 1 of argv
  tell application id "com.googlecode.iterm2"
    repeat with w in windows
      repeat with t in tabs of w
        repeat with s in sessions of t
          if (id of s) is theId then
            activate
            select w
            select t
            select s
            return "ok"
          end if
        end repeat
      end repeat
    end repeat
  end tell
  return "gone"
end run"#,
        &[id],
    )
    .map_err(script_failure)?;
    if out.trim() == "gone" {
        return Err(Error::tagged(
            "target_not_found",
            format!("iTerm2 has no session {id} any more"),
        ));
    }
    Ok(())
}

/// C4: iTerm2 launched if it isn't running, and macOS's Automation prompt (if any) answered,
/// before the attach: a session that changes while the prompt shows is caught by the check after
/// it, not attached (C3 step 3).
pub fn wake() -> Result<()> {
    osa(
        r#"tell application id "com.googlecode.iterm2" to count windows"#,
        &[],
    )
    .map_err(script_failure)?;
    Ok(())
}

/// C3 step 3: a new tab in iTerm2's current window running `command` — a new window when none is
/// open, or when the current one is a window iTerm2's tmux integration draws (a tab there would
/// be that tmux session's). Returns the new iTerm2 session's id.
pub fn create(command: &str) -> Result<String> {
    let out = osa(
        r#"on run argv
  set theCmd to item 1 of argv
  tell application id "com.googlecode.iterm2"
    activate
    set own to (count of windows) is 0
    if not own then
      try
        tell current session of current window to set r to (variable named "tmuxRole") as text
        if r is "client" then set own to true
      end try
    end if
    if own then
      set w to (create window with default profile command theCmd)
      set s to current session of current tab of w
    else
      tell current window
        set t to (create tab with default profile command theCmd)
      end tell
      set s to current session of t
    end if
    return id of s
  end tell
end run"#,
        &[command],
    )
    .map_err(script_failure)?;
    let id = out.trim().to_string();
    if id.is_empty() {
        return Err(Error::tagged(
            "backend_failed",
            "iTerm2 gave no id for the new tab",
        ));
    }
    Ok(id)
}

/// The session's pane, as one `display-message` reads it: its tmux session's id and name, the
/// server's socket and the pane's process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    pub session_id: String,
    pub session_name: String,
    pub socket: String,
    pub pid: i64,
}

/// `display-message -p -t <pane> '#{session_id}\t#{session_name}\t#{socket_path}\t#{pane_pid}'`.
pub fn parse_pane(out: &str) -> Option<Pane> {
    let line = out.trim_end_matches(['\n', '\r']);
    let mut f = line.split('\t');
    let session_id = f.next()?.trim().to_string();
    let session_name = f.next()?.to_string();
    let socket = f.next()?.to_string();
    let pid = f.next()?.trim().parse().ok()?;
    (!session_id.is_empty() && !socket.is_empty()).then_some(Pane {
        session_id,
        session_name,
        socket,
        pid,
    })
}

/// The pane `pane`'s facts, or `target_not_found` when tmux has no such pane.
pub fn pane(pane: &str) -> Result<Pane> {
    let out = crate::core::tools::tmux_cmd()
        .args([
            "display-message",
            "-p",
            "-t",
            pane,
            "#{session_id}\t#{session_name}\t#{socket_path}\t#{pane_pid}",
        ])
        .output()
        .map_err(|e| Error::tagged("io", format!("tmux: {e}")))?;
    if !out.status.success() {
        return Err(Error::tagged(
            "target_not_found",
            format!(
                "pane {pane}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    parse_pane(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| {
        Error::tagged(
            "backend_failed",
            format!("pane {pane}: tmux's answer didn't read"),
        )
    })
}

/// Who is attached to tmux session `session_id` now.
pub fn clients(session_id: &str) -> Result<Vec<Client>> {
    let out = crate::core::tools::tmux_cmd()
        .args([
            "list-clients",
            "-t",
            session_id,
            "-F",
            "#{client_control_mode}\t#{client_tty}\t#{client_pid}",
        ])
        .output()
        .map_err(|e| Error::tagged("io", format!("tmux: {e}")))?;
    if !out.status.success() {
        return Err(Error::tagged(
            "backend_failed",
            format!(
                "tmux list-clients: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    Ok(parse_clients(&String::from_utf8_lossy(&out.stdout)))
}

/// C3 step 3: wait for a control-mode client on `session_id` that isn't one of `before`.
pub fn wait_attached(session_id: &str, before: &[i64]) -> bool {
    let deadline = Instant::now() + ATTACH_WAIT;
    loop {
        if clients(session_id)
            .is_ok_and(|now| now.iter().any(|c| c.control && !before.contains(&c.pid)))
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(ATTACH_POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(control: bool, tty: &str, pid: i64) -> Client {
        Client {
            control,
            tty: tty.into(),
            pid,
        }
    }

    fn session(id: &str, tty: &str, role: &str, pid: Option<i64>) -> ItermSession {
        ItermSession {
            id: id.into(),
            tty: tty.into(),
            role: role.into(),
            pid,
        }
    }

    // C3 step 2: no client at all attaches.
    #[test]
    fn no_client_attaches() {
        let iterm = [session("A", "/dev/ttys001", "", Some(10))];
        assert_eq!(pick(&[], &iterm, 500), Pick::Attach);
        assert_eq!(pick(&[], &[], 500), Pick::Attach);
    }

    // C3 step 2: a plain client in an iTerm2 session is brought forward.
    #[test]
    fn a_plain_client_in_iterm_is_focused() {
        let clients = [client(false, "/dev/ttys004", 77)];
        let iterm = [
            session("A", "/dev/ttys001", "", None),
            session("B", "/dev/ttys004", "", None),
        ];
        assert_eq!(pick(&clients, &iterm, 500), Pick::Focus("B".into()));
    }

    // C3 step 2, ITERM-3.3: a client only in another app (its tty no iTerm2 session's) attaches.
    #[test]
    fn a_client_in_another_app_attaches() {
        let clients = [client(false, "/dev/ttys009", 77)];
        let iterm = [session("A", "/dev/ttys001", "", None)];
        assert_eq!(pick(&clients, &iterm, 500), Pick::Attach);
        // iTerm2 not running: no sessions to match.
        assert_eq!(pick(&clients, &[], 500), Pick::Attach);
    }

    // C3 step 2: the integration's window for the pane (tmuxRole client, pid the pane's).
    #[test]
    fn the_integrations_window_for_the_pane_is_focused() {
        let clients = [client(true, "/dev/ttys005", 88)];
        let iterm = [
            session("GW", "/dev/ttys005", "gateway", Some(88)),
            session("OTHER", "/dev/ttys006", "client", Some(501)),
            session("WIN", "/dev/ttys007", "client", Some(500)),
        ];
        assert_eq!(pick(&clients, &iterm, 500), Pick::Focus("WIN".into()));
    }

    // C3 step 2: the integration attached, no window for the pane: nothing created.
    #[test]
    fn an_integration_without_the_panes_window_is_already_attached() {
        let clients = [client(true, "/dev/ttys005", 88)];
        let iterm = [
            session("GW", "/dev/ttys005", "gateway", Some(88)),
            session("OTHER", "/dev/ttys006", "client", Some(501)),
        ];
        assert_eq!(pick(&clients, &iterm, 500), Pick::AlreadyAttached);
    }

    // A control-mode client that isn't iTerm2's (its tty no iTerm2 session's) is another app's.
    #[test]
    fn a_control_client_elsewhere_attaches() {
        let clients = [client(true, "/dev/ttys009", 88)];
        let iterm = [session("A", "/dev/ttys001", "", None)];
        assert_eq!(pick(&clients, &iterm, 500), Pick::Attach);
    }

    // A plain client wins over the integration's window: the first rule.
    #[test]
    fn a_plain_client_comes_first() {
        let clients = [
            client(true, "/dev/ttys005", 88),
            client(false, "/dev/ttys004", 77),
        ];
        let iterm = [
            session("WIN", "/dev/ttys007", "client", Some(500)),
            session("PLAIN", "/dev/ttys004", "", None),
        ];
        assert_eq!(pick(&clients, &iterm, 500), Pick::Focus("PLAIN".into()));
    }

    // An iTerm2 session with no tty never matches a client with none.
    #[test]
    fn empty_ttys_never_match() {
        let clients = [client(false, "", 77)];
        let iterm = [session("A", "", "", None)];
        assert_eq!(pick(&clients, &iterm, 500), Pick::Attach);
    }

    #[test]
    fn clients_parse_and_bad_lines_are_skipped() {
        let l = "0\t/dev/ttys004\t77\n1\t/dev/ttys005\t88\nnonsense\n1\t/dev/ttys006\tx\n";
        assert_eq!(
            parse_clients(l),
            vec![
                client(false, "/dev/ttys004", 77),
                client(true, "/dev/ttys005", 88)
            ]
        );
        assert!(parse_clients("").is_empty());
    }

    #[test]
    fn iterm_sessions_parse() {
        assert_eq!(parse_iterm_sessions("not running\n"), None);
        let out = "w0t0p0:AAA\t/dev/ttys001\t\t\nw1t0p0:BBB\t/dev/ttys007\tclient\t500\nw0t1p0:CCC\t/dev/ttys005\tgateway\tmissing value\n\n";
        assert_eq!(
            parse_iterm_sessions(out),
            Some(vec![
                session("w0t0p0:AAA", "/dev/ttys001", "", None),
                session("w1t0p0:BBB", "/dev/ttys007", "client", Some(500)),
                session("w0t1p0:CCC", "/dev/ttys005", "gateway", None),
            ])
        );
        assert_eq!(
            parse_iterm_sessions("w0t0p0:AAA\t/dev/ttys001\tmissing value\t12\n"),
            Some(vec![session("w0t0p0:AAA", "/dev/ttys001", "", Some(12))])
        );
        assert_eq!(parse_iterm_sessions(""), Some(vec![]));
        // As iTerm2 3.7 answered on 2026-12-01 after a `-CC` attach: the integration's window
        // (no tty, its pid the pane's process) and the gateway that runs the attach.
        assert_eq!(
            parse_iterm_sessions(
                "3AB821AB-0700\tmissing value\tclient\t53271\n21B1F786-ACB5\t/dev/ttys006\tgateway\t58697\n"
            ),
            Some(vec![
                session("3AB821AB-0700", "", "client", Some(53271)),
                session("21B1F786-ACB5", "/dev/ttys006", "gateway", Some(58697)),
            ])
        );
    }

    #[test]
    fn the_pane_parses() {
        assert_eq!(
            parse_pane("$3\tfix-deal-rates\t/private/tmp/tmux-501/default\t4242\n"),
            Some(Pane {
                session_id: "$3".into(),
                session_name: "fix-deal-rates".into(),
                socket: "/private/tmp/tmux-501/default".into(),
                pid: 4242,
            })
        );
        assert_eq!(parse_pane("$3\tx\t\t4242"), None);
        assert_eq!(parse_pane("$3\tx\t/s"), None);
        assert_eq!(parse_pane(""), None);
    }

    // C3 step 3, ITERM-2.3: exact name, each part quoted for a shell's splitting.
    #[test]
    fn the_attach_command_quotes_and_matches_exactly() {
        assert_eq!(
            attach_command(
                "/opt/homebrew/bin/tmux",
                "/private/tmp/tmux-501/default",
                "fix"
            ),
            "'/opt/homebrew/bin/tmux' -u -S '/private/tmp/tmux-501/default' -CC attach -t '=fix'"
        );
        assert_eq!(
            attach_command("/usr/bin/tmux", "/tmp/my dir/default", "it's"),
            r"'/usr/bin/tmux' -u -S '/tmp/my dir/default' -CC attach -t '=it'\''s'"
        );
    }

    #[test]
    fn absolute_keeps_a_path_and_finds_a_name() {
        assert_eq!(absolute("/x/y/tmux"), "/x/y/tmux");
        // `sh` is on every PATH a test runs with.
        assert!(absolute("sh").starts_with('/'));
        assert_eq!(
            absolute("no-such-binary-fleet-open"),
            "no-such-binary-fleet-open"
        );
    }

    // C4: -1743 is not_permitted; other script failures backend_failed.
    #[test]
    fn script_failures_by_kind() {
        let denied = Error::Other(
            "osascript: execution error: Not authorized to send Apple events to iTerm. (-1743)"
                .into(),
        );
        assert_eq!(script_failure(denied).kind(), "not_permitted");
        let other = Error::Other("osascript: execution error: iTerm got an error (-1728)".into());
        assert_eq!(script_failure(other).kind(), "backend_failed");
        let refused = Error::tagged(
            "usage",
            "the iTerm backend is not available with FLEET_PATH_ONLY set",
        );
        assert_eq!(script_failure(refused).kind(), "usage");
    }
}
