//! `fleet transcribe` against a fake `curl` (FLEET_CURL) and a fake `security`: what is sent,
//! the key staying off the command line, the checks that drop made-up text, each failure kind.
//! Nothing reaches OpenAI.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use common::Env;
use serde_json::{Value, json};

const TOKEN: &str = "sk-test-secret";
const BASE: &str = "Glasovna poruka za AI coding agenta, hrvatski ili engleski, latinica. Pojmovi: Claude, fleet, tmux, commit, PR, branch.";

fn exe(path: &std::path::Path, script: &str) {
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A `curl` that logs each argument on its own line (`args`) and its stdin (`stdin`), then
/// answers with `reply` (a body, then `\n<status>`), or exits with the code in `exit`.
fn fake_curl(env: &Env) -> PathBuf {
    let dir = env.dir.path().display();
    let p = env.path("curl");
    exe(
        &p,
        &format!(
            r#"#!/bin/sh
cat > {dir}/stdin
for a in "$@"; do printf '%s\n' "$a"; done > {dir}/args
[ -e {dir}/exit ] && {{ echo "curl: failed" >&2; exit $(cat {dir}/exit); }}
cat {dir}/reply
"#
        ),
    );
    p
}

fn reply(env: &Env, body: &str, status: u16) {
    std::fs::write(env.path("reply"), format!("{body}\n{status}")).unwrap();
}

fn take(env: &Env, name: &str, bytes: &[u8]) -> PathBuf {
    let p = env.path(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

/// `fleet transcribe …` with the fake curl, a test address and the key in the environment.
fn cmd(env: &Env, args: &[&str]) -> assert_cmd::Command {
    let curl = fake_curl(env);
    let mut c = env.cmd();
    c.env("FLEET_CURL", curl)
        .env("FLEET_OPENAI_API", "https://api.example.test/v1/")
        .env("OPENAI_SPEECH_TO_TEXT_API_KEY", TOKEN)
        .arg("transcribe")
        .args(args);
    c
}

fn args(env: &Env) -> Vec<String> {
    std::fs::read_to_string(env.path("args"))
        .map(|s| s.lines().map(String::from).collect())
        .unwrap_or_default()
}

fn stdin(env: &Env) -> String {
    std::fs::read_to_string(env.path("stdin")).unwrap_or_default()
}

/// Its JSON on stdout (Null when none) and exit code; takes a command or a `&mut` to one.
fn run<C: std::borrow::BorrowMut<assert_cmd::Command>>(mut c: C) -> (Value, i32) {
    let out = c.borrow_mut().output().unwrap();
    let v = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    (v, out.status.code().unwrap_or(-1))
}

/// The value after `flag` in curl's arguments, for each time it appears.
fn after(a: &[String], flag: &str) -> Vec<String> {
    a.windows(2)
        .filter(|w| w[0] == flag)
        .map(|w| w[1].clone())
        .collect()
}

#[test]
fn sends_model_prompt_and_file_with_the_key_only_on_stdin() {
    let env = Env::new();
    let file = take(&env, "take.webm", b"OggS-ish");
    reply(&env, r#"{"text":"  Pokreni testove u Lookoutu.  "}"#, 200);
    let (v, code) = run(cmd(
        &env,
        &[
            file.to_str().unwrap(),
            "--hint",
            " fix-login\n\tagents-lookout ",
            "--json",
        ],
    ));
    assert_eq!(code, 0);
    assert_eq!(
        v,
        json!({ "ok": true, "text": "Pokreni testove u Lookoutu.", "model": "gpt-4o-transcribe" })
    );
    let a = args(&env);
    assert_eq!(
        after(&a, "--form-string"),
        vec![
            "model=gpt-4o-transcribe".to_string(),
            format!("prompt={BASE} fix-login agents-lookout"),
            "response_format=json".to_string(),
        ]
    );
    assert_eq!(
        after(&a, "-F"),
        vec![format!(
            "file=@\"{}\";type=audio/webm;filename=voice.webm",
            file.display()
        )]
    );
    assert_eq!(
        a.last().map(String::as_str),
        Some("https://api.example.test/v1/audio/transcriptions")
    );
    assert_eq!(after(&a, "-K"), vec!["-"]);
    assert!(
        a.iter().all(|x| !x.contains(TOKEN)),
        "the key is on curl's command line"
    );
    assert!(stdin(&env).contains(&format!("header = \"Authorization: Bearer {TOKEN}\"")));
}

#[test]
fn model_flag_and_text_output() {
    let env = Env::new();
    let file = take(&env, "take.M4A", b"m4a");
    reply(&env, r#"{"text":"Merge it."}"#, 200);
    let out = cmd(&env, &[file.to_str().unwrap(), "--model", "gpt-transcribe"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Merge it.\n");
    let a = args(&env);
    assert_eq!(after(&a, "--form-string")[0], "model=gpt-transcribe");
    assert!(after(&a, "-F")[0].ends_with(";type=audio/mp4;filename=voice.m4a"));
}

#[test]
fn a_prompt_echo_is_dropped() {
    let env = Env::new();
    let file = take(&env, "take.wav", b"RIFF");
    reply(&env, &json!({ "text": BASE }).to_string(), 200);
    let (v, code) = run(cmd(&env, &[file.to_str().unwrap(), "--json"]));
    assert_eq!(code, 0);
    assert_eq!(
        v,
        json!({ "ok": true, "text": "", "model": "gpt-4o-transcribe", "dropped": "prompt_echo" })
    );
}

#[test]
fn text_too_long_for_the_recording_is_dropped_and_never_printed() {
    let env = Env::new();
    let file = take(&env, "take.wav", b"RIFF");
    let made_up = "Coud možete li pregledati našu novu reviziju API-ja, public-plain-specs?";
    reply(&env, &json!({ "text": made_up }).to_string(), 200);
    let out = cmd(
        &env,
        &[file.to_str().unwrap(), "--duration-ms", "700", "--json"],
    )
    .output()
    .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["dropped"], "too_fast");
    assert_eq!(v["text"], "");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!all.contains("reviziju"));
    // The same text over a recording long enough to hold it.
    let (v, _) = run(cmd(
        &env,
        &[file.to_str().unwrap(), "--duration-ms", "9000", "--json"],
    ));
    assert_eq!(v["text"], made_up);
    assert!(v.get("dropped").is_none());
}

/// A `security` that prints `secret` for our item, and fails for anything else.
fn fake_security(env: &Env, secret: Option<&str>) -> String {
    let bin = env.path("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let body = match secret {
        Some(s) => format!(
            "#!/bin/sh\n[ \"$1 $2 $3 $4\" = \"find-generic-password -s OPENAI_SPEECH_TO_TEXT_API_KEY -w\" ] && {{ echo '{s}'; exit 0; }}\nexit 44\n"
        ),
        None => "#!/bin/sh\nexit 44\n".to_string(),
    };
    exe(&bin.join("security"), &body);
    format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

#[cfg(target_os = "macos")]
#[test]
fn the_key_comes_from_the_keychain_when_the_environment_has_none() {
    let env = Env::new();
    let file = take(&env, "take.webm", b"x");
    reply(&env, r#"{"text":"ok"}"#, 200);
    let path = fake_security(&env, Some("kc-secret"));
    let (v, code) = run(cmd(&env, &[file.to_str().unwrap(), "--json"])
        .env_remove("OPENAI_SPEECH_TO_TEXT_API_KEY")
        .env("PATH", &path));
    assert_eq!((code, v["text"].clone()), (0, json!("ok")));
    assert!(stdin(&env).contains("Bearer kc-secret"));
    assert!(args(&env).iter().all(|x| !x.contains("kc-secret")));
    // The environment wins over the Keychain.
    run(cmd(&env, &[file.to_str().unwrap(), "--json"]).env("PATH", &path));
    assert!(stdin(&env).contains(&format!("Bearer {TOKEN}")));
}

#[cfg(target_os = "macos")]
#[test]
fn check_says_whether_a_key_is_set_and_sends_nothing() {
    let env = Env::new();
    let none = fake_security(&env, None);
    let (v, code) = run(cmd(&env, &["--check", "--json"]).env("PATH", &none));
    assert_eq!((code, v), (0, json!({ "ok": true, "key": true })));
    let (v, code) = run(cmd(&env, &["--check", "--json"])
        .env_remove("OPENAI_SPEECH_TO_TEXT_API_KEY")
        .env("PATH", &none));
    assert_eq!((code, v), (0, json!({ "ok": true, "key": false })));
    assert!(!env.path("args").exists(), "--check called curl");
}

#[cfg(target_os = "macos")]
#[test]
fn no_key_fails_before_anything_is_sent() {
    let env = Env::new();
    let file = take(&env, "take.webm", b"x");
    let none = fake_security(&env, None);
    let (v, code) = run(cmd(&env, &[file.to_str().unwrap(), "--json"])
        .env_remove("OPENAI_SPEECH_TO_TEXT_API_KEY")
        .env("PATH", &none));
    assert_eq!(
        (code, v["ok"].clone(), v["kind"].clone()),
        (1, json!(false), json!("no_key"))
    );
    assert!(!env.path("args").exists());
}

#[test]
fn the_recording_is_checked_before_anything_is_sent() {
    let env = Env::new();
    let missing = env.path("gone.webm");
    let dir = env.path("folder.webm");
    std::fs::create_dir_all(&dir).unwrap();
    let text = take(&env, "notes.txt", b"hello");
    let empty = take(&env, "empty.webm", b"");
    let big = env.path("big.webm");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(25 * 1024 * 1024 + 1)
        .unwrap();
    for (file, kind) in [
        (&missing, "not_found"),
        (&dir, "not_found"),
        (&text, "unsupported_audio"),
        (&empty, "empty_audio"),
        (&big, "too_large"),
    ] {
        let (v, code) = run(cmd(&env, &[file.to_str().unwrap(), "--json"]));
        assert_eq!(
            (code, v["kind"].clone()),
            (1, json!(kind)),
            "{}",
            file.display()
        );
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().is_some_and(|e| !e.is_empty()));
    }
    assert!(!env.path("args").exists());
}

#[test]
fn openai_refusals_become_kinds_and_a_refused_key_is_not_quoted() {
    let env = Env::new();
    let file = take(&env, "take.webm", b"x");
    let err = |m: &str| json!({ "error": { "message": m } }).to_string();

    reply(&env, &err("Rate limit reached"), 429);
    let (v, code) = run(cmd(&env, &[file.to_str().unwrap(), "--json"]));
    assert_eq!((code, v["kind"].clone()), (1, json!("rate_limited")));

    for status in [401, 403] {
        reply(
            &env,
            &err("Incorrect API key provided: sk-tes*****cret"),
            status,
        );
        let out = cmd(&env, &[file.to_str().unwrap(), "--json"])
            .output()
            .unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["kind"], "key_refused");
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !all.contains("sk-tes"),
            "OpenAI's message quoting the key was passed on"
        );
    }

    reply(&env, &err("Audio file might be corrupted"), 400);
    let (v, code) = run(cmd(&env, &[file.to_str().unwrap(), "--json"]));
    assert_eq!(code, 1);
    assert_eq!(
        v,
        json!({ "ok": false, "kind": "rejected", "error": "Audio file might be corrupted", "status": 400 })
    );

    reply(&env, "<html>bad gateway</html>", 502);
    let (v, _) = run(cmd(&env, &[file.to_str().unwrap(), "--json"]));
    assert_eq!(
        (v["kind"].clone(), v["status"].clone(), v["error"].clone()),
        (json!("rejected"), json!(502), json!("HTTP 502"))
    );

    reply(&env, "not json", 200);
    let (v, _) = run(cmd(&env, &[file.to_str().unwrap(), "--json"]));
    assert_eq!(v["kind"], "bad_response");
    reply(&env, r#"{"text": 7}"#, 200);
    let (v, _) = run(cmd(&env, &[file.to_str().unwrap(), "--json"]));
    assert_eq!(v["kind"], "bad_response");
}

#[test]
fn curl_failures_are_timeout_or_unreachable() {
    let env = Env::new();
    let file = take(&env, "take.webm", b"x");
    std::fs::write(env.path("exit"), "28").unwrap();
    let (v, code) = run(cmd(&env, &[file.to_str().unwrap(), "--json"]));
    assert_eq!((code, v["kind"].clone()), (1, json!("timeout")));
    std::fs::write(env.path("exit"), "6").unwrap();
    let (v, _) = run(cmd(&env, &[file.to_str().unwrap(), "--json"]));
    assert_eq!(v["kind"], "unreachable");
    // No curl at all.
    let (v, code) =
        run(cmd(&env, &[file.to_str().unwrap(), "--json"])
            .env("FLEET_CURL", env.path("no-such-curl")));
    assert_eq!((code, v["kind"].clone()), (1, json!("unreachable")));
}

#[test]
fn a_usage_error_with_json_is_one_failure_object() {
    let env = Env::new();
    let (v, code) = run(cmd(&env, &["--json"]));
    assert_eq!(code, 2);
    assert_eq!(
        (v["ok"].clone(), v["kind"].clone()),
        (json!(false), json!("usage"))
    );
    let (v, code) = run(cmd(&env, &["--check", "--hint", "x", "--json"]));
    assert_eq!((code, v["kind"].clone()), (2, json!("usage")));
}
