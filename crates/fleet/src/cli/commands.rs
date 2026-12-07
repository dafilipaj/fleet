//! One function per CLI verb. `watch` lives in its own module.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use colored::Colorize;

use crate::cli::render::{home_rel, plain_table, tail, term_width};
use crate::core::backend::{self, Prompt};
use crate::core::config;
use crate::core::discovery::{self, Backend, Session, claude_home};
use crate::core::harness::{self, Harness};
use crate::core::lock;
use crate::core::naming;
use crate::core::title;
use crate::error::{Error, Result};

pub use crate::core::config::{NamingConfig, UiConfig};

/// The config pieces the session verbs and the dashboard read.
pub struct FleetConfig {
    pub ui: UiConfig,
    pub naming: NamingConfig,
}

/// Everything one read of the config yields.
pub struct Loaded {
    pub cfg: FleetConfig,
    /// `Some(message)` when the file exists but doesn't parse. Loading degrades
    /// to defaults on purpose, so without this the user never learns why their
    /// settings stopped applying — or why `z` no longer sticks.
    pub problem: Option<String>,
}

pub fn load_all() -> Loaded {
    let l = config::load();
    Loaded {
        cfg: FleetConfig {
            ui: l.config.tui.clone(),
            naming: l.config.naming.clone(),
        },
        problem: l
            .problem
            .as_ref()
            .map(|p| format!("config not readable: {}", home_rel(p))),
    }
}

/// `tui` config, or all-defaults when there's no config file.
pub fn ui_config() -> UiConfig {
    config::get().tui.clone()
}

/// `naming` config, or all-defaults when there's no config file.
pub fn naming_config() -> NamingConfig {
    config::get().naming.clone()
}

/// Write one `tui` key back, leaving the rest of the file alone. Best-effort by
/// contract: the caller reports the error, a dashboard toggle never takes the TUI
/// down over an unwritable or malformed config.
pub fn persist_ui(key: &str, value: &str) -> std::result::Result<(), String> {
    config::patch(
        &format!("tui.{key}"),
        serde_json::Value::String(value.into()),
    )
    .map_err(|e| e.to_string())
}

/// Resolve the command used to launch Claude in a spawned session. Hosts differ:
/// some invoke `claude`, others a wrapper/alias. Precedence: `FLEET_CMD` env var
/// → `claude` in the config → `claude`.
pub(crate) fn resolve_launcher() -> String {
    Harness::Claude.command()
}

/// A `--model` id is typed into a shell: letters, digits and `._[]-/:` only (the
/// web server enforces the same set; pi's ids are `provider/model[:thinking]`).
/// Blank means the harness's own default.
pub(crate) fn clean_model(raw: &str) -> Result<Option<String>> {
    let m = raw.trim();
    if m.is_empty() {
        return Ok(None);
    }
    if m.len() > 100
        || !m
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._[]-/:".contains(c))
    {
        return Err(Error::Other(format!(
            "invalid model id \"{m}\" — letters, digits and . _ [ ] - / : only"
        )));
    }
    Ok(Some(m.to_string()))
}

/// `fleet harness list`: what this host can spawn, and the models each one offers.
/// `fleet gh-identity list`: the configured GitHub identities.
pub fn gh_identity_list(json: bool) -> Result<()> {
    let rows = crate::core::gh_identity::all();
    if json {
        let v: Vec<serde_json::Value> = rows
            .iter()
            .map(|i| serde_json::json!({ "name": i.name, "login": i.login, "command": i.command }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    if rows.is_empty() {
        println!("no GitHub identities (config ghIdentities)");
    }
    for i in &rows {
        println!("{:<16} {:<28} {}", i.name, i.login, i.command.dimmed());
    }
    Ok(())
}

/// `fleet gh-identity launcher <name>`: what a session with that identity is launched with.
pub fn gh_identity_launcher(name: &str, launcher: Option<&str>) -> Result<()> {
    let base = launcher
        .map(str::to_string)
        .unwrap_or_else(resolve_launcher);
    println!(
        "{}",
        crate::core::gh_identity::wrap(&base, Harness::Claude, Some(name))?
    );
    Ok(())
}

pub fn harness_list(json: bool, with_models: bool) -> Result<()> {
    let rows = harness::infos(with_models);
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    for r in &rows {
        let state = if r.installed {
            "installed".green()
        } else {
            "not found".red()
        };
        let models = if with_models && r.installed {
            format!(
                "  {} models",
                r.models.iter().filter(|m| !m.id.is_empty()).count()
            )
        } else {
            String::new()
        };
        let version = r
            .version
            .as_deref()
            .map(|v| format!("  {v}"))
            .unwrap_or_default();
        println!(
            "{:<7} {:<10} {}{}{}",
            r.id.bold(),
            state,
            r.command.dimmed(),
            version.dimmed(),
            models.dimmed()
        );
    }
    Ok(())
}

/// The name rows are tagged with: `--as-host` (set by the dispatcher), else
/// config `self`.
pub fn host_label() -> String {
    crate::core::hosts::as_host().unwrap_or_else(|| config::get().self_name())
}

/// The rows `list` prints: discovered, tab-enriched, titled, host-tagged.
pub fn list_rows() -> Vec<Session> {
    // Checked, not `discover()`: an unreadable registry must not be recorded as "nothing
    // running" (the snapshot would forget the whole fleet).
    let (mut rows, discovered) = match discovery::discover_checked() {
        Ok(rows) => (rows, true),
        Err(e) => {
            crate::core::hosts::debug(&format!("discovery failed: {e}"));
            (Vec::new(), false)
        }
    };
    // The terminal a session lives in is part of what `list` is for; without this
    // every iTerm-backed row renders as `-`.
    discovery::enrich_iterm_tabs(&mut rows);
    // Titles the dashboard has already paid for, so `--json` carries what a
    // session is *doing* and not only what it's called. Read-only: `list` never
    // generates one.
    naming::stamp_titles(&mut rows);
    // The one title each view draws, computed once here (docs/architecture.md).
    title::stamp_display_titles(&mut rows);
    // Which session stack each row is in (read-only: no sync, no writes).
    crate::core::stack::stamp_stacks(&mut rows);
    // Which sessions reported themselves done (`fleet done`) and were not prompted since.
    crate::core::done::stamp_done(&mut rows);
    // Which sessions are snoozed (`fleet snooze`), or back from a snooze and not prompted since.
    crate::core::snooze::stamp_snoozes(&mut rows);
    // The branch + GitHub repo of each row's checkout (views link PRs by it, on any host).
    crate::core::git::stamp_git(&mut rows);
    // What runs now, for session recovery after a reboot (core::snapshot). Never fails the
    // listing; a no-op in fixture mode and when nothing changed.
    if discovered {
        crate::core::snapshot::record_quietly(&rows);
    }
    let host = host_label();
    for r in rows.iter_mut() {
        r.host = Some(host.clone());
    }
    rows
}

/// A `--json` command failing: print `{ ok: false, host, kind, error }` on stdout, then
/// hand the error back (it still goes to stderr and sets the exit code).
pub fn json_failure(e: Error) -> Error {
    json_failure_with(e, |_| {})
}

/// [`json_failure`], the object extended by `extend` first (a command's own failure fields).
pub fn json_failure_with(e: Error, extend: impl FnOnce(&mut serde_json::Value)) -> Error {
    let mut v = e.json();
    v["host"] = host_label().into();
    extend(&mut v);
    println!(
        "{}",
        serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string())
    );
    e
}

/// `typed` on the `--json` failure object of a command that types into a session (`send`,
/// `keys`, `rename`, `answer`, `model`, `close`), when its `kind` is `io`: whether any key
/// reached the pane before the failure — `true` once typing began (a key that may or may not
/// have gone out counts), `false` when nothing did. A caller retries only on `false`.
pub fn typed_field(v: &mut serde_json::Value, kind: &str, typed: bool) {
    if kind == "io" {
        v["typed"] = typed.into();
    }
}

pub fn list(json: bool) -> Result<()> {
    let rows = list_rows();
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        println!("{}", plain_table(&rows));
        let dormant = crate::core::snapshot::dormant_count();
        if dormant > 0 {
            println!("{}", format!("{dormant} dormant (fleet restore)").dimmed());
        }
        println!();
    }
    Ok(())
}

/// `fleet peek <target> --json`: the screen whole — `{ ok, host, target: { session_id, pid },
/// backend, status, cols, rows, lines, truncated }`, or `{ ok: false, host, kind, error }` (exit 1).
pub fn peek_json(target: &str, lines: usize, ansi: bool) -> Result<()> {
    let run = || -> Result<(Session, backend::Screen)> {
        let s = discovery::resolve_target(target)?;
        let screen = backend::screen(&s, lines, ansi)?;
        Ok((s, screen))
    };
    let (s, screen) = run().map_err(json_failure)?;
    let v = serde_json::json!({
        "ok": true,
        "host": host_label(),
        "target": { "session_id": s.session_id, "pid": s.pid },
        "backend": s.backend.label(),
        "status": s.status,
        "cols": screen.cols,
        "rows": screen.rows,
        "lines": screen.lines,
        "truncated": screen.truncated,
    });
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}

pub fn peek(target: &str, lines: usize) -> Result<()> {
    let s = discovery::resolve_target(target)?;
    let text = backend::peek(&s)?;
    let where_ = s.cwd.as_deref().map(home_rel).unwrap_or_default();
    println!(
        "\n{} {} ({}, {}) — {}",
        "▼".cyan(),
        s.headline().bold(),
        s.backend.label(),
        s.status,
        where_.dimmed()
    );
    let rule = "─".repeat(term_width().clamp(40, 200));
    println!("{rule}");
    println!("{}", tail(&text, lines, term_width().saturating_sub(2)));
    println!("{rule}\n");
    Ok(())
}

/// The session's typing lock (see [`crate::core::lock`]) for a command about to type into `s`,
/// its failure tagged `busy` (another fleet command is typing
/// there) or `io`; `nothing` says what was not done.
fn typing_lock(s: &Session, nothing: &str) -> Result<Option<crate::core::lock::SessionLock>> {
    crate::core::lock::for_typing(s).map_err(|e| {
        let kind = match e {
            crate::core::lock::LockError::Busy => "busy",
            crate::core::lock::LockError::Io(_) => "io",
        };
        Error::tagged(kind, format!("{e}; {nothing}"))
    })
}

/// The exit code of a `send` held by what its session's input box shows.
pub const SEND_HELD_EXIT: i32 = 3;

/// `fleet send <target> <text>`: type the text and submit it — unless the session's input box
/// already holds text or a prompt waits in its place (see [`crate::core::input`]), or, with
/// `require_empty`, the box cannot be found or read either. `force` types without reading it.
/// `--json`: `{ ok, host, target: { session_id, pid }, warning? }` — `warning` the reason a
/// box that could not be found or read did not hold it —, or `{ ok: false, host, kind, error }`
/// (exit 1). Held: kind `send_held`, its `reason`, and the box's text as `input` when it shows
/// any (exit [`SEND_HELD_EXIT`]); that text goes nowhere else, stderr included.
pub fn send(target: &str, text: &str, json: bool, force: bool, require_empty: bool) -> Result<()> {
    let mut shown: Option<String> = None;
    let mut warned: Option<(&'static str, &'static str)> = None;
    let mut typing = false;
    let mut run = || -> Result<Session> {
        let s = discovery::resolve_target(target)?;
        // Never interleave with another fleet command typing into the same session — and read
        // the input box under that same lock, so no fleet command types between the read and
        // the text. (No lock: nothing can be typed there at all, and `backend::send` says so.)
        let lock = typing_lock(&s, "nothing sent")?;
        if lock.is_some() {
            crate::core::lock::still_named(&s, "nothing sent")?;
        }
        if !force && lock.is_some() {
            let read = crate::core::input::of(&s).map_err(|e| {
                let e = e.tag("backend_failed");
                Error::tagged(
                    e.kind(),
                    format!("cannot read the input box: {e}; nothing sent"),
                )
            })?;
            if let Some(reason) = read.reason() {
                if read.holds(require_empty) {
                    shown = read.text().map(str::to_string);
                    return Err(Error::tagged_exit_for(
                        SEND_HELD_EXIT,
                        "send_held",
                        reason,
                        read.message(),
                    ));
                }
                warned = read.warning().map(|w| (reason, w));
            }
        }
        typing = true;
        backend::send(&s, text)?;
        drop(lock);
        Ok(s)
    };
    let s = match run() {
        Ok(s) => s,
        Err(e) if json => {
            let mut v = e.json();
            v["host"] = host_label().into();
            if let Some(text) = shown {
                v["input"] = text.into();
            }
            typed_field(&mut v, e.kind(), typing);
            println!(
                "{}",
                serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string())
            );
            return Err(e);
        }
        Err(e) => return Err(e),
    };
    if let Some((_, why)) = warned {
        eprintln!("{} {why}", "warning:".yellow());
    }
    if json {
        let mut v = serde_json::json!({
            "ok": true,
            "host": host_label(),
            "target": { "session_id": s.session_id, "pid": s.pid },
        });
        if let Some((reason, _)) = warned {
            v["warning"] = reason.into();
        }
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        println!(
            "sent to {} ({}): {}",
            s.headline().bold(),
            s.backend.label(),
            text
        );
    }
    Ok(())
}

/// `fleet done`: mark (or `--cancel`, unmark) the session this runs in as finished.
pub fn done(note: Option<String>, cancel: bool) -> Result<()> {
    let rows = discovery::discover();
    let pane = crate::core::done::own_pane_from_env(Some(&rows)).ok_or_else(|| {
        Error::Other(if std::env::var_os("CODEX_THREAD_ID").is_some() {
            "fleet done: no Codex session in tmux has this $CODEX_THREAD_ID".into()
        } else {
            "fleet done runs inside the session's own tmux pane ($TMUX_PANE is not set)".into()
        })
    })?;
    // Only the session itself (core::done): not a subagent, nor a `claude -p` from its shell.
    if let Some(s) = crate::core::done::session_in(&rows, &pane)
        && s.harness == crate::core::harness::Harness::Claude
    {
        let (ancestor, argvs) = crate::core::done::ancestry();
        let own_args: Vec<String> = std::env::args().skip(1).collect();
        let own = |cmd: &str| crate::core::done::is_own(cmd, &argvs, &own_args);
        // A claude -p is refused by pid alone; otherwise find this call's own transcript.
        let caller = ancestor.filter(|a| *a == s.pid).and_then(|_| {
            let t = crate::core::context::locate_transcript(
                &discovery::claude_home(),
                s.cwd.as_deref(),
                s.session_id.as_deref()?,
            )?;
            crate::core::done::find_caller(&t, std::time::Duration::from_secs(3), &own)
        });
        if let Some(why) = crate::core::done::refusal(s, ancestor, caller) {
            return Err(Error::Other(why));
        }
    }
    let m = crate::core::done::mark(&rows, &pane, note, cancel)?;
    if cancel {
        println!("{}: no longer marked done", m.tmux_session);
    } else {
        println!(
            "{}: marked done — Fleet shows it, the user closes it (fleet done --cancel to undo)",
            m.tmux_session
        );
    }
    Ok(())
}

/// `fleet ask-done <target>`: ask a session to report itself done once finished.
pub fn ask_done(target: &str) -> Result<()> {
    let s = discovery::resolve(target).map_err(Error::Other)?;
    if s.backend != Backend::Tmux {
        return Err(Error::Other(format!(
            "{} is not in tmux — only a tmux session can report itself done",
            s.headline()
        )));
    }
    if s.status == "waiting" {
        return Err(Error::Other(format!(
            "{} is waiting on you — answer it first (the keys would land in its prompt)",
            s.headline()
        )));
    }
    backend::send(&s, crate::core::done::INSTRUCTION)?;
    println!(
        "asked {} to report itself done when finished",
        s.headline().bold()
    );
    Ok(())
}

/// `fleet snooze <target>`: set a session aside until a time, or `--clear` its snooze.
pub fn snooze(
    target: &str,
    for_: Option<&str>,
    until: Option<&str>,
    clear: bool,
    json: bool,
) -> Result<()> {
    use crate::core::snooze;
    let s = discovery::resolve(target).map_err(Error::Other)?;
    let title = s.headline();
    let sid = s.session_id.clone().unwrap_or_default();
    if clear {
        let had = snooze::clear(&sid)?;
        if json {
            let v = serde_json::json!({ "host": host_label(), "sessionId": sid, "title": title, "cleared": had, "snooze": null });
            println!("{}", serde_json::to_string_pretty(&v)?);
        } else if had {
            println!("{}: no longer snoozed", title.bold());
        } else {
            println!("{}: was not snoozed", title.bold());
        }
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp_millis();
    let until = match (for_, until) {
        (Some(f), None) => now + crate::core::tmux::parse_span(f).map_err(Error::Other)? * 1000,
        (None, Some(u)) => snooze::parse_until(u).map_err(Error::Other)?,
        _ => {
            return Err(Error::Other(
                "say how long: --for 4h, or --until \"2026-11-13 09:00\" (or --clear)".into(),
            ));
        }
    };
    let z = snooze::set(&s, until, now)?;
    if json {
        let v = serde_json::json!({
            "host": host_label(),
            "sessionId": z.session_id,
            "title": title,
            "cleared": false,
            "snooze": snooze::SnoozeRef { at: z.at, until: z.until },
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        let when = chrono::DateTime::from_timestamp_millis(z.until)
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%a %Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        println!(
            "{} snoozed until {when} — it keeps running (fleet snooze {} --clear to undo)",
            title.bold(),
            crate::core::tools::shq_min(&z.session_id)
        );
    }
    Ok(())
}

/// `fleet sleep`: end a session but keep it dormant (see [`crate::core::sleep`]).
pub fn sleep(target: &str, json: bool) -> Result<()> {
    let s = discovery::resolve(target).map_err(Error::Other)?;
    let r = crate::core::sleep::sleep(&s)?;
    if json {
        let mut v = serde_json::to_value(&r)?;
        v["host"] = serde_json::Value::String(host_label());
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    if r.dry_run {
        return Ok(());
    }
    let target = r.dormant.as_ref().map(|d| d.target.as_str()).unwrap_or("");
    println!(
        "{} is dormant ({}) — bring it back: fleet restore {}",
        r.title.bold(),
        r.terminal.replace('-', " "),
        crate::core::tools::shq_min(target)
    );
    Ok(())
}

/// `fleet keys <target> <key>...`: press named keys in the session's terminal — Escape to
/// interrupt a turn, arrows and Enter to answer a menu. `--json`: `{ ok, host, target:
/// { session_id, pid }, keys }`, or `{ ok: false, host, kind, error }` (exit 1).
pub fn keys(target: &str, names: &[String], json: bool) -> Result<()> {
    let mut typing = false;
    let mut run = || -> Result<(Session, Vec<backend::Key>)> {
        let keys = parse_keys(names)?;
        let s = discovery::resolve_target(target)?;
        // The same per-session lock as `send` and `answer`: their keys never interleave.
        let lock = typing_lock(&s, "nothing pressed")?;
        if lock.is_some() {
            crate::core::lock::still_named(&s, "nothing pressed")?;
        }
        typing = true;
        backend::keys(&s, &keys)?;
        drop(lock);
        Ok((s, keys))
    };
    let (s, keys) = match run() {
        Ok(done) => done,
        Err(e) if json => {
            let kind = e.kind();
            return Err(json_failure_with(e, |v| typed_field(v, kind, typing)));
        }
        Err(e) => return Err(e),
    };
    let names: Vec<&str> = keys.iter().map(|k| k.name()).collect();
    if json {
        let v = serde_json::json!({
            "ok": true,
            "host": host_label(),
            "target": { "session_id": s.session_id, "pid": s.pid },
            "keys": names,
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        println!(
            "keys to {} ({}): {}",
            s.headline().bold(),
            s.backend.label(),
            names.join(" ")
        );
    }
    Ok(())
}

/// Every name must be one of [`backend::Key::ALL`]; one that is not sends nothing at all.
fn parse_keys(names: &[String]) -> Result<Vec<backend::Key>> {
    if names.is_empty() {
        return Err(Error::tagged("invalid_key", "no keys given"));
    }
    names
        .iter()
        .map(|n| {
            backend::Key::parse(n).ok_or_else(|| {
                let all: Vec<&str> = backend::Key::ALL.iter().map(|k| k.name()).collect();
                Error::tagged(
                    "invalid_key",
                    format!("unknown key \"{n}\" — one of {}", all.join(", ")),
                )
            })
        })
        .collect()
}

pub use crate::core::title::{
    Hold, MAX_TITLE as MAX_RENAME, RenameOpts, RenameOutcome, apply_rename,
    clean_title as clean_name,
};

/// What `fleet rename --json` prints — one object, whatever happened.
#[derive(serde::Serialize)]
pub struct RenameReport {
    pub ok: bool,
    /// `renamed` (confirmed in the registry), `sent` (typed, not reflected yet)
    /// or `held` (nothing sent — see `held`).
    pub result: &'static str,
    pub session_id: Option<String>,
    pub pid: i64,
    pub host: String,
    /// The display title before the rename.
    pub from: String,
    /// The title asked for (trimmed and capped).
    pub title: String,
    /// Why it was held: `waiting`, `busy`, `input`, and with `--require-empty` also
    /// `no_input_box` and `unreadable` (the reasons `send --json` gives).
    pub held: Option<Hold>,
    /// The tmux side; `null` when sync was off or nothing was sent.
    pub tmux: Option<TmuxReport>,
    /// One human line saying what happened.
    pub message: String,
}

#[derive(serde::Serialize)]
pub struct TmuxReport {
    pub renamed: bool,
    pub from: Option<String>,
    pub to: Option<String>,
    pub note: String,
}

impl From<&backend::TmuxSync> for TmuxReport {
    fn from(t: &backend::TmuxSync) -> Self {
        match t {
            backend::TmuxSync::Renamed { from, to } => TmuxReport {
                renamed: true,
                from: Some(from.clone()),
                to: Some(to.clone()),
                note: t.to_string(),
            },
            backend::TmuxSync::Skipped(why) => TmuxReport {
                renamed: false,
                from: None,
                to: None,
                note: why.clone(),
            },
        }
    }
}

/// Rename a session: Claude's own `/rename` (the source of truth), then the
/// tmux session name derived from it — one call. The registry (and so every
/// fleet view) picks the new title up on its next status write.
///
/// Held (busy / waiting / text in the input box, and with `require_empty` an input box that
/// cannot be found or read) is an error: exit 3 with `--json` (the report is on
/// stdout), exit 1 otherwise. Nothing is queued — the caller retries when the
/// session is idle, or passes `--force`.
pub fn rename(
    target: &str,
    name: &str,
    no_tmux_sync: bool,
    force: bool,
    require_empty: bool,
    json: bool,
) -> Result<()> {
    let s = match discovery::resolve_target(target) {
        Ok(s) => s,
        Err(e) if json => return Err(json_failure(e.into())),
        Err(e) => return Err(e.into()),
    };
    let name = clean_name(name)?;
    let mut rows = vec![s];
    naming::stamp_titles(&mut rows);
    let s = rows.remove(0);
    let was = s.headline();
    let opts = RenameOpts {
        sync_tmux: !no_tmux_sync && naming_config().sync_tmux(),
        force,
        require_empty,
    };
    let mut report = RenameReport {
        ok: false,
        result: "held",
        session_id: s.session_id.clone(),
        pid: s.pid,
        host: host_label(),
        from: was.clone(),
        title: name.clone(),
        held: None,
        tmux: None,
        message: String::new(),
    };
    let outcome = match apply_rename(&s, &name, opts) {
        Ok(o) => o,
        // `busy` (another command typing into it) and the rest: one JSON object, as documented.
        // Its `io` failures all come before `/rename` is typed (the lock, the box's read): a
        // failure typing it is `backend_failed`, and nothing fails once it is typed.
        Err(e) if json => {
            let kind = e.kind();
            return Err(json_failure_with(e, |v| typed_field(v, kind, false)));
        }
        Err(e) => return Err(e),
    };
    let tmux_note = outcome.tmux_note();
    match &outcome {
        RenameOutcome::Held(h, why) => {
            report.held = Some(*h);
            report.message = why.clone();
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Err(Error::exit(3, ""));
            }
            return Err(Error::Other(why.clone()));
        }
        RenameOutcome::Sent(t) => {
            report.tmux = t.as_ref().map(TmuxReport::from);
            if !json && let Some(note) = &tmux_note {
                println!("{}", note.dimmed());
            }
        }
    }

    // Confirm from the registry rather than trusting the keystrokes landed.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut confirmed = false;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(400));
        if let Some(now) = discovery::discover().iter().find(|r| r.key() == s.key())
            && now.name.as_deref() == Some(name.as_str())
        {
            confirmed = true;
            break;
        }
    }
    report.ok = true;
    if confirmed {
        report.result = "renamed";
        report.message = format!("{was} → {name}");
    } else {
        report.result = "sent";
        report.message =
            format!("sent `/rename {name}` to {was} — not reflected yet, check `fleet list`");
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if confirmed {
        println!("{} → {}", was.dimmed(), name.bold());
    } else {
        println!("{}", report.message);
    }
    Ok(())
}

// --- name ---------------------------------------------------------------------

/// How `fleet name` was asked to run.
#[derive(Default, Clone, Copy)]
pub struct NameOpts {
    /// Every session whose name is still Claude's cwd+hash fallback.
    pub all: bool,
    /// Actually send `/rename`. Without it this prints suggestions and stops.
    pub apply: bool,
    /// The explicit form of the default — suggest, touch nothing.
    pub dry_run: bool,
    pub no_tmux_sync: bool,
    /// Ignore the cached name and overwrite it with a fresh one.
    pub refresh: bool,
    /// With `all`: only sessions [`naming::is_settled`] — a second prompt or a brief.
    pub settled: bool,
    /// Without `apply`: still rename a session to the tmux name a human gave it
    /// ([`title::adoptable_tmux_name`]). Generated titles stay display-only (the name
    /// cache); this is what the web server's periodic pass runs.
    pub adopt_tmux: bool,
}

/// Suggest (and optionally apply) LLM-generated names.
///
/// The scriptable half of the `N` / `Ctrl-N` keys: same generator, same cache,
/// same guards, usable from a skill or a shell without opening the dashboard.
/// What the `name` verb is allowed to do, from the config and the flags.
///
/// The only thing that stops `naming.enabled = false` from spawning a
/// `claude` per session: the headline it prints says nothing will happen, and
/// for a while that was all it was.
fn gen_opts(cfg: &NamingConfig, o: NameOpts, fixture: bool) -> naming::GenOpts {
    naming::GenOpts {
        allow_llm: cfg.enabled() && !fixture,
        refresh: o.refresh,
    }
}

pub fn name(target: Option<String>, o: NameOpts) -> Result<()> {
    let cfg = naming_config();
    let how = gen_opts(&cfg, o, discovery::is_fixture());
    let targets: Vec<Session> = match (&target, o.all) {
        (Some(t), false) => vec![discovery::resolve_target(t)?],
        (None, true) => discovery::discover()
            .into_iter()
            .filter(Session::is_derived_name)
            .filter(|s| !o.settled || naming::is_settled(s))
            .collect(),
        (Some(_), true) => {
            return Err(Error::Other("pass a target or --all, not both".into()));
        }
        (None, false) => {
            return Err(Error::Other(
                "name what? pass a session target (sessionId prefix, name, or pid) or --all".into(),
            ));
        }
    };
    if targets.is_empty() {
        println!("no sessions still carry a Claude-derived name — nothing to rename");
        return Ok(());
    }

    let apply = o.apply && !o.dry_run;
    let rename_opts = RenameOpts {
        sync_tmux: !o.no_tmux_sync && cfg.sync_tmux(),
        force: false,
        require_empty: false,
    };
    // Off in config, or a canned fleet: the heuristic answers and no child is
    // ever spawned — `how.allow_llm` is what carries that all the way to
    // `naming::suggest`, which is the only thing that can actually enforce it.
    if !how.allow_llm {
        println!(
            "{}",
            "naming is inert here (fixture mode or naming.enabled = false) — showing the branch/title guess"
                .dimmed()
        );
    }

    // A still-unnamed session alone in a tmux session somebody named takes that
    // name as its title (no model call): the tmux name is derived from the title
    // now, so generating one would clobber the name the user picked.
    let mut results = Vec::new();
    let mut rest = Vec::new();
    for s in targets {
        match title::adoptable_tmux_name(&s) {
            Some(n) => results.push((
                s,
                Ok(naming::Suggestion {
                    name: n,
                    source: naming::NameSource::Tmux,
                    note: None,
                }),
            )),
            None => rest.push(s),
        }
    }
    if !rest.is_empty() {
        results.extend(generate(&rest, &cfg, how));
    }
    for (s, result) in results {
        let was = s.label();
        let suggestion = match result {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{} {}: {}", "✕".red(), was.bold(), e.dimmed());
                continue;
            }
        };
        let new = &suggestion.name;
        let adopt = !o.dry_run && o.adopt_tmux && suggestion.source == naming::NameSource::Tmux;
        if !apply && !adopt {
            println!(
                "{}  →  {}   {}",
                was.dimmed(),
                new.bold(),
                format!("({})", suggestion.source.label()).dimmed()
            );
            continue;
        }
        match apply_rename(&s, new, rename_opts) {
            Ok(outcome @ RenameOutcome::Sent(_)) => {
                println!("{}  →  {}", was.dimmed(), new.bold());
                if let Some(note) = outcome.tmux_note() {
                    println!("   {}", note.dimmed());
                }
            }
            Ok(RenameOutcome::Held(_, why)) => println!("{} {}", "⏸".yellow(), why.dimmed()),
            Err(e) => eprintln!("{} {was}: {e}", "✕".red()),
        }
    }
    Ok(())
}

/// Generate a suggestion per session, two model calls in flight at a time.
/// Order follows `targets` so the output is stable.
fn generate(
    targets: &[Session],
    cfg: &NamingConfig,
    how: naming::GenOpts,
) -> Vec<(Session, std::result::Result<naming::Suggestion, String>)> {
    let (pool, rx) = naming::NamePool::start(cfg.model(), how);
    for s in targets {
        pool.enqueue(naming::NameJob {
            key: s.key(),
            session: s.clone(),
            purpose: naming::Purpose::Bulk,
        });
    }
    let mut by_key: HashMap<String, std::result::Result<naming::Suggestion, String>> =
        HashMap::new();
    // Counted by answers collected, not by messages read: `Unavailable` is a
    // one-off aside and must not consume a session's slot.
    while by_key.len() < targets.len() {
        match rx.recv() {
            Ok(naming::NameMsg::Named {
                key, name, source, ..
            }) => {
                by_key.insert(
                    key,
                    Ok(naming::Suggestion {
                        name,
                        source,
                        note: None,
                    }),
                );
            }
            Ok(naming::NameMsg::Failed { key, err, .. }) => {
                by_key.insert(key, Err(err));
            }
            // Said once per run: the model failed and the names below are the
            // branch/title guess. `⚠` is what the web server parses (lib/autoname.mjs).
            Ok(naming::NameMsg::Unavailable(why)) => {
                eprintln!("{} naming model unavailable: {why}", "⚠".yellow());
                continue;
            }
            // Every worker is gone — nothing more is coming.
            Err(_) => break,
        }
    }
    drop(pool);
    targets
        .iter()
        .map(|s| {
            let r = by_key
                .remove(&s.key())
                .unwrap_or_else(|| Err("no answer from the naming worker".into()));
            (s.clone(), r)
        })
        .collect()
}

/// Everything `spawn` and `handoff` share about *where* the new session lands.
#[derive(Default)]
pub struct SpawnOpts {
    pub dir: Option<String>,
    pub backend: Option<Backend>,
    /// Claude display name for the new session (`claude -n`).
    pub name: Option<String>,
    /// Model for the new session (`<harness> --model <id>`); None = the harness's default.
    pub model: Option<String>,
    /// Fresh spawn's effort override; never changes the harness's saved default.
    pub effort: Option<String>,
    /// Fresh spawn only: bypass permissions (and Codex's sandbox).
    pub skip_permissions: bool,
    /// Which coding agent to launch (default Claude).
    pub harness: Harness,
    pub tmux_session: Option<String>,
    pub window: bool,
    /// The session closes itself once finished ([`crate::core::done`]): tmux, the instruction
    /// below the prompt.
    pub ask_done: bool,
    /// Start linked to Slack: tmux, no prompt at launch — it goes in with the link's intro.
    pub slack: Option<crate::cli::slack::SpawnLink>,
}

impl SpawnOpts {
    /// Validate host-independent flags before local launch or remote dispatch.
    pub fn validate_launch_options(&self, continuing: bool) -> Result<()> {
        if self.effort.is_none() && !self.skip_permissions {
            return Ok(());
        }
        if continuing {
            return Err(Error::tagged(
                "usage",
                "--effort and --skip-permissions cannot be used with --resume or --from",
            ));
        }
        if self.harness == Harness::Pi {
            return Err(Error::tagged(
                "usage",
                "--effort and --skip-permissions require Claude Code or Codex",
            ));
        }
        if let Some(level) = &self.effort
            && !crate::core::effort::valid_level(level)
        {
            return Err(Error::tagged(
                "usage",
                "invalid effort level — lowercase letters only, 1-16 of them",
            ));
        }
        Ok(())
    }

    fn launch_options(&self) -> backend::LaunchOptions<'_> {
        backend::LaunchOptions {
            effort: self.effort.as_deref(),
            skip_permissions: self.skip_permissions,
            options_ended: false,
        }
    }

    /// Fill in the defaults that need the environment: cwd, and the backend we're
    /// sitting in. Also validates, so a bad dir/name fails before anything opens.
    pub(crate) fn resolve(&self) -> Result<(String, Backend, Option<String>)> {
        let dir = self
            .dir
            .as_deref()
            .map(crate::core::tools::expand_tilde)
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| ".".into())
            });
        if !Path::new(&dir).exists() {
            return Err(Error::tagged(
                "dir_missing",
                format!("dir does not exist: {dir}"),
            ));
        }
        let backend = self.backend()?;
        let name = self
            .name
            .as_deref()
            .map(clean_name)
            .transpose()
            .map_err(|e| e.tag("name_invalid"))?;
        Ok((dir, backend, name))
    }

    /// The backend (`--backend`, else [`default_backend`]), refused under `FLEET_PATH_ONLY`
    /// when the spawn could never run there ([`backend::refuse_path_only`]): checked here, so
    /// that a dry run fails the same way, and before a prompt file, a resume stamp, a stack or
    /// a worktree is written for it.
    pub(crate) fn backend(&self) -> Result<Backend> {
        let backend = self.backend.unwrap_or_else(default_backend);
        backend::refuse_path_only(backend::spawn_backend(backend))?;
        Ok(backend)
    }
}

/// Where a new session goes when nobody said: tmux when we are inside tmux, or
/// reached over ssh (a remote host's iTerm is on a screen nobody is looking
/// at), or not on macOS, or under `FLEET_PATH_ONLY` (which refuses iTerm); iTerm otherwise.
fn default_backend() -> Backend {
    if std::env::var_os("TMUX").is_some()
        || std::env::var_os("SSH_CONNECTION").is_some()
        || !cfg!(target_os = "macos")
        || crate::core::tools::path_only()
    {
        Backend::Tmux
    } else {
        Backend::Iterm
    }
}

/// `fleet spawn`. With `json`, stdout carries one object either way: what was spawned
/// ([`spawned_json`]), or `{ ok: false, kind, error }` — and the exit code is non-zero.
pub fn spawn(
    prompt: Option<String>,
    from: Option<String>,
    opts: SpawnOpts,
    json: bool,
) -> Result<()> {
    let out = crate::core::config::get()
        .ensure_spawn_allowed()
        .and_then(|()| opts.validate_launch_options(from.is_some()))
        .and_then(|()| match from {
            Some(src) => spawn_from(&src, prompt, opts, json),
            None => spawn_new(prompt, opts, json),
        });
    if json && let Err(e) = &out {
        println!("{}", spawn_error_json(e, &host_label()));
    }
    out
}

/// The model id a spawn runs, validated (`None` = the harness's default).
fn spawn_model(opts: &SpawnOpts) -> Result<Option<String>> {
    opts.model
        .as_deref()
        .map(clean_model)
        .transpose()
        .map(Option::flatten)
        .map_err(|e| e.tag("model_invalid"))
}

/// Refuse to type a launcher that cannot start: the shell would just print "command not
/// found" in a session that looks spawned. Judged from `dir`, where the shell will run it.
fn require_launcher(harness: Harness, launcher: &str, dir: &str) -> Result<()> {
    if harness::check_launcher(launcher, Path::new(dir)) != harness::LauncherCheck::Missing {
        return Ok(());
    }
    let word = launcher.split_whitespace().next().unwrap_or(launcher);
    let why = if word.contains('/') {
        "is not an executable file (relative to the spawn's --dir)"
    } else if crate::core::tools::path_only() {
        "is not on PATH (FLEET_PATH_ONLY: no login-shell lookup)"
    } else {
        "is neither on PATH nor known to a login shell"
    };
    Err(Error::tagged(
        "harness_missing",
        format!(
            "{} cannot start here: `{word}` {why} (launcher `{launcher}`)",
            harness.label()
        ),
    ))
}

/// `fleet spawn --json` on success. `backend_kind` is the backend a dry run would use; a real
/// spawn reports the one it used.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawned_json(
    host: &str,
    s: Option<&backend::Spawned>,
    backend_kind: Backend,
    dir: &str,
    harness: Harness,
    model: Option<&str>,
    name: Option<&str>,
    command: &str,
    from: Option<serde_json::Value>,
) -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "dry_run": s.is_none(),
        "host": host,
        "backend": s.map_or(backend_kind, |s| s.backend).label(),
        "tmux_session": s.and_then(|s| s.tmux_session.clone()),
        "tmux_window": s.and_then(|s| s.tmux_window.clone()),
        "handle": s.and_then(|s| s.handle.clone()),
        "created_session": s.is_some_and(|s| s.created_session),
        "dir": dir,
        "harness": harness.id(),
        "model": model,
        "name": name,
        "command": s.map(|s| s.command.as_str()).unwrap_or(command),
        "prompt_file": s.and_then(|s| s.prompt_file.clone()),
        "from": from,
    })
}

/// `spawn --json` failed before it reached a host (an unknown `-H`, a `--dir` that cannot
/// travel): print the failure object for `host` and hand the error back.
pub fn spawn_json_failure(e: Error, host: &str) -> Error {
    println!("{}", spawn_error_json(&e, host));
    e
}

/// Longest a remote `spawn --json` may take: the ssh hop, plus a login-shell launcher check.
const REMOTE_SPAWN_TIMEOUT: Duration = Duration::from_secs(90);

/// `fleet -H <host> spawn --json`: run it there and print exactly one object here.
///
/// - `-n`: nothing is contacted; the object names the command that would run.
/// - The host's own `--json` answer is passed through as it is (with its exit code).
/// - ssh failing to connect: `host_unreachable` (exit 4); fleet missing there:
///   `fleet_missing` (127); a hop over [`REMOTE_SPAWN_TIMEOUT`]: `remote_timeout`; anything
///   else that is not a JSON object (an older fleet without `--json`): `remote_failed`; ssh
///   that cannot even be started (not on PATH): `ssh_failed` (exit 1).
pub fn spawn_remote_json(r: &crate::core::hosts::Remote, args: &[String]) -> Result<i32> {
    use crate::core::hosts;
    let c = hosts::ssh_command(
        &r.dest,
        &hosts::remote_fleet_command(r, args),
        hosts::Tty::Never,
    );
    if hosts::dry_run() {
        let v = serde_json::json!({
            "ok": true,
            "dry_run": true,
            "host": r.name,
            "remote": true,
            "command": hosts::display_command(&c),
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(0);
    }
    let out = match hosts::capture_remote(r, args, REMOTE_SPAWN_TIMEOUT) {
        Ok(out) => out,
        // ssh itself could not be started (not installed, not on PATH): still one object.
        Err(e) => {
            return Err(spawn_json_failure(
                Error::tagged("ssh_failed", format!("spawn on {}: {e}", r.name)),
                &r.name,
            ));
        }
    };
    if !out.stderr.trim().is_empty() {
        eprint!("{}", out.stderr);
    }
    let answer = serde_json::from_str::<serde_json::Value>(out.stdout.trim())
        .ok()
        .filter(serde_json::Value::is_object);
    if let (Some(v), false) = (answer, out.timed_out) {
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(out.code.unwrap_or(1));
    }
    let (kind, code) = match (out.timed_out, out.code) {
        (true, _) => ("remote_timeout", 1),
        (_, Some(255)) => ("host_unreachable", hosts::EXIT_UNREACHABLE),
        (_, Some(127)) => ("fleet_missing", 127),
        (_, c) => ("remote_failed", c.filter(|c| *c != 0).unwrap_or(1)),
    };
    let msg = if kind == "host_unreachable" {
        hosts::unreachable_message(r)
    } else {
        format!("spawn on {}: {}", r.name, out.why(r))
    };
    println!(
        "{}",
        spawn_error_json(&Error::tagged(kind, msg.clone()), &r.name)
    );
    eprintln!("fleet: {msg}");
    Ok(code)
}

/// `fleet spawn --json` on failure. `partial`: where the terminal is when it was created before
/// the spawn failed (so the caller can find and close it), else `null`.
pub fn spawn_error_json(e: &Error, host: &str) -> serde_json::Value {
    serde_json::json!({
        "ok": false,
        "host": host,
        "kind": e.kind(),
        "error": e.to_string(),
        "partial": e.partial().map(|p| serde_json::json!({
            "backend": p.backend.label(),
            "tmux_session": p.tmux_session,
            "tmux_window": p.tmux_window,
            "handle": p.handle,
            "created_session": p.created_session,
            "command": p.command,
            "prompt_file": p.prompt_file,
        })),
    })
}

fn spawn_new(prompt: Option<String>, mut opts: SpawnOpts, json: bool) -> Result<()> {
    let (dir, backend_kind, name) = opts.resolve()?;
    let mut model = spawn_model(&opts)?;
    // At its subscription's limit → the fallback harness (core::fallback).
    crate::core::fallback::apply(
        &mut opts.harness,
        &mut model,
        crate::core::fallback::Ctx::Manual,
    )?;
    let prompt = prompt.unwrap_or_default();
    let (prompt, backend_kind) = if opts.ask_done {
        (crate::core::done::with_instruction(&prompt), Backend::Tmux)
    } else {
        (prompt, backend_kind)
    };
    if let Some(link) = &opts.slack {
        return spawn_linked(
            &dir,
            name.as_deref(),
            &prompt,
            model.as_deref(),
            &opts,
            link,
        );
    }
    let launcher = crate::core::gh_identity::wrap_current(
        &opts.harness.with_defaults_unless_effort(
            &opts.harness.command(),
            model.as_deref(),
            opts.effort.is_some(),
        ),
        opts.harness,
    )?;
    let at = Landing {
        dir: &dir,
        backend: backend_kind,
        name: name.as_deref(),
        model: model.as_deref(),
    };
    launch(
        &at,
        Prompt::Inline(&prompt),
        &launcher,
        &opts,
        None,
        json,
        &mut |_| Ok(()),
    )
}

/// Where a spawn goes, as [`SpawnOpts::resolve`] and [`spawn_model`] settled it.
struct Landing<'a> {
    dir: &'a str,
    backend: Backend,
    name: Option<&'a str>,
    model: Option<&'a str>,
}

/// Start `launcher` (or, with `-n`, say what would start) and report it: the tail that a
/// plain `spawn` and `spawn --resume` share. `resumed`: the session id a resume continues.
/// `before_typing`: see [`backend::spawn_hooked`]; success is reported only after it.
fn launch(
    at: &Landing,
    prompt: Prompt,
    launcher: &str,
    opts: &SpawnOpts,
    resumed: Option<&str>,
    json: bool,
    before_typing: &mut dyn FnMut(&backend::Spawned) -> Result<()>,
) -> Result<()> {
    // Codex's `resume -- <id>` has ended the options already: the prompt follows without another `--`.
    let options = backend::LaunchOptions {
        options_ended: resumed.is_some() && opts.harness.resume_ends_options(),
        ..opts.launch_options()
    };
    let with_resumed = |mut v: serde_json::Value| {
        if let Some(id) = resumed {
            v["resumed"] = id.into();
        }
        v
    };
    if crate::core::hosts::dry_run() {
        let line = backend::launch_command_with_options(
            at.dir,
            prompt,
            at.name,
            launcher,
            opts.harness,
            options,
        );
        let backend_kind = backend::spawn_backend(at.backend);
        if json {
            let v = spawned_json(
                &host_label(),
                None,
                backend_kind,
                at.dir,
                opts.harness,
                at.model,
                at.name,
                &line,
                None,
            );
            println!("{}", serde_json::to_string_pretty(&with_resumed(v))?);
        } else {
            println!(
                "dry-run: would spawn a {} session: {line}",
                backend_kind.label()
            );
        }
        return Ok(());
    }
    require_launcher(opts.harness, launcher, at.dir)?;
    let desc = backend::spawn_with_hook(
        at.backend,
        at.dir,
        prompt,
        at.name,
        opts.tmux_session.as_deref(),
        opts.window,
        launcher,
        opts.harness,
        options,
        before_typing,
    )?;
    if json {
        let v = spawned_json(
            &host_label(),
            Some(&desc),
            at.backend,
            at.dir,
            opts.harness,
            at.model,
            at.name,
            "",
            None,
        );
        println!("{}", serde_json::to_string_pretty(&with_resumed(v))?);
        return Ok(());
    }
    match (resumed, prompt) {
        (Some(id), _) => println!("{desc} in {} — resuming {id}", home_rel(at.dir)),
        (None, Prompt::Inline(p)) if !p.is_empty() => {
            println!("{desc} in {} — \"{p}\"", home_rel(at.dir))
        }
        _ => println!("{desc} in {}", home_rel(at.dir)),
    }
    Ok(())
}

/// `spawn --slack`: start in tmux with no prompt, link the session once it has registered, and
/// let the link's intro carry the prompt — so it never works on it before it knows it is in Slack.
fn spawn_linked(
    dir: &str,
    name: Option<&str>,
    prompt: &str,
    model: Option<&str>,
    opts: &SpawnOpts,
    link: &crate::cli::slack::SpawnLink,
) -> Result<()> {
    let launcher = crate::core::gh_identity::wrap_current(
        &opts.harness.with_defaults_unless_effort(
            &opts.harness.command(),
            model,
            opts.effort.is_some(),
        ),
        opts.harness,
    )?;
    if crate::core::hosts::dry_run() {
        let line = backend::launch_command_with_options(
            dir,
            Prompt::Inline(""),
            name,
            &launcher,
            opts.harness,
            opts.launch_options(),
        );
        println!("dry-run: would spawn a tmux session: {line}");
        println!(
            "dry-run: then link it to {} for {}",
            link.url, link.duration
        );
        return Ok(());
    }
    crate::cli::slack::check_linkable()?;
    let tag = crate::core::jobs::Tag::from_env();
    let spawned = backend::spawn_hooked(
        Backend::Tmux,
        dir,
        Prompt::Inline(""),
        name,
        opts.tmux_session.as_deref(),
        false,
        &launcher,
        opts.harness,
        tag.as_ref(),
        opts.launch_options(),
        &mut |_| Ok(()),
    )?;
    println!("{spawned} in {}", home_rel(dir));
    let tmux = spawned
        .tmux_session
        .ok_or_else(|| Error::Other("the session has no tmux session to link".into()))?;
    crate::cli::slack::link_spawned(&tmux, link, prompt)
}

/// A session id `spawn --resume` will type into a shell: ASCII letters, digits and `-`,
/// 1–128 of them, not starting with `-` (Claude's and Codex's ids are UUIDs). The resume
/// line binds it as the id anyway (`--resume=<id>`, `resume -- <id>`); a leading `-` is still
/// refused, as nothing that looks like a flag is a session id.
fn valid_session_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && !id.starts_with('-')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The pid of a live `harness` session with this id, per the lookup `id:<session_id>` targets
/// use, narrowed to that harness: another harness's session with the same id (live, or a
/// stale registry entry) neither is this one nor hides it.
fn live_pid(harness: Harness, id: &str) -> Option<i64> {
    discovery::find_live_id(harness, id).first().map(|s| s.pid)
}

/// `fleet spawn --resume <session_id>`: the harness's own resume of that session (`claude
/// --resume=<id>`, `codex resume -- <id>`) in a new terminal in `--dir`, through the same path
/// as a plain spawn. One session never gets a second process: refused (`session_live`, with
/// its pid) while the session is live, and (`session_starting`) while another resume of it is
/// checking or starting it, or started it and it has not registered yet: while the tmux pane
/// it was typed into still runs it, or for [`lock::RESUME_HOLD`] (see [`lock::Stamp::holds`]).
/// With `json`, one object either way, as [`spawn`].
pub fn spawn_resume(
    id: &str,
    prompt: Option<String>,
    from: bool,
    opts: SpawnOpts,
    json: bool,
) -> Result<()> {
    let mut live = None;
    let out = opts
        .validate_launch_options(true)
        .and_then(|()| resume(id, prompt, from, &opts, json, &mut live));
    if json && let Err(e) = &out {
        let mut v = spawn_error_json(e, &host_label());
        if e.kind() == "session_starting" {
            v["starting"] = lock::resume_host(opts.harness, id).map_or(
                serde_json::Value::Null,
                |(session, pane)| serde_json::json!({ "tmux_session": session, "handle": pane }),
            );
        }
        if let Some(pid) = live {
            v["pid"] = pid.into();
        }
        println!("{v}");
    }
    out
}

fn resume(
    id: &str,
    prompt: Option<String>,
    from: bool,
    opts: &SpawnOpts,
    json: bool,
    live: &mut Option<i64>,
) -> Result<()> {
    if from {
        return Err(Error::tagged(
            "usage",
            "--resume and --from cannot be combined",
        ));
    }
    if opts.ask_done || opts.slack.is_some() {
        return Err(Error::tagged(
            "usage",
            "--resume cannot be combined with --ask-done or --slack",
        ));
    }
    if !valid_session_id(id) {
        return Err(Error::tagged(
            "usage",
            format!(
                "invalid session id \"{id}\" — ASCII letters, digits and - only, 1-128 of them, not starting with -"
            ),
        ));
    }
    if !matches!(opts.harness, Harness::Claude | Harness::Codex) {
        return Err(Error::tagged(
            "harness_unsupported",
            format!("--resume supports claude and codex, not {}", opts.harness),
        ));
    }
    if opts.dir.is_none() {
        return Err(Error::tagged(
            "dir_missing",
            "--resume needs --dir: the directory the session ran in",
        ));
    }
    let (dir, backend_kind, name) = opts.resolve()?;
    let model = spawn_model(opts)?;
    // The resumed session's next message, as the harness's own resume takes one (empty: none).
    let prompt = prompt.unwrap_or_default();
    // Held from the liveness check through the start, so a second fleet cannot pass the
    // check meanwhile; its stamp holds the session after, until it registers.
    let starting = || {
        Error::tagged(
            "session_starting",
            format!(
                "session {id} is already being resumed and has not registered yet — select it once it does"
            ),
        )
    };
    // A dry run only looks: it claims nothing and writes nothing.
    let held = if crate::core::hosts::dry_run() {
        None
    } else {
        match lock::reserve_resume(opts.harness, id) {
            Ok(r) => Some(r),
            Err(lock::LockError::Busy) => return Err(starting()),
            Err(lock::LockError::Io(e)) => return Err(e.into()),
        }
    };
    if let Some(pid) = live_pid(opts.harness, id) {
        *live = Some(pid);
        return Err(Error::tagged(
            "session_live",
            format!("session {id} is already live (pid {pid}) — select it instead"),
        ));
    }
    let recent = match &held {
        Some(r) => r.starting(),
        None => lock::resume_starting(opts.harness, id),
    };
    if recent {
        return Err(starting());
    }
    let launcher = crate::core::gh_identity::wrap_current(
        &opts
            .harness
            .resume_command(&opts.harness.command(), model.as_deref(), id),
        opts.harness,
    )?;
    let at = Landing {
        dir: &dir,
        backend: backend_kind,
        name: name.as_deref(),
        model: model.as_deref(),
    };
    let Some(held) = held else {
        return launch(
            &at,
            Prompt::Inline(&prompt),
            &launcher,
            opts,
            Some(id),
            json,
            &mut |_| Ok(()),
        );
    };
    // The stamp is down before anything is typed (a process killed after this still leaves
    // the session reserved), and success is printed only after it names the host.
    held.claim()?;
    let mut host = |s: &backend::Spawned| match &s.handle {
        Some(pane) if s.backend == Backend::Tmux => Ok(held.host(pane)?),
        _ => Ok(()),
    };
    let out = launch(
        &at,
        Prompt::Inline(&prompt),
        &launcher,
        opts,
        Some(id),
        json,
        &mut host,
    );
    // No terminal was created, so nothing started: free the session for the next resume. Once
    // a terminal exists the resume may be running in it, and the stamp stays.
    if let Err(e) = &out
        && e.partial().is_none()
        && let Err(w) = held.release()
    {
        eprintln!("warning: cannot release the resume of {id}: {w}");
    }
    out
}

/// `spawn --from <session>`: a new session in the source's cwd (on this host — `-H` already
/// brought us to the source's host) whose first prompt is the brief's continue prompt, plus
/// `extra` (the task; the default one when empty) below its separator. The prompt goes through a file, like a handoff brief: it is
/// multi-line, and the file stays as the record of what was handed on.
fn spawn_from(source: &str, extra: Option<String>, mut opts: SpawnOpts, json: bool) -> Result<()> {
    let c = crate::cli::brief::continue_from(source)?;
    if opts.dir.is_none() {
        opts.dir = Some(c.cwd.clone().ok_or_else(|| {
            Error::tagged(
                "dir_missing",
                format!("no working directory known for {} — pass --dir", c.label),
            )
        })?);
    }
    let (dir, backend_kind, name) = opts.resolve()?;
    let mut model = spawn_model(&opts)?;
    // At its subscription's limit → the fallback harness (core::fallback).
    crate::core::fallback::apply(
        &mut opts.harness,
        &mut model,
        crate::core::fallback::Ctx::Manual,
    )?;
    let from = serde_json::json!({ "session_id": c.id, "label": c.label });
    let task = extra.as_deref().map(str::trim).filter(|e| !e.is_empty());
    let text = format!(
        "{}\n\n{}",
        c.prompt,
        task.unwrap_or(crate::core::brief::CONTINUE_DEFAULT_TASK)
    );
    let now = chrono::Local::now();
    let short: String = c.id.chars().take(8).collect();
    let path = handoff_dir().join(format!(
        "{}-continue-{short}.md",
        now.format("%Y%m%d-%H%M%S")
    ));
    let path_s = path.display().to_string();
    let launcher = crate::core::gh_identity::wrap_current(
        &opts.harness.with_defaults_unless_effort(
            &opts.harness.command(),
            model.as_deref(),
            opts.effort.is_some(),
        ),
        opts.harness,
    )?;
    if crate::core::hosts::dry_run() {
        let line = backend::launch_command(
            &dir,
            Prompt::File(&path_s),
            name.as_deref(),
            &launcher,
            opts.harness,
        );
        let backend_kind = backend::spawn_backend(backend_kind);
        if json {
            let mut v = spawned_json(
                &host_label(),
                None,
                backend_kind,
                &dir,
                opts.harness,
                model.as_deref(),
                name.as_deref(),
                &line,
                Some(from),
            );
            v["prompt_file"] = path_s.clone().into();
            println!("{}", serde_json::to_string_pretty(&v)?);
            return Ok(());
        }
        println!(
            "dry-run: would spawn a {} session continuing {}: {line}",
            backend_kind.label(),
            c.label
        );
        println!(
            "dry-run: first prompt ({} — not written):\n{text}",
            home_rel(&path_s)
        );
        return Ok(());
    }
    require_launcher(opts.harness, &launcher, &dir)?;
    std::fs::create_dir_all(handoff_dir())?;
    std::fs::write(&path, &text)?;
    let desc = backend::spawn(
        backend_kind,
        &dir,
        Prompt::File(&path_s),
        name.as_deref(),
        opts.tmux_session.as_deref(),
        opts.window,
        &launcher,
        opts.harness,
    )?;
    if json {
        let v = spawned_json(
            &host_label(),
            Some(&desc),
            backend_kind,
            &dir,
            opts.harness,
            model.as_deref(),
            name.as_deref(),
            "",
            Some(from),
        );
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    println!(
        "{} {desc} in {} — continuing {} (prompt: {})",
        "→".cyan(),
        home_rel(&dir),
        c.label.bold(),
        home_rel(&path_s).dimmed()
    );
    Ok(())
}

// --- handoff -----------------------------------------------------------------

/// Where handoff briefs are kept. They outlive the spawn on purpose: the record
/// of what was handed off, and a file the new session can re-read at any point.
pub(crate) fn handoff_dir() -> PathBuf {
    claude_home().join("fleet-handoffs")
}

/// A filename-safe stem from the brief's first line. Shares its slugger with
/// the name generator — two spellings of "make this safe to use as a name" is
/// one too many.
fn slug(text: &str) -> String {
    let out = naming::slugify(text, 40);
    if out.is_empty() {
        "handoff".into()
    } else {
        out
    }
}

/// The text the receiving session wakes up to: a line of provenance, then the brief.
fn compose(brief: &str, dir: &str, from: Option<&Session>, stamp: &str) -> String {
    let origin = match from {
        Some(s) => format!(
            "another Claude session ({}, in {})",
            s.label(),
            s.cwd.as_deref().map(home_rel).unwrap_or_else(|| "?".into())
        ),
        None => "another Claude session".to_string(),
    };
    let reply = from
        .map(|s| {
            format!(
                "\nWhen you're done (or blocked), report back with: `fleet send {} \"<your update>\"`.\n",
                s.label()
            )
        })
        .unwrap_or_default();
    format!(
        "You're picking up work handed off from {origin} at {stamp}. \
You're running in {}. Work autonomously within the brief below — where it sets a \
scope or a constraint, that wins over your defaults.\n{reply}\n--- Brief ---\n\n{}\n",
        home_rel(dir),
        brief.trim()
    )
}

/// Read the brief from an explicit argument, a file (`-` = stdin), or piped stdin.
fn read_brief(brief: Option<String>, file: Option<String>) -> Result<String> {
    let text = match (brief, file) {
        (Some(b), _) => b,
        (None, Some(f)) if f == "-" => read_stdin()?,
        (None, Some(f)) => std::fs::read_to_string(&f)
            .map_err(|e| Error::Other(format!("cannot read brief from {f}: {e}")))?,
        (None, None) => read_stdin()?,
    };
    if text.trim().is_empty() {
        return Err(Error::Other(
            "empty brief — pass it as an argument, via --file, or on stdin".into(),
        ));
    }
    Ok(text)
}

fn read_stdin() -> Result<String> {
    let mut buf = String::new();
    std::io::stdin().read_to_string(&mut buf)?;
    Ok(buf)
}

/// Same directory, whether or not symlinks and trailing slashes agree.
fn same_dir(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| PathBuf::from(p))
            .display()
            .to_string()
    };
    norm(a) == norm(b)
}

/// Poll the registry for the session that just appeared in `dir`. Claude takes a
/// few seconds to register, so this is worth waiting on — it gives the caller a
/// name to `peek`/`send` with instead of "go look for it".
pub(crate) fn await_new_session(
    before: &HashSet<String>,
    dir: &str,
    timeout: Duration,
) -> Option<Session> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(700));
        if let Some(s) = discovery::discover().into_iter().find(|s| {
            !before.contains(&s.key()) && s.cwd.as_deref().is_some_and(|c| same_dir(c, dir))
        }) {
            return Some(s);
        }
    }
    None
}

pub fn handoff(
    brief: Option<String>,
    file: Option<String>,
    opts: SpawnOpts,
    wait: bool,
) -> Result<()> {
    crate::core::config::get().ensure_spawn_allowed()?;
    let brief = read_brief(brief, file)?;
    let (dir, backend_kind, name) = opts.resolve()?;
    let model = opts
        .model
        .as_deref()
        .map(clean_model)
        .transpose()?
        .flatten();
    // At its subscription's limit → the fallback harness (core::fallback).
    let mut opts = opts;
    let mut model = model;
    crate::core::fallback::apply(
        &mut opts.harness,
        &mut model,
        crate::core::fallback::Ctx::Manual,
    )?;

    let from = discovery::origin();
    let now = chrono::Local::now();
    let text = compose(
        &brief,
        &dir,
        from.as_ref(),
        &now.format("%Y-%m-%d %H:%M").to_string(),
    );

    let path = handoff_dir().join(format!(
        "{}-{}.md",
        now.format("%Y%m%d-%H%M%S"),
        slug(&brief)
    ));
    if crate::core::hosts::dry_run() {
        let launcher = crate::core::gh_identity::wrap_current(
            &opts.harness.with_defaults_unless_effort(
                &opts.harness.command(),
                model.as_deref(),
                opts.effort.is_some(),
            ),
            opts.harness,
        )?;
        let path_s = path.display().to_string();
        let line = backend::launch_command(
            &dir,
            Prompt::File(&path_s),
            name.as_deref(),
            &launcher,
            opts.harness,
        );
        println!(
            "dry-run: would hand off to a {} session: {line}",
            backend_kind.label()
        );
        println!(
            "dry-run: brief ({} — not written):\n{text}",
            home_rel(&path_s)
        );
        return Ok(());
    }
    std::fs::create_dir_all(handoff_dir())?;
    std::fs::write(&path, &text)?;

    let before: HashSet<String> = discovery::discover().iter().map(Session::key).collect();
    let launcher = crate::core::gh_identity::wrap_current(
        &opts.harness.with_defaults_unless_effort(
            &opts.harness.command(),
            model.as_deref(),
            opts.effort.is_some(),
        ),
        opts.harness,
    )?;
    let desc = backend::spawn(
        backend_kind,
        &dir,
        Prompt::File(&path.display().to_string()),
        name.as_deref(),
        opts.tmux_session.as_deref(),
        opts.window,
        &launcher,
        opts.harness,
    )?;
    println!(
        "{} {desc} in {} — brief: {}",
        "→".cyan(),
        home_rel(&dir),
        home_rel(&path.display().to_string()).dimmed()
    );

    if wait {
        // Returns as soon as the session appears; the ceiling only bites when the
        // spawn failed. A cold Claude boot behind a profile that loads secrets is
        // comfortably past 30s, so don't set this tight.
        match await_new_session(&before, &dir, Duration::from_secs(75)) {
            Some(s) => println!(
                "  picked up as {} — steer it with `fleet send {} \"…\"`",
                s.label().bold(),
                s.label()
            ),
            None => println!("  (not registered yet — `fleet list` in a moment)"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_json_has_the_contract_fields() {
        let s = backend::Spawned {
            backend: Backend::Tmux,
            desc: "spawned tmux session api".into(),
            tmux_session: Some("api".into()),
            tmux_window: Some("api:0".into()),
            handle: Some("%3".into()),
            created_session: true,
            command: "cd '/w' && codex -- 'go'".into(),
            prompt_file: None,
        };
        let v = spawned_json(
            "laptop",
            Some(&s),
            Backend::Tmux,
            "/w",
            Harness::Codex,
            Some("gpt-6"),
            Some("api"),
            "",
            None,
        );
        assert_eq!(
            v,
            serde_json::json!({
                "ok": true, "dry_run": false, "host": "laptop", "backend": "tmux",
                "tmux_session": "api", "tmux_window": "api:0", "handle": "%3",
                "created_session": true, "dir": "/w", "harness": "codex", "model": "gpt-6",
                "name": "api", "command": "cd '/w' && codex -- 'go'", "prompt_file": null,
                "from": null,
            })
        );
        let e = Error::tagged("name_taken", "taken");
        assert_eq!(
            spawn_error_json(&e, "laptop"),
            serde_json::json!({ "ok": false, "host": "laptop", "kind": "name_taken", "error": "taken", "partial": null })
        );
        // The terminal exists although the spawn failed: where it is comes along.
        let e = Error::Partial {
            source: Box::new(Error::tagged("backend_failed", "send-keys failed")),
            partial: Box::new(s.clone()),
        };
        let v = spawn_error_json(&e, "laptop");
        assert_eq!(v["kind"], "backend_failed");
        assert_eq!(v["error"], "send-keys failed");
        assert_eq!(
            v["partial"],
            serde_json::json!({
                "backend": "tmux", "tmux_session": "api", "tmux_window": "api:0", "handle": "%3",
                "created_session": true, "command": "cd '/w' && codex -- 'go'", "prompt_file": null,
            })
        );
        assert_eq!(e.tag("other").kind(), "backend_failed");
        // Untagged failures still say what they are.
        let e = Error::Other("boom".into());
        assert_eq!(spawn_error_json(&e, "laptop")["kind"], "other");
        assert_eq!(e.tag("backend_failed").kind(), "backend_failed");
        assert_eq!(
            Error::tagged("dir_missing", "x").tag("other").kind(),
            "dir_missing"
        );
    }

    // `enabled = false` printed "nothing will happen here" and then spawned a
    // `claude` per session anyway: nothing carried the setting past this point.
    #[test]
    fn naming_disabled_in_config_never_allows_the_model() {
        let off = NamingConfig {
            enabled: Some(false),
            ..Default::default()
        };
        assert!(!gen_opts(&off, NameOpts::default(), false).allow_llm);
        // A fixture is the other way to make it inert.
        assert!(!gen_opts(&NamingConfig::default(), NameOpts::default(), true).allow_llm);
        // The default is the feature doing its job.
        assert!(gen_opts(&NamingConfig::default(), NameOpts::default(), false).allow_llm);
        // …and `--refresh` rides along.
        let refresh = NameOpts {
            refresh: true,
            ..Default::default()
        };
        assert!(gen_opts(&NamingConfig::default(), refresh, false).refresh);
        assert!(!gen_opts(&NamingConfig::default(), NameOpts::default(), false).refresh);
    }

    // A name goes out as `/rename <name>` into a live TUI and then becomes a
    // tmux session name, so neither end wants 300 characters of it.
    #[test]
    fn names_are_trimmed_validated_and_capped() {
        assert_eq!(clean_name("  cache-warmup  ").unwrap(), "cache-warmup");
        assert!(clean_name("   ").is_err());
        assert!(clean_name("two\nlines").is_err());
        let long = clean_name(&"a".repeat(300)).unwrap();
        assert_eq!(long.chars().count(), MAX_RENAME);
        // Character-counted: a multi-byte name must not be split mid-codepoint.
        let wide = clean_name(&"é".repeat(300)).unwrap();
        assert_eq!(wide.chars().count(), MAX_RENAME);
    }

    // The id is typed into a shell after `--model`: nothing but the id charset gets through.
    #[test]
    fn model_ids_are_validated_and_quoted() {
        assert_eq!(
            clean_model("  claude-sonnet-5 ").unwrap().as_deref(),
            Some("claude-sonnet-5")
        );
        assert_eq!(
            clean_model("claude-opus-5-5[1m]").unwrap().as_deref(),
            Some("claude-opus-5-5[1m]")
        );
        assert_eq!(clean_model("  ").unwrap(), None);
        for bad in ["a b", "x';id'", "$(id)", "a;b", "`id`", &"x".repeat(101)] {
            assert!(clean_model(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn slugs_come_from_the_first_meaningful_line() {
        assert_eq!(
            slug("# Fix the flaky login test\n\nmore"),
            "fix-the-flaky-login-test"
        );
        assert_eq!(slug("\n\nCache warmup: scale it"), "cache-warmup-scale-it");
        assert_eq!(slug("!!! ???"), "handoff");
        assert!(slug(&"word ".repeat(50)).len() <= 40);
    }

    #[test]
    fn brief_carries_provenance_and_the_reply_path() {
        let text = compose("Do the thing.", "/tmp", None, "2026-08-17 10:00");
        assert!(text.contains("handed off from another Claude session"));
        assert!(text.contains("Do the thing."));
        // No known origin -> nothing to report back to.
        assert!(!text.contains("fleet send"));
    }

    #[test]
    fn known_origin_gets_a_report_back_instruction() {
        let from = Session {
            pid: 1,
            session_id: Some("abcdef123".into()),
            name: Some("app-f9".into()),
            cwd: Some("/tmp".into()),
            status: "busy".into(),
            updated_at: None,
            tty: None,
            backend: Backend::Iterm,
            handle: None,
            tab: None,
            tmux_session: None,
            name_source: None,
            waiting_for: None,
            title: None,
            gen_title: None,
            display_title: None,
            host: None,
            context: None,
            stack: None,
            ..Default::default()
        };
        let text = compose("Do it.", "/tmp", Some(&from), "2026-08-17 10:00");
        assert!(text.contains("(app-f9, in /tmp)"));
        assert!(text.contains("fleet send app-f9"));
    }

    #[test]
    fn brief_sources_are_ordered_and_validated() {
        assert_eq!(
            read_brief(Some("inline".into()), Some("/nope".into())).unwrap(),
            "inline"
        );
        assert!(read_brief(Some("   ".into()), None).is_err());
        assert!(read_brief(None, Some("/definitely/not/here.md".into())).is_err());
    }
}
