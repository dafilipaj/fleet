//! `fleet open <target>`: show a session in iTerm2 — its iTerm2 tab, a window that already shows
//! it, or a new tab attached through iTerm2's tmux integration ([`crate::core::open`]).
//!
//! - **Exact target only** (`id:<session_id>` / `pid:<n>`), as `close`.
//! - **This process only.** `--expect-pid` / `--expect-start` name the process the caller saw; a
//!   session now run by another one is `target_changed`, nothing opened.
//! - **Local only**: it shows the session on this Mac's screen (`usage` with another host).
//!
//! `-n` (or `FLEET_DRY_RUN=1`) runs every check and the read-only look at iTerm2, then reports
//! what it would do; nothing is selected, activated or created.

use colored::Colorize;
use serde_json::json;

use crate::cli::close::start_of;
use crate::cli::commands::{host_label, json_failure_with};
use crate::core::discovery::{self, Backend, Session};
use crate::core::hosts;
use crate::core::open::{self, Pick};
use crate::error::{Error, Result};

pub struct Opts {
    pub target: String,
    pub json: bool,
    /// The process the caller means (`--expect-pid` + `--expect-start`, given together).
    pub expect: Option<Expect>,
    /// Another host was named: refused (`usage`).
    pub remote: bool,
}

/// `--expect-pid` / `--expect-start`: the agent process a caller saw (a `list --json` row's
/// `pid` and `proc_start`).
pub struct Expect {
    pub pid: i64,
    pub start: String,
}

/// What `open` did (or, with `-n`, would do).
struct Opened {
    session: Session,
    tmux_session: Option<String>,
    /// `"focused"` or `"attached"`.
    how: &'static str,
    /// The iTerm2 session brought forward or created (`None` for a planned attach).
    handle: Option<String>,
}

/// A failure, with the iTerm2 session `open` created when it created one.
struct Failure {
    error: Error,
    handle: Option<String>,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Failure {
            error,
            handle: None,
        }
    }
}

impl From<discovery::TargetError> for Failure {
    fn from(e: discovery::TargetError) -> Self {
        Failure::from(Error::from(e))
    }
}

pub fn run(o: Opts) -> Result<()> {
    let dry_run = hosts::dry_run();
    let opened = match open_session(&o, dry_run) {
        Ok(opened) => opened,
        Err(Failure { error, handle }) if o.json => {
            return Err(json_failure_with(error, |v| {
                v["handle"] = handle.into();
            }));
        }
        Err(f) => return Err(f.error),
    };
    let s = &opened.session;
    if o.json {
        let v = json!({
            "ok": true,
            "host": host_label(),
            "session_id": s.session_id,
            "pid": s.pid,
            "harness": s.harness.id(),
            "backend": s.backend.label(),
            "tmux_session": opened.tmux_session,
            "how": opened.how,
            "handle": opened.handle,
            "dry_run": dry_run,
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        let what = match (dry_run, opened.how) {
            (true, "attached") => "would attach a new iTerm2 tab",
            (true, _) => "would bring its iTerm2 window to the front",
            (false, "attached") => "attached in a new iTerm2 tab",
            (false, _) => "brought its iTerm2 window to the front",
        };
        println!(
            "opened {} ({}): {what}",
            s.headline().bold(),
            s.harness.id()
        );
    }
    Ok(())
}

fn open_session(o: &Opts, dry_run: bool) -> std::result::Result<Opened, Failure> {
    if o.remote {
        return Err(Error::tagged(
            "usage",
            "open shows a session on this Mac's screen: it runs here only (no -H for another host)",
        )
        .into());
    }
    match discovery::exact_target(&o.target) {
        None => {
            return Err(Error::tagged(
                "usage",
                format!(
                    "\"{}\": open takes an exact target, id:<session_id> or pid:<n> — never a fragment",
                    o.target
                ),
            )
            .into());
        }
        Some(Err(e)) => return Err(e.into()),
        Some(Ok(_)) => {}
    }
    if let Some(e) = &o.expect
        && !discovery::same_start(&e.start, &e.start)
    {
        return Err(Error::tagged(
            "usage",
            format!(
                "--expect-start \"{}\": not a start time (RFC 3339, as list --json's proc_start)",
                e.start
            ),
        )
        .into());
    }
    if discovery::is_fixture() {
        return Err(Error::tagged(
            "backend_unsupported",
            "fixture mode: backends are inert (unset FLEET_FIXTURE)",
        )
        .into());
    }
    crate::core::tools::deny_path_only("the iTerm backend")?;
    let s = discovery::resolve_target(&o.target)?;
    if let Some(e) = &o.expect {
        let Some(start) = start_of(&s) else {
            return Err(Error::tagged(
                "io",
                format!(
                    "session {}: its process's start time cannot be read; nothing opened",
                    s.label()
                ),
            )
            .into());
        };
        if e.pid != s.pid || !discovery::same_start(&e.start, &start) {
            return Err(Error::tagged(
                "target_changed",
                format!(
                    "{} is now pid {} started {}, not the expected pid {} started {}; nothing opened",
                    o.target, s.pid, start, e.pid, e.start
                ),
            )
            .into());
        }
    }
    match (s.backend, s.handle.clone()) {
        (Backend::Iterm, Some(id)) => {
            open::ensure_installed()?;
            // The look first: it never launches iTerm2, and any Automation prompt shows here,
            // before the check that the session is still the one asked for.
            let shown = open::iterm_sessions()?.unwrap_or_default();
            if !shown.iter().any(|t| t.id == id) {
                return Err(Error::tagged(
                    "target_not_found",
                    format!("iTerm2 has no session {id} (is it running?); nothing opened"),
                )
                .into());
            }
            still_there(&o.target, &s)?;
            if !dry_run {
                open::select(&id)?;
            }
            Ok(Opened {
                session: s,
                tmux_session: None,
                how: "focused",
                handle: Some(id),
            })
        }
        (Backend::Tmux, Some(pane)) => open_tmux(&o.target, s, &pane, dry_run),
        _ => Err(Error::tagged(
            "backend_unsupported",
            format!(
                "session {} runs in {}: Fleet can show only a session in an iTerm2 tab or a tmux pane",
                s.label(),
                s.backend.label()
            ),
        )
        .into()),
    }
}

/// Right before iTerm2 is driven, `target` still names the process first resolved, in the same
/// pane or tab — else `target_changed` (`target_not_found` once it's gone), nothing opened. The
/// look at iTerm2 before it may have waited on macOS's Automation prompt for as long as it
/// showed, and the session may have been restarted meanwhile (C1, as `close` checks before its
/// kill).
fn still_there(target: &str, first: &Session) -> std::result::Result<(), Failure> {
    let now = discovery::resolve_target(target)?;
    let same_start = match (start_of(first), start_of(&now)) {
        (Some(a), Some(b)) => discovery::same_start(&a, &b),
        (None, _) => true,
        (Some(_), None) => false,
    };
    // A place that can't be read this time (an empty `list-panes`) is unknown, not changed.
    let moved = now.handle.is_some() && now.handle != first.handle;
    if now.pid != first.pid || moved || !same_start {
        return Err(Error::tagged(
            "target_changed",
            format!(
                "{target} changed while iTerm2 was asked: now pid {} in {}; nothing opened",
                now.pid,
                now.handle.as_deref().unwrap_or("an unknown place")
            ),
        )
        .into());
    }
    Ok(())
}

/// C3: bring forward what already shows the pane, else attach a new iTerm2 tab.
fn open_tmux(
    target: &str,
    s: Session,
    pane: &str,
    dry_run: bool,
) -> std::result::Result<Opened, Failure> {
    let p = open::pane(pane)?;
    open::ensure_installed()?;
    let clients = open::clients(&p.session_id)?;
    // Only when iTerm2 is running: the look never launches it.
    let listing = open::iterm_sessions()?;
    let running = listing.is_some();
    let iterm = listing.unwrap_or_default();
    let tmux_session = Some(p.session_name.clone());
    match open::pick(&clients, &iterm, p.pid) {
        Pick::Focus(id) => {
            still_there(target, &s)?;
            if !dry_run {
                open::select(&id)?;
            }
            Ok(Opened {
                session: s,
                tmux_session,
                how: "focused",
                handle: Some(id),
            })
        }
        Pick::AlreadyAttached => Err(Error::tagged(
            "already_attached",
            format!(
                "iTerm2's tmux integration is attached to {}, but no iTerm2 window shows its pane; nothing opened",
                p.session_name
            ),
        )
        .into()),
        Pick::Attach => {
            if !dry_run && !running {
                open::wake()?;
            }
            still_there(target, &s)?;
            if dry_run {
                return Ok(Opened {
                    session: s,
                    tmux_session,
                    how: "attached",
                    handle: None,
                });
            }
            let before: Vec<i64> = clients.iter().filter(|c| c.control).map(|c| c.pid).collect();
            let command = open::attach_command(
                &open::absolute(crate::core::tools::tmux()),
                &p.socket,
                &p.session_name,
            );
            let id = open::create(&command)?;
            if !open::wait_attached(&p.session_id, &before) {
                return Err(Failure {
                    error: Error::tagged(
                        "outcome_uncertain",
                        format!(
                            "a new iTerm2 tab was opened, but no tmux integration attached to {} within 10 s",
                            p.session_name
                        ),
                    ),
                    handle: Some(id),
                });
            }
            Ok(Opened {
                session: s,
                tmux_session,
                how: "attached",
                handle: Some(id),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(target: &str) -> Opts {
        Opts {
            target: target.into(),
            json: true,
            expect: None,
            remote: false,
        }
    }

    fn kind(o: &Opts) -> &'static str {
        match open_session(o, true) {
            Ok(_) => "ok",
            Err(f) => f.error.kind(),
        }
    }

    // C1: exact targets only.
    #[test]
    fn a_fragment_is_usage() {
        assert_eq!(kind(&opts("fix-deal")), "usage");
        assert_eq!(kind(&opts("pid:abc")), "target_invalid");
    }

    // C1: --expect-start must read as a start time.
    #[test]
    fn a_bad_expect_start_is_usage() {
        let mut o = opts("pid:1");
        o.expect = Some(Expect {
            pid: 1,
            start: "yesterday".into(),
        });
        assert_eq!(kind(&o), "usage");
    }

    // C1: another host is refused before anything else.
    #[test]
    fn another_host_is_usage() {
        let mut o = opts("pid:1");
        o.remote = true;
        assert_eq!(kind(&o), "usage");
    }
}
