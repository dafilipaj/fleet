//! Speech to text through OpenAI's transcription endpoint (`fleet transcribe`): the CLI twin of
//! the web server's `web/lib/transcribe.mjs`, with the same key, prompt and checks, so any view
//! on fleet (the web UI, another app) can turn a recording into text through the CLI.
//!
//! The key is `$OPENAI_SPEECH_TO_TEXT_API_KEY`, else (macOS) the Keychain item of that name. It
//! reaches curl on its stdin (`-K -`), never on a command line, and is never printed.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::core::tools;

/// The env var and Keychain item (service name) holding the OpenAI key, as the web server reads it.
pub const KEY_NAME: &str = "OPENAI_SPEECH_TO_TEXT_API_KEY";
/// The web server's default transcription model.
pub const DEFAULT_MODEL: &str = "gpt-4o-transcribe";
/// OpenAI's limit for one file.
pub const MAX_BYTES: u64 = 25 * 1024 * 1024;
const HINT_MAX: usize = 400;
const TIMEOUT_SECS: u64 = 120;
const DEFAULT_API: &str = "https://api.openai.com/v1";
// Faster than anyone speaks (Croatian or English run 2–4 words a second): text the model made
// up, typically a sentence strung from the prompt over a near-empty recording.
const MAX_WORDS_PER_SECOND: f64 = 6.0;

/// Steers the model: Latin script for Croatian (it otherwise drifts to Cyrillic), and the
/// vocabulary of a coding session. Word for word the web server's `BASE_PROMPT`.
pub const BASE_PROMPT: &str = "Glasovna poruka za AI coding agenta, hrvatski ili engleski, latinica. Pojmovi: Claude, fleet, tmux, commit, PR, branch.";

/// One recording to transcribe.
pub struct Request<'a> {
    pub file: &'a Path,
    pub hint: Option<&'a str>,
    /// The recording's length as the recorder measured it (the made-up-text check).
    pub duration_ms: Option<u64>,
    pub model: &'a str,
}

/// What came back: the text, or nothing with the reason fleet dropped it.
#[derive(Debug, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
    pub model: String,
    /// `prompt_echo` or `too_fast` when the model's text was dropped (`text` is then empty).
    pub dropped: Option<&'static str>,
}

/// A failure a caller can branch on: a stable `kind`, a sentence for people, and the HTTP
/// status of an answer OpenAI refused (`rejected`).
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub kind: &'static str,
    pub message: String,
    pub status: Option<u16>,
}

fn fail(kind: &'static str, message: impl Into<String>) -> Failure {
    Failure {
        kind,
        message: message.into(),
        status: None,
    }
}

/// The MIME type sent for a recording, and the file name's extension OpenAI is shown, by the
/// file's own extension (case ignored); `None` for anything that isn't audio we know.
pub fn audio_type(file: &Path) -> Option<(&'static str, &'static str)> {
    let ext = file.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "webm" => ("audio/webm", "webm"),
        "ogg" => ("audio/ogg", "ogg"),
        "m4a" | "mp4" => ("audio/mp4", "m4a"),
        "mp3" => ("audio/mpeg", "mp3"),
        "wav" => ("audio/wav", "wav"),
        _ => return None,
    })
}

/// The prompt: the base vocabulary, then the hint on one line (whitespace runs collapsed,
/// trimmed, capped at 400 characters).
pub fn build_prompt(hint: Option<&str>) -> String {
    let extra: String = hint
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(HINT_MAX)
        .collect();
    if extra.is_empty() {
        BASE_PROMPT.to_string()
    } else {
        format!("{BASE_PROMPT} {extra}")
    }
}

/// Lowercase letters and digits, every other run collapsed to one space, trimmed.
fn flat(s: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in s.to_lowercase().chars() {
        if c.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out
}

/// The hyphenated words of `s` (`fix-auth-login`): letters or digits joined by single hyphens,
/// two parts or more, matched left to right as the web server's regex does.
fn hyphenated(s: &str) -> Vec<String> {
    let c: Vec<char> = s.chars().collect();
    let run = |mut i: usize| {
        while i < c.len() && c[i].is_alphanumeric() {
            i += 1;
        }
        i
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if !c[i].is_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = run(i);
        let first = end;
        let mut parts = 1;
        while end + 1 < c.len() && c[end] == '-' && c[end + 1].is_alphanumeric() {
            end = run(end + 1);
            parts += 1;
        }
        if parts >= 2 {
            out.push(c[start..end].iter().collect());
            i = end;
        } else {
            i = first;
        }
    }
    out
}

/// Whether `text` came from the prompt, not from speech. On silence (a muted mic, an empty
/// recording) the model answers with the prompt itself, or with prose strung from its terms: a
/// transcript inside the prompt, one containing the prompt's opening, or one naming three or
/// more of its hyphenated terms (session names, which nobody reads out in a row).
pub fn prompt_echo(text: &str, prompt: &str) -> bool {
    let t = flat(text);
    let p = flat(prompt);
    if t.is_empty() || p.is_empty() {
        return false;
    }
    if t.chars().count() >= 20 && p.contains(&t) {
        return true;
    }
    let opening: String = p.chars().take(30).collect();
    if t.contains(&opening) {
        return true;
    }
    let said = text.to_lowercase();
    let mut terms = hyphenated(&prompt.to_lowercase());
    terms.sort();
    terms.dedup();
    terms
        .iter()
        .filter(|term| said.contains(term.as_str()))
        .count()
        >= 3
}

/// Whether `text` is more words than `duration_ms` of audio can hold. Unknown (or zero)
/// duration: never. A few words are always believable.
pub fn too_fast(text: &str, duration_ms: Option<u64>) -> bool {
    let Some(ms) = duration_ms.filter(|&ms| ms > 0) else {
        return false;
    };
    let words = text.split_whitespace().count();
    words > 3 && words as f64 / (ms as f64 / 1000.0).max(0.1) > MAX_WORDS_PER_SECOND
}

/// The key: the env var, else (macOS) `security find-generic-password -s <KEY_NAME> -w`.
pub fn key() -> Option<String> {
    if let Some(k) = std::env::var(KEY_NAME)
        .ok()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
    {
        return Some(k);
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    let o = Command::new("security")
        .args(["find-generic-password", "-s", KEY_NAME, "-w"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|k| !k.is_empty())
}

fn api_base() -> String {
    std::env::var("FLEET_OPENAI_API")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_API.to_string())
        .trim_end_matches('/')
        .to_string()
}

fn curl_bin() -> String {
    match std::env::var_os("FLEET_CURL").filter(|p| !p.is_empty()) {
        Some(p) => p.to_string_lossy().into_owned(),
        None => tools::resolve_binary("curl", None),
    }
}

/// `s` inside a curl config's or form part's double quotes.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Check the recording, send it, and read the answer.
pub fn transcribe(r: &Request) -> Result<Transcript, Failure> {
    let Some((mime, ext)) = audio_type(r.file) else {
        return Err(fail(
            "unsupported_audio",
            "expected a recording: .webm, .ogg, .m4a, .mp4, .mp3 or .wav",
        ));
    };
    let meta = std::fs::metadata(r.file)
        .ok()
        .filter(|m| m.is_file())
        .ok_or_else(|| fail("not_found", format!("no such file: {}", r.file.display())))?;
    if meta.len() == 0 {
        return Err(fail("empty_audio", "the recording is empty"));
    }
    if meta.len() > MAX_BYTES {
        return Err(fail(
            "too_large",
            format!(
                "the recording is too large (max {} MB)",
                MAX_BYTES / 1024 / 1024
            ),
        ));
    }
    let key = key().ok_or_else(|| {
        fail(
            "no_key",
            format!("no OpenAI key: set {KEY_NAME}, or add a Keychain item of that name"),
        )
    })?;
    let prompt = build_prompt(r.hint);
    let (status, body) = post(r, mime, ext, &prompt, &key)?;
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    match status {
        200..=299 => {}
        429 => return Err(fail("rate_limited", "OpenAI is rate limiting this key")),
        401 | 403 => return Err(fail("key_refused", "OpenAI refused the key")),
        _ => {
            return Err(Failure {
                kind: "rejected",
                message: v["error"]["message"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("HTTP {status}")),
                status: Some(status),
            });
        }
    }
    let Some(text) = v["text"].as_str() else {
        return Err(fail("bad_response", "OpenAI's answer has no text"));
    };
    let text = text.trim();
    let dropped = if prompt_echo(text, &prompt) {
        Some("prompt_echo")
    } else if too_fast(text, r.duration_ms) {
        Some("too_fast")
    } else {
        None
    };
    Ok(Transcript {
        text: if dropped.is_some() {
            String::new()
        } else {
            text.to_string()
        },
        model: r.model.to_string(),
        dropped,
    })
}

/// POST the recording with curl: the key in its config on stdin, the answer's status and body.
fn post(
    r: &Request,
    mime: &str,
    ext: &str,
    prompt: &str,
    key: &str,
) -> Result<(u16, String), Failure> {
    let url = format!("{}/audio/transcriptions", api_base());
    let file = format!(
        "file=@{};type={mime};filename=voice.{ext}",
        quoted(&r.file.to_string_lossy())
    );
    let mut c = Command::new(curl_bin());
    c.args(["-gsS", "--max-time"])
        .arg(TIMEOUT_SECS.to_string())
        .args(["-K", "-", "-w", "\n%{http_code}"])
        .arg("--form-string")
        .arg(format!("model={}", r.model))
        .arg("--form-string")
        .arg(format!("prompt={prompt}"))
        .args(["--form-string", "response_format=json", "-F"])
        .arg(file)
        .arg(&url)
        .env("PATH", tools::search_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let unreachable = |e: std::io::Error| fail("unreachable", format!("curl: {e}"));
    let mut child = c.spawn().map_err(unreachable)?;
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| fail("unreachable", "curl: no stdin"))?;
        let cfg = format!(
            "header = {}\nheader = {}\n",
            quoted(&format!("Authorization: Bearer {key}")),
            quoted(&format!("User-Agent: fleet/{}", env!("CARGO_PKG_VERSION")))
        );
        stdin.write_all(cfg.as_bytes()).map_err(unreachable)?;
    }
    let out = child.wait_with_output().map_err(unreachable)?;
    if !out.status.success() {
        // curl's 28 is its own time limit; anything else is the way there.
        return Err(if out.status.code() == Some(28) {
            fail(
                "timeout",
                format!("OpenAI did not answer within {TIMEOUT_SECS}s"),
            )
        } else {
            fail(
                "unreachable",
                format!(
                    "could not reach OpenAI: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            )
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", &text));
    let status = code
        .trim()
        .parse::<u16>()
        .map_err(|_| fail("bad_response", "curl gave no HTTP status"))?;
    Ok((status, body.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_type_by_extension() {
        assert_eq!(
            audio_type(Path::new("a/take.WEBM")),
            Some(("audio/webm", "webm"))
        );
        assert_eq!(audio_type(Path::new("x.mp4")), Some(("audio/mp4", "m4a")));
        assert_eq!(audio_type(Path::new("x.mp3")), Some(("audio/mpeg", "mp3")));
        assert_eq!(audio_type(Path::new("x.txt")), None);
        assert_eq!(audio_type(Path::new("webm")), None);
    }

    // web/tests/transcribe.test.mjs: 'buildPrompt appends the hint on one line, capped'
    #[test]
    fn build_prompt_appends_the_hint_on_one_line_capped() {
        assert_eq!(build_prompt(None), BASE_PROMPT);
        assert_eq!(build_prompt(Some("  \n ")), BASE_PROMPT);
        assert_eq!(
            build_prompt(Some(" fix-login\n\tlookout  repo ")),
            format!("{BASE_PROMPT} fix-login lookout repo")
        );
        let long = "a".repeat(900);
        assert_eq!(
            build_prompt(Some(&long)).chars().count(),
            BASE_PROMPT.chars().count() + 1 + 400
        );
    }

    // web/tests/transcribe.test.mjs: 'promptEcho catches the prompt coming back instead of speech'
    #[test]
    fn prompt_echo_catches_the_prompt_coming_back() {
        let prompt = build_prompt(Some(
            "operator, fix-auth-login, api-rate-limits, web-dark-mode, em-weekly",
        ));
        assert!(prompt_echo(&prompt, &prompt));
        let head: String = prompt.chars().take(200).collect();
        assert!(prompt_echo(&head, &prompt));
        assert!(prompt_echo(
            "Treba poboljšati fix-auth-login, a zatim api-rate-limits i web-dark-mode.",
            &prompt
        ));
        assert!(!prompt_echo(
            "Pogledaj fix-auth-login i javi što je s api-rate-limits.",
            &prompt
        ));
        assert!(!prompt_echo("Claude", &prompt));
        assert!(!prompt_echo("", &prompt));
    }

    // web/tests/transcribe.test.mjs: 'tooFastForAudio flags more words than the recording can hold'
    #[test]
    fn too_fast_flags_more_words_than_the_recording_can_hold() {
        assert!(too_fast(
            "Coud možete li pregledati našu novu reviziju API-ja, public-plain-specs?",
            Some(700)
        ));
        assert!(!too_fast(
            "Imamo kakvih quick winova danas, skeniraj mi inbox.",
            Some(3500)
        ));
        assert!(!too_fast("Da, mergeaj.", Some(400)));
        assert!(!too_fast(
            "Coud možete li pregledati našu novu reviziju API-ja?",
            None
        ));
        assert!(!too_fast(
            "Coud možete li pregledati našu novu reviziju API-ja?",
            Some(0)
        ));
    }

    #[test]
    fn hyphenated_terms_match_the_web_regex() {
        assert_eq!(
            hyphenated("a fix-auth-login, b--c d-e x-"),
            vec!["fix-auth-login", "d-e"]
        );
    }

    #[test]
    fn quoted_escapes_quotes_and_backslashes() {
        assert_eq!(quoted(r#"a "b" \c"#), r#""a \"b\" \\c""#);
    }
}
