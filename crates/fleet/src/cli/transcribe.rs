//! `fleet transcribe <file>`: a recording to text (see `core::transcribe`).

use std::path::PathBuf;

use serde_json::json;

use crate::core::transcribe::{self, Request};
use crate::error::{Error, Result};

pub struct Opts {
    pub file: Option<PathBuf>,
    pub hint: Option<String>,
    pub duration_ms: Option<u64>,
    pub model: Option<String>,
    pub check: bool,
    pub json: bool,
}

pub fn run(o: Opts) -> Result<()> {
    if o.check {
        let key = transcribe::key().is_some();
        if o.json {
            println!("{}", json!({ "ok": true, "key": key }));
        } else if key {
            println!("an OpenAI key is set ({})", transcribe::KEY_NAME);
        } else {
            println!(
                "no OpenAI key: set {} or add a Keychain item of that name",
                transcribe::KEY_NAME
            );
        }
        return Ok(());
    }
    let file = o
        .file
        .ok_or_else(|| Error::exit(2, "a recording to transcribe is required"))?;
    let model = o.model.as_deref().unwrap_or(transcribe::DEFAULT_MODEL);
    let r = Request {
        file: &file,
        hint: o.hint.as_deref(),
        duration_ms: o.duration_ms,
        model,
    };
    match transcribe::transcribe(&r) {
        Ok(t) => {
            if o.json {
                let mut v = json!({ "ok": true, "text": t.text, "model": t.model });
                if let Some(d) = t.dropped {
                    v["dropped"] = json!(d);
                }
                println!("{v}");
            } else if !t.text.is_empty() {
                println!("{}", t.text);
            }
            Ok(())
        }
        Err(f) => {
            if o.json {
                let mut v = json!({ "ok": false, "kind": f.kind, "error": f.message });
                if let Some(s) = f.status {
                    v["status"] = json!(s);
                }
                println!("{v}");
            }
            Err(Error::exit(1, f.message))
        }
    }
}
