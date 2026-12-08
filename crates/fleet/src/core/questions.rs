//! Claude Code's `AskUserQuestion` prompt, as the transcript records it: the questions it
//! asked and what became of them. A port of the web app's `web/lib/questions.mjs`.

use serde::Serialize;
use serde_json::Value;

pub const QUESTION_TOOL: &str = "AskUserQuestion";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
    /// The option's preview (`preview` in the tool input: an ASCII mockup, a code snippet), as
    /// the transcript has it — line breaks as `\n`, never trimmed, cut or rendered. Only a
    /// non-blank string counts; without one the key is left out of the JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Question {
    pub question: String,
    pub header: String,
    #[serde(rename = "multiSelect")]
    pub multi_select: bool,
    pub options: Vec<QuestionOption>,
}

impl Question {
    /// Does Claude Code draw this question in its preview layout — the options in a left
    /// column, the focused one's preview in a box beside them, no descriptions, no "Type
    /// something" row, `n` for notes? A single-select question with a preview on at least one
    /// option. A multi-select one with previews is drawn plainly (`[ ]` rows, no box).
    pub fn preview_layout(&self) -> bool {
        !self.multi_select && self.options.iter().any(|o| o.preview.is_some())
    }
}

fn str_of(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or_default().to_string()
}

/// The tool input's questions, normalized; `None` when it isn't a usable question list.
pub fn normalize_questions(input: &Value) -> Option<Vec<Question>> {
    let raw = input.get("questions")?.as_array()?;
    if raw.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len());
    for q in raw {
        if !q.is_object() || str_of(q.get("question")).trim().is_empty() {
            return None;
        }
        let options: Vec<QuestionOption> = q
            .get("options")
            .and_then(Value::as_array)
            .map(|opts| {
                opts.iter()
                    .filter(|o| o.is_object() && !str_of(o.get("label")).trim().is_empty())
                    .map(|o| QuestionOption {
                        label: str_of(o.get("label")),
                        description: str_of(o.get("description")),
                        preview: o
                            .get("preview")
                            .and_then(Value::as_str)
                            .filter(|t| !t.trim().is_empty())
                            .map(str::to_string),
                    })
                    .collect()
            })
            .unwrap_or_default();
        if options.is_empty() {
            return None;
        }
        out.push(Question {
            question: str_of(q.get("question")),
            header: str_of(q.get("header")),
            multi_select: q.get("multiSelect") == Some(&Value::Bool(true)),
            options,
        });
    }
    Some(out)
}

/// Plain-markdown rendering, for readers that don't know `kind: "question"`.
pub fn questions_text(questions: &[Question]) -> String {
    questions
        .iter()
        .map(|q| {
            let head = if q.header.is_empty() {
                format!("**{}**", q.question)
            } else {
                format!("**{}: {}**", q.header, q.question)
            };
            std::iter::once(head)
                .chain(q.options.iter().map(|o| format!("- {}", o.label)))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// What became of a prompt, from its `tool_result`.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// One answer per question, in question order (`None`: that question has none), and the
    /// option indexes each one selected (empty for a typed answer).
    Answered {
        answers: Vec<Option<String>>,
        picked: Vec<Vec<usize>>,
    },
    /// Esc, "Chat about this", an interrupt: the tool call failed.
    Declined,
}

impl Outcome {
    pub fn status(&self) -> &'static str {
        match self {
            Outcome::Answered { .. } => "answered",
            Outcome::Declined => "declined",
        }
    }

    /// `{ answers, picked }` (the web's `questionOutcome` plus `picked`) or `{ declined: true }`.
    pub fn to_json(&self) -> Value {
        match self {
            Outcome::Answered { answers, picked } => {
                serde_json::json!({ "answers": answers, "picked": picked })
            }
            Outcome::Declined => serde_json::json!({ "declined": true }),
        }
    }
}

/// One part of a multi-select answer as Claude Code writes it, on the review screen and in the
/// transcript (2.1.332, captures M1 to M3): a part holding a comma or a double quote is a JSON
/// string (`"Ham, cooked"`, `"Juice \"fresh\""`, `"Both\\here, too"`), any other part is itself
/// (a backslash alone quotes nothing). A single-select answer is never quoted.
pub fn answer_part(part: &str) -> String {
    if part.contains([',', '"']) {
        Value::String(part.to_string()).to_string()
    } else {
        part.to_string()
    }
}

/// The part `rest` starts with when it is one [`answer_part`] quoted, and what follows it (past
/// the `", "` joining it to the next part). `None`: `rest` does not start with a quoted part
/// that ends at a separator or at the end.
fn quoted_part(rest: &str) -> Option<(String, &str)> {
    if !rest.starts_with('"') {
        return None;
    }
    let mut escaped = false;
    let close = rest.char_indices().skip(1).find_map(|(i, c)| {
        if escaped {
            escaped = false;
            None
        } else if c == '\\' {
            escaped = true;
            None
        } else {
            (c == '"').then_some(i)
        }
    })?;
    let part: String = serde_json::from_str(&rest[..=close]).ok()?;
    let after = &rest[close + 1..];
    if after.is_empty() {
        Some((part, after))
    } else {
        after.strip_prefix(", ").map(|a| (part, a))
    }
}

/// The option indexes an answer recorded as text selected. Claude Code records a
/// single-select pick as its label and joins multi-select picks with `", "`, a pick with a
/// comma or a double quote in it as a JSON string ([`answer_part`]). A transcript may also
/// hold such a label unquoted, so where no quoted part reads as a label, the longest label
/// that fits (followed by `", "` or the end) wins. A segment no label explains is typed text
/// and selects nothing.
pub fn picked(q: &Question, answer: &str) -> Vec<usize> {
    if let Some(i) = q.options.iter().position(|o| o.label == answer) {
        return vec![i];
    }
    if !q.multi_select {
        return Vec::new();
    }
    let mut by_len: Vec<usize> = (0..q.options.len()).collect();
    by_len.sort_by_key(|&i| std::cmp::Reverse(q.options[i].label.len()));
    let mut out = Vec::new();
    let mut rest = answer;
    while !rest.is_empty() {
        if let Some((part, after)) = quoted_part(rest)
            && let Some(i) = q.options.iter().position(|o| o.label == part)
        {
            out.push(i);
            rest = after;
            continue;
        }
        let hit = by_len.iter().find_map(|&i| {
            let after = rest.strip_prefix(q.options[i].label.as_str())?;
            if after.is_empty() {
                Some((i, after))
            } else {
                after.strip_prefix(", ").map(|a| (i, a))
            }
        });
        match hit {
            Some((i, after)) => {
                out.push(i);
                rest = after;
            }
            // Typed text: skip to the next separator.
            None => rest = rest.split_once(", ").map_or("", |(_, a)| a),
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The outcome of `questions` from the transcript entry holding its `tool_result` block.
pub fn question_outcome(questions: &[Question], entry: &Value, block: &Value) -> Outcome {
    let is_error = block.get("is_error").is_some_and(truthy);
    let answers = entry.get("toolUseResult").and_then(|r| r.get("answers"));
    match answers {
        Some(a) if !is_error && (a.is_object() || a.is_array()) => {
            let answers: Vec<Option<String>> = questions
                .iter()
                .map(|q| {
                    a.get(q.question.as_str())
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect();
            let picked = questions
                .iter()
                .zip(&answers)
                .map(|(q, a)| a.as_deref().map(|a| picked(q, a)).unwrap_or_default())
                .collect();
            Outcome::Answered { answers, picked }
        }
        _ => Outcome::Declined,
    }
}

// ------------------------------------------------------------------ answering

/// Longest typed answer accepted for one question.
pub const MAX_ANSWER_TEXT: usize = 2000;

/// One question's validated answer: option indexes (sorted, unique) and/or typed text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub options: Vec<usize>,
    pub text: Option<String>,
}

/// Check `answers` (`[{ options: [index…], text? }]`, one per question, in order) against
/// `questions` (`validateAnswer`). Single-select: exactly one option, or text. Multi-select:
/// any options and/or text, at least one.
pub fn validate_answer(answers: &Value, questions: &[Question]) -> Result<Vec<Answer>, String> {
    let list = answers
        .as_array()
        .filter(|a| a.len() == questions.len())
        .ok_or_else(|| format!("answers must be an array of {}", questions.len()))?;
    let mut out = Vec::with_capacity(list.len());
    for (i, (q, a)) in questions.iter().zip(list).enumerate() {
        let empty = Vec::new();
        let opts = a.get("options").and_then(Value::as_array).unwrap_or(&empty);
        let mut options = Vec::with_capacity(opts.len());
        for n in opts {
            match n.as_u64().map(|n| n as usize) {
                Some(n) if n < q.options.len() => options.push(n),
                _ => return Err(format!("answers[{i}].options: unknown option")),
            }
        }
        options.sort_unstable();
        options.dedup();
        let raw = a.get("text").and_then(Value::as_str).unwrap_or("");
        if raw.contains(['\r', '\n']) {
            return Err(format!("answers[{i}].text must be a single line"));
        }
        // Typed into a live terminal: no escape sequences, no control characters (C0, DEL,
        // C1) — they would drive the TUI instead of filling in the answer.
        if raw.chars().any(char::is_control) {
            return Err(format!(
                "answers[{i}].text must not contain control characters or escape sequences"
            ));
        }
        let text = raw.trim();
        // The "Type something" row reads as empty while it shows its placeholder.
        if crate::core::prompt::PLACEHOLDERS.contains(&text) {
            return Err(format!(
                "answers[{i}].text reads as the empty \"Type something\" row — write it another way"
            ));
        }
        if text.chars().count() > MAX_ANSWER_TEXT {
            return Err(format!(
                "answers[{i}].text too long (max {MAX_ANSWER_TEXT})"
            ));
        }
        if q.preview_layout() {
            // Its form has no "Type something" row; notes are not typed (yet).
            if options.len() != 1 || !text.is_empty() {
                return Err(format!(
                    "answers[{i}]: the question's options have previews — pick exactly one option, no text"
                ));
            }
        } else if q.multi_select {
            if options.is_empty() && text.is_empty() {
                return Err(format!(
                    "answers[{i}]: pick at least one option or type something"
                ));
            }
        } else if options.len() + usize::from(!text.is_empty()) != 1 {
            return Err(format!(
                "answers[{i}]: pick exactly one option or type something"
            ));
        }
        out.push(Answer {
            options,
            text: (!text.is_empty()).then(|| text.to_string()),
        });
    }
    // Claude Code 2.1.339 heads a form of several questions with one row of their headers,
    // set apart by blanks: a header with blanks at an end, two in a row or other than a plain
    // space (a tab draws as several), or ending in the ✔ that marks an answered one, cannot be
    // told apart there.
    if questions.len() > 1
        && let Some(i) = questions.iter().position(|q| {
            let h = q.header.as_str();
            h != h.trim()
                || h.ends_with('✔')
                || h.contains("  ")
                || h.chars().any(|c| c.is_whitespace() && c != ' ')
        })
    {
        return Err(format!(
            "questions[{i}].header: blanks at its ends, two in a row, a tab or a closing ✔ cannot be told apart on the form's row of headers"
        ));
    }
    // The review screen is the last check before the answers are submitted: it must tell this
    // answer from every other one, or it checks nothing. Its lines are read without their
    // blanks at the ends: a label with any there reads as another answer.
    if ends_on_review(questions) {
        for (i, q) in questions.iter().enumerate() {
            if q.options.iter().any(|o| o.label != o.label.trim()) {
                return Err(format!(
                    "answers[{i}]: an option label starts or ends in blanks, which the review screen does not show — it cannot check the answer"
                ));
            }
        }
        for (i, (q, a)) in questions.iter().zip(&out).enumerate() {
            let shown = review_text(q, a);
            if review_readings(q, &shown, a.text.as_deref()) > 1 {
                return Err(format!(
                    "answers[{i}]: the review screen would show \"{shown}\" for another choice too (text that reads as an option, or two options labelled alike) — pick options whose review cannot be mistaken"
                ));
            }
        }
    }
    Ok(out)
}

/// Does answering `questions` end on the review screen? A form of two or more questions does,
/// and so does a lone multi-select one, from its "Submit" row (Claude Code 2.1.332, capture
/// M1). A lone single-select question is submitted by its pick.
pub fn ends_on_review(questions: &[Question]) -> bool {
    questions.len() > 1 || questions.iter().any(|q| q.multi_select)
}

/// How many answers to `q` the review screen shows as `shown` (see [`review_text`]), counted
/// up to 2: any options, in option order, then `text` or nothing — `text` being the one this
/// answer types, since nobody else types into the session. One reading: the review tells the
/// answer apart; more: the options `A` and `B` and the option `A` with a typed `B` look the
/// same there, as two options labelled alike do. (An option labelled `A, B` does not: the
/// review quotes it, [`answer_part`].)
fn review_readings(q: &Question, shown: &str, text: Option<&str>) -> usize {
    if !q.multi_select {
        let labels = q.options.iter().filter(|o| o.label == shown).count();
        return labels + usize::from(text == Some(shown));
    }
    let labels: Vec<String> = q.options.iter().map(|o| answer_part(&o.label)).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let text = text.map(answer_part);
    let text = text.as_deref();
    /// Ways to read `rest` as labels from `labels[from..]` (in order), then optionally `text`,
    /// joined with `", "`: at least one part.
    fn ways(rest: &str, labels: &[&str], from: usize, text: Option<&str>) -> usize {
        let mut n = usize::from(text == Some(rest));
        for (i, l) in labels.iter().enumerate().skip(from) {
            let Some(after) = rest.strip_prefix(l) else {
                continue;
            };
            if after.is_empty() {
                n += 1;
            } else if let Some(next) = after.strip_prefix(", ") {
                n += ways(next, labels, i + 1, text);
            }
            if n > 1 {
                break;
            }
        }
        n
    }
    ways(shown, &labels, 0, text)
}

/// One thing to do at the terminal: press a key (tmux key name) or type text literally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Key(String),
    Text(String),
}

/// Where the screen must be before a step of an answer: the form on question `question`
/// with the cursor on `row`, exactly the rows `ticked` (multi-select), the "Type something"
/// row holding `typed` when set, and each tab answered (☒) or not as `done` says — or the
/// review screen listing exactly `expect` (each question with the answer it got), "Submit
/// answers" focused. `if_shown`: the review of a lone multi-select question, which a Claude
/// Code that submits such a form from its "Submit" row never draws; with the form gone
/// instead, the step is not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum At {
    Form {
        question: usize,
        row: usize,
        ticked: Vec<usize>,
        typed: Option<String>,
        done: Vec<bool>,
    },
    Review {
        expect: Vec<(String, String)>,
        if_shown: bool,
    },
}

/// An answer as Claude Code's review screen shows it. Multi-select: the picked labels in
/// option order, then the typed text, each as an [`answer_part`], joined with `", "`.
/// Single-select: the label or the text, as it is.
pub fn review_text(q: &Question, a: &Answer) -> String {
    let parts = a
        .options
        .iter()
        .map(|&i| q.options[i].label.clone())
        .chain(a.text.clone());
    if q.multi_select {
        parts
            .map(|p| answer_part(&p))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        parts.collect::<Vec<_>>().join(", ")
    }
}

/// One step of an answer and what the screen must show before it is taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub step: Step,
    pub at: At,
}

/// The keystrokes answering `questions` with validated `answers` (`answerSteps`), each with
/// the state the form must be in before it (so every key can be checked against the screen).
///
/// Claude Code's prompt: one tab per question, the cursor on option 1. Single-select: ↓ to an
/// option + Enter picks it and moves on; option N+1 is "Type something." (typing there fills
/// it in, Enter picks it). Multi-select: Enter toggles the option under the cursor; typing on
/// "Type something" fills and checks it; the row after it ("Next" / "Submit") + Enter moves
/// on. Two or more questions, and a lone multi-select one ([`ends_on_review`]), end on a
/// review screen with "Submit answers" focused → Enter.
/// A question in the preview layout ([`Question::preview_layout`]) is answered like a
/// single-select pick: ↓ to its one option, Enter (its answer has no text); ↓ past the last
/// option would reach "Chat about this", which the plan never does.
pub fn answer_plan(questions: &[Question], answers: &[Answer]) -> Vec<Planned> {
    /// The form's state while planning one question.
    struct Form<'a> {
        plan: &'a mut Vec<Planned>,
        questions: usize,
        question: usize,
        multi: bool,
        row: usize,
        ticked: Vec<usize>,
        typed: Option<String>,
    }
    impl Form<'_> {
        fn push(&mut self, step: Step) {
            self.plan.push(Planned {
                step,
                at: At::Form {
                    question: self.question,
                    row: self.row,
                    ticked: self.ticked.clone(),
                    typed: self.typed.clone(),
                    // Earlier tabs are answered; a multi-select tab counts as answered as soon
                    // as anything in it is ticked.
                    done: (0..self.questions)
                        .map(|j| {
                            j < self.question
                                || (j == self.question && self.multi && !self.ticked.is_empty())
                        })
                        .collect(),
                },
            });
        }
        fn down_to(&mut self, to: usize) {
            while self.row < to {
                self.push(Step::Key("Down".into()));
                self.row += 1;
            }
        }
    }

    let mut plan = Vec::new();
    for (qi, (q, a)) in questions.iter().zip(answers).enumerate() {
        let other = q.options.len(); // the "Type something" row
        let mut f = Form {
            plan: &mut plan,
            questions: questions.len(),
            question: qi,
            multi: q.multi_select,
            row: 0,
            ticked: Vec::new(),
            typed: None,
        };
        if !q.multi_select {
            match &a.text {
                Some(t) => {
                    f.down_to(other);
                    f.push(Step::Text(t.clone()));
                    f.typed = Some(t.clone());
                }
                None => f.down_to(a.options[0]),
            }
            f.push(Step::Key("Enter".into()));
            continue;
        }
        for &n in &a.options {
            f.down_to(n);
            f.push(Step::Key("Enter".into()));
            f.ticked.push(n);
        }
        if let Some(t) = &a.text {
            f.down_to(other);
            f.push(Step::Text(t.clone()));
            f.typed = Some(t.clone());
            f.ticked.push(other);
        }
        f.down_to(other + 1); // "Next" / "Submit"
        f.push(Step::Key("Enter".into()));
    }
    if ends_on_review(questions) {
        plan.push(Planned {
            step: Step::Key("Enter".into()), // review → "Submit answers"
            at: At::Review {
                expect: questions
                    .iter()
                    .zip(answers)
                    .map(|(q, a)| (q.question.trim().to_string(), review_text(q, a)))
                    .collect(),
                if_shown: questions.len() == 1,
            },
        });
    }
    plan
}

/// Just the keystrokes of [`answer_plan`].
pub fn answer_steps(questions: &[Question], answers: &[Answer]) -> Vec<Step> {
    answer_plan(questions, answers)
        .into_iter()
        .map(|p| p.step)
        .collect()
}

/// JavaScript truthiness, for flags the transcript may spell loosely.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn qs() -> Vec<Question> {
        normalize_questions(&json!({
            "questions": [
                { "question": "Which pets do you like?", "header": "Pets", "multiSelect": true,
                  "options": [{ "label": "Dog" }, { "label": "Cat" }, { "label": "Fish" }] },
                { "question": "Which city?", "header": "City", "multiSelect": false,
                  "options": [{ "label": "Paris", "description": "FR" }, { "label": "Rome" }, { "label": "Oslo" }] }
            ]
        }))
        .unwrap()
    }

    // C1: an option's preview is in the question's JSON as the tool input has it — line breaks
    // as `\n`, never trimmed, cut or rendered. A blank, null or non-string preview is none: the
    // key is left out.
    #[test]
    fn c1_an_options_preview_is_passed_on_as_the_tool_input_has_it() {
        let q = normalize_questions(&json!({ "questions": [{ "question": "Which layout?", "header": "Layout",
            "options": [{ "label": "Grid", "description": "Cards", "preview": "  ┌──┐\n  │  │\n  └──┘\n" },
                        { "label": "List", "preview": "  " }, { "label": "Table", "preview": null },
                        { "label": "Board", "preview": 3 }, { "label": "Feed" }] }] }))
        .unwrap();
        let previews: Vec<Option<&str>> =
            q[0].options.iter().map(|o| o.preview.as_deref()).collect();
        assert_eq!(
            previews,
            [Some("  ┌──┐\n  │  │\n  └──┘\n"), None, None, None, None]
        );
        let v = serde_json::to_value(&q[0]).unwrap();
        assert_eq!(
            v["options"][0],
            json!({ "label": "Grid", "description": "Cards", "preview": "  ┌──┐\n  │  │\n  └──┘\n" })
        );
        for i in 1..5 {
            assert_eq!(v["options"][i].get("preview"), None, "{i}");
        }
        // The question's other fields stay as they were.
        assert_eq!(
            v.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["question", "header", "multiSelect", "options"]
        );
    }

    /// A recorded `AskUserQuestion` input (`testdata/screens/live/claude-question-preview-*`).
    fn recorded(name: &str) -> Vec<Question> {
        let path = format!(
            "{}/../../testdata/screens/live/claude-question-preview-{name}-input.json",
            env!("CARGO_MANIFEST_DIR")
        );
        normalize_questions(&serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap())
            .unwrap()
    }

    // C1 on the recorded inputs; C4: the preview layout is a single-select question's with a
    // preview on any option, not a multi-select one's.
    #[test]
    fn c1_c4_recorded_previews_and_which_questions_take_the_preview_layout() {
        let a = recorded("A");
        assert!(a[0].options.iter().all(|o| o.preview.is_some()));
        assert!(
            a[0].options[0]
                .preview
                .as_deref()
                .unwrap()
                .contains("│ Team     │ Name   [__________] │\n")
        );
        assert!(a[0].preview_layout());
        let c = recorded("C");
        assert_eq!(
            c.iter().map(Question::preview_layout).collect::<Vec<_>>(),
            [true, false]
        );
        let live = recorded("N1");
        assert_eq!(
            live.iter()
                .map(Question::preview_layout)
                .collect::<Vec<_>>(),
            [true, false, false, false]
        );
        // D: only option 1 has a preview — still the preview layout.
        let mut d = a.clone();
        d[0].options.truncate(2);
        d[0].options[1].preview = None;
        assert!(d[0].preview_layout());
        // E: multi-select with previews is drawn plainly.
        let mut e = a.clone();
        e[0].multi_select = true;
        assert!(!e[0].preview_layout());
    }

    // C5: a question in the preview layout takes exactly one option and no text.
    #[test]
    fn c5_a_preview_question_takes_exactly_one_option_and_no_text() {
        let a = recorded("A");
        for bad in [
            json!([{ "text": "Something else" }]),
            json!([{ "options": [0], "text": "and a note" }]),
            json!([{ "options": [0, 1] }]),
            json!([{ "options": [] }]),
        ] {
            let e = validate_answer(&bad, &a).unwrap_err();
            assert!(e.contains("previews"), "{bad}: {e}");
        }
        assert_eq!(
            validate_answer(&json!([{ "options": [2] }]), &a),
            Ok(vec![Answer {
                options: vec![2],
                text: None
            }])
        );
        // Its plainly drawn neighbours keep their own rules: text on question 2 is fine.
        let c = recorded("C");
        assert!(validate_answer(&json!([{ "options": [1] }, { "text": "Nightly" }]), &c).is_ok());
        assert!(validate_answer(&json!([{ "text": "Wizard" }, { "options": [0] }]), &c).is_err());
    }

    // C5's plan: ↓ to the option, Enter — each checked before the next — for one question; for
    // the live four-question form, the preview question first, then the plain ones, then the
    // review screen.
    #[test]
    fn c5_the_plan_for_preview_questions() {
        let a = recorded("A");
        let plan = answer_plan(&a, &ans(json!([{ "options": [2] }]), &a));
        assert_eq!(
            plan.iter().map(|p| p.at.clone()).collect::<Vec<_>>(),
            [0, 1, 2].map(|row| At::Form {
                question: 0,
                row,
                ticked: vec![],
                typed: None,
                done: vec![false],
            })
        );
        assert_eq!(
            keys(&plan.into_iter().map(|p| p.step).collect::<Vec<_>>()),
            "Down Down Enter"
        );
        assert_eq!(
            keys(&answer_steps(&a, &ans(json!([{ "options": [0] }]), &a))),
            "Enter"
        );

        let live = recorded("N1");
        let answers = ans(
            json!([{ "options": [1] }, { "options": [0] }, { "options": [1] }, { "text": "Ask first" }]),
            &live,
        );
        let plan = answer_plan(&live, &answers);
        assert_eq!(
            keys(&plan.iter().map(|p| p.step.clone()).collect::<Vec<_>>()),
            "Down Enter Enter Down Enter Down Down \"Ask first\" Enter Enter"
        );
        let form = |question: usize, row: usize| At::Form {
            question,
            row,
            ticked: vec![],
            typed: None,
            done: (0..4).map(|j| j < question).collect(),
        };
        assert_eq!(plan[0].at, form(0, 0));
        assert_eq!(plan[1].at, form(0, 1));
        assert_eq!(plan[2].at, form(1, 0));
        assert_eq!(plan[3].at, form(2, 0));
        assert_eq!(
            plan.last().unwrap().at,
            At::Review {
                expect: vec![
                    (live[0].question.clone(), "Two steps".into()),
                    (
                        live[1].question.clone(),
                        "All public books (Recommended)".into()
                    ),
                    (
                        live[2].question.clone(),
                        "Hide full books in the list".into()
                    ),
                    (live[3].question.clone(), "Ask first".into()),
                ],
                if_shown: false,
            }
        );
    }

    #[test]
    fn normalize_keeps_question_header_multiselect_and_labelled_options() {
        let q = qs();
        assert_eq!(q.len(), 2);
        assert_eq!(
            q[1].options[0],
            QuestionOption {
                label: "Paris".into(),
                description: "FR".into(),
                preview: None,
            }
        );
        assert!(q[0].multi_select);
        assert!(!q[1].multi_select);
        assert_eq!(normalize_questions(&json!({})), None);
        assert_eq!(
            normalize_questions(&json!({ "questions": [{ "question": "Q", "options": [] }] })),
            None
        );
        assert_eq!(
            normalize_questions(
                &json!({ "questions": [{ "question": " ", "options": [{ "label": "a" }] }] })
            ),
            None
        );
        // Unlabelled options are dropped, not fatal.
        let one = normalize_questions(
            &json!({ "questions": [{ "question": "Q", "options": [{ "label": "" }, { "label": "a" }, 3] }] }),
        )
        .unwrap();
        assert_eq!(one[0].options.len(), 1);
    }

    #[test]
    fn questions_text_is_markdown() {
        let q = normalize_questions(
            &json!({ "questions": [{ "question": "Merge it?", "header": "Merge",
            "options": [{ "label": "Yes", "description": "squash" }, { "label": "No" }] }] }),
        )
        .unwrap();
        assert_eq!(questions_text(&q), "**Merge: Merge it?**\n- Yes\n- No");
        let two = qs();
        assert!(questions_text(&two).contains("- Fish\n\n**City: Which city?**"));
    }

    #[test]
    fn outcome_is_answers_in_question_order_or_declined() {
        let q = qs();
        let entry = json!({ "toolUseResult": { "answers": { "Which city?": "Rome", "Which pets do you like?": "Dog, Fish" } } });
        let o = question_outcome(&q, &entry, &json!({ "type": "tool_result" }));
        assert_eq!(
            o,
            Outcome::Answered {
                answers: vec![Some("Dog, Fish".into()), Some("Rome".into())],
                picked: vec![vec![0, 2], vec![1]],
            }
        );
        assert_eq!(
            o.to_json(),
            json!({ "answers": ["Dog, Fish", "Rome"], "picked": [[0, 2], [1]] })
        );
        let rejected = question_outcome(
            &q,
            &json!({ "toolUseResult": "User rejected tool use" }),
            &json!({ "is_error": true }),
        );
        assert_eq!(rejected, Outcome::Declined);
        assert_eq!(rejected.to_json(), json!({ "declined": true }));
        let partial = question_outcome(
            &q,
            &json!({ "toolUseResult": { "answers": { "Which city?": "Oslo" } } }),
            &json!({}),
        );
        assert_eq!(
            partial,
            Outcome::Answered {
                answers: vec![None, Some("Oslo".into())],
                picked: vec![vec![], vec![2]],
            }
        );
    }

    fn keys(steps: &[Step]) -> String {
        steps
            .iter()
            .map(|s| match s {
                Step::Key(k) => k.to_string(),
                Step::Text(t) => format!("\"{t}\""),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn ans(v: Value, q: &[Question]) -> Vec<Answer> {
        validate_answer(&v, q).unwrap()
    }

    #[test]
    fn steps_single_select_pick_by_arrows_and_a_lone_single_select_question_needs_no_review() {
        let q = qs();
        let one = &q[1..];
        assert_eq!(
            keys(&answer_steps(one, &ans(json!([{ "options": [0] }]), one))),
            "Enter"
        );
        assert_eq!(
            keys(&answer_steps(one, &ans(json!([{ "options": [2] }]), one))),
            "Down Down Enter"
        );
        assert_eq!(
            keys(&answer_steps(one, &ans(json!([{ "text": "Zagreb" }]), one))),
            "Down Down Down \"Zagreb\" Enter"
        );
    }

    #[test]
    fn steps_multi_select_toggle_type_next_and_review() {
        let q = qs();
        let steps = answer_steps(
            &q,
            &ans(
                json!([{ "options": [0, 2], "text": "hamster" }, { "text": "Zagreb, obviously" }]),
                &q,
            ),
        );
        assert_eq!(
            keys(&steps),
            [
                "Enter Down Down Enter Down \"hamster\" Down Enter",
                "Down Down Down \"Zagreb, obviously\" Enter",
                "Enter"
            ]
            .join(" ")
        );
        assert_eq!(
            keys(&answer_steps(
                &q,
                &ans(json!([{ "options": [1] }, { "options": [1] }]), &q)
            )),
            "Down Enter Down Down Down Enter Down Enter Enter"
        );
    }

    #[test]
    fn validate_enforces_one_pick_for_single_select_at_least_one_for_multi() {
        let q = qs();
        let bad = |v: Value| validate_answer(&v, &q).is_err();
        assert!(bad(json!([{ "options": [0] }])), "one entry per question");
        assert!(
            bad(json!([{ "options": [] }, { "options": [0] }])),
            "multi needs something"
        );
        assert!(
            bad(json!([{ "options": [0] }, { "options": [0, 1] }])),
            "single takes one"
        );
        assert!(
            bad(json!([{ "options": [0] }, { "options": [0], "text": "x" }])),
            "option or text"
        );
        assert!(
            bad(json!([{ "options": [3] }, { "options": [0] }])),
            "unknown option"
        );
        assert!(
            bad(json!([{ "options": [-1] }, { "options": [0] }])),
            "negative option"
        );
        assert!(
            bad(json!([{ "text": "a\nb" }, { "options": [0] }])),
            "one line"
        );
        assert!(
            bad(json!([{ "text": "x".repeat(2001) }, { "options": [0] }])),
            "too long"
        );
        assert!(bad(json!({ "answers": [] })), "an array");
        assert_eq!(
            validate_answer(
                &json!([{ "options": [2, 0, 2] }, { "text": " Zagreb " }]),
                &q
            ),
            Ok(vec![
                Answer {
                    options: vec![0, 2],
                    text: None
                },
                Answer {
                    options: vec![],
                    text: Some("Zagreb".into())
                },
            ])
        );
    }

    // The review screen joins picks with ", " and quotes a pick with a comma in it: the option
    // "A, B" reads `"A, B"`, the options "A" and "B" read `A, B`. What it cannot tell apart is
    // a typed text from an option labelled the same.
    #[test]
    fn an_answer_the_review_screen_cannot_tell_apart_is_refused() {
        let q = normalize_questions(&json!({
            "questions": [
                { "question": "Which letters?", "header": "Letters", "multiSelect": true,
                  "options": [{ "label": "A, B" }, { "label": "A" }, { "label": "B" }, { "label": "C" }] },
                { "question": "Which city?", "header": "City", "multiSelect": false,
                  "options": [{ "label": "Paris" }, { "label": "Rome" }] }
            ]
        }))
        .unwrap();
        let check = |v: Value| validate_answer(&v, &q);
        for ambiguous in [
            // `A, B`: the options A and B, or A with a typed "B".
            json!([{ "options": [1], "text": "B" }, { "options": [0] }]),
            // `"A, B"`: that option, or the text typed.
            json!([{ "text": "A, B" }, { "options": [0] }]),
            json!([{ "options": [3] }, { "text": "Rome" }]),
        ] {
            let e = check(ambiguous.clone()).unwrap_err();
            assert!(e.contains("review screen"), "{ambiguous}: {e}");
        }
        // Readable one way only: fine. The quoted option is told from its two halves.
        for clear in [
            json!([{ "options": [0] }, { "options": [0] }]),
            json!([{ "options": [1, 2] }, { "options": [0] }]),
            json!([{ "options": [0, 3] }, { "options": [1] }]),
            json!([{ "options": [1, 3] }, { "options": [1] }]),
            json!([{ "options": [2, 3] }, { "text": "Zagreb" }]),
            json!([{ "text": "D" }, { "options": [0] }]),
        ] {
            assert!(check(clear.clone()).is_ok(), "{clear}");
        }
        // A lone multi-select question ends on the review too (2.1.332), so it is checked.
        assert!(validate_answer(&json!([{ "options": [0] }]), &q[..1]).is_ok());
        let e = validate_answer(&json!([{ "options": [1], "text": "B" }]), &q[..1]).unwrap_err();
        assert!(e.contains("review screen"), "{e}");
        // A lone single-select one has no review screen: nothing to tell apart.
        assert!(validate_answer(&json!([{ "text": "Rome" }]), &q[1..]).is_ok());
    }

    // Claude Code 2.1.332 (captures M1 to M3): a multi-select part with a comma or a double
    // quote in it is written as a JSON string, on the review and in the transcript.
    #[test]
    fn a_multi_select_part_with_a_comma_or_a_quote_is_a_json_string() {
        assert_eq!(answer_part("Mushrooms"), "Mushrooms");
        assert_eq!(
            answer_part("Ham, cooked (Recommended)"),
            r#""Ham, cooked (Recommended)""#
        );
        assert_eq!(answer_part(r#"Juice "fresh""#), r#""Juice \"fresh\"""#);
        assert_eq!(answer_part(r"Back\slash"), r"Back\slash");
        assert_eq!(answer_part(r"Both\here, too"), r#""Both\\here, too""#);
        assert_eq!(answer_part("It's; fine"), "It's; fine");
        let q = normalize_questions(&json!({
            "questions": [
                { "question": "Which drinks?", "header": "Drinks", "multiSelect": true,
                  "options": [{ "label": "Water, still" }, { "label": "Tea" }, { "label": "Juice \"fresh\"" }] },
                { "question": "Which table?", "header": "Table", "multiSelect": false,
                  "options": [{ "label": "By the window, left" }, { "label": "Outside" }] }
            ]
        }))
        .unwrap();
        let a = ans(
            json!([{ "options": [0, 2], "text": "milk, cold" }, { "options": [0] }]),
            &q,
        );
        assert_eq!(
            review_text(&q[0], &a[0]),
            r#""Water, still", "Juice \"fresh\"", "milk, cold""#
        );
        // A single-select answer is its label as it is.
        assert_eq!(review_text(&q[1], &a[1]), "By the window, left");
        assert_eq!(
            review_text(
                &q[0],
                &ans(json!([{ "options": [1] }, { "options": [1] }]), &q)[0]
            ),
            "Tea"
        );
    }

    // Claude Code 2.1.332 (capture M1): a lone multi-select question's "Submit" row opens the
    // review screen; "Submit answers" there takes one more Enter.
    #[test]
    fn a_lone_multi_select_question_ends_on_the_review_screen() {
        let q = qs();
        let one = &q[..1];
        assert!(ends_on_review(one));
        assert!(ends_on_review(&q));
        assert!(!ends_on_review(&q[1..]));
        let plan = answer_plan(one, &ans(json!([{ "options": [0, 1] }]), one));
        assert_eq!(
            keys(&plan.iter().map(|p| p.step.clone()).collect::<Vec<_>>()),
            "Enter Down Enter Down Down Down Enter Enter"
        );
        assert_eq!(
            plan.last().unwrap().at,
            At::Review {
                expect: vec![("Which pets do you like?".into(), "Dog, Cat".into())],
                if_shown: true,
            }
        );
        // The review of two or more questions is always drawn.
        let both = answer_plan(
            &q,
            &ans(json!([{ "options": [0] }, { "options": [0] }]), &q),
        );
        assert!(matches!(
            both.last().unwrap().at,
            At::Review {
                if_shown: false,
                ..
            }
        ));
    }

    #[test]
    fn typed_text_cannot_carry_control_characters_or_escape_sequences() {
        let q = qs();
        for bad in [
            "Os\u{1b}[Blo", // ESC + an arrow key
            "\u{1b}",       // a lone ESC
            "Oslo\u{7f}",   // DEL
            "Os\u{9b}Blo",  // C1 CSI
            "Os\u{0}lo",    // NUL
            "Os\tlo",       // TAB would move the TUI's focus
            "\u{1b} Oslo",  // before trimming too
        ] {
            let e = validate_answer(&json!([{ "options": [0] }, { "text": bad }]), &q).unwrap_err();
            assert!(e.contains("control characters"), "{bad:?}: {e}");
        }
        assert!(
            validate_answer(&json!([{ "options": [0] }, { "text": "a\nb" }]), &q)
                .unwrap_err()
                .contains("single line")
        );
        assert!(
            validate_answer(
                &json!([{ "options": [0] }, { "text": " Zürich – ok " }]),
                &q
            )
            .is_ok()
        );
    }

    #[test]
    fn the_plan_says_what_the_form_shows_before_each_key() {
        let q = qs();
        let plan = answer_plan(
            &q,
            &ans(
                json!([{ "options": [1], "text": "hamster" }, { "options": [0] }]),
                &q,
            ),
        );
        let form = |question, row, ticked: &[usize], typed: Option<&str>| At::Form {
            question,
            row,
            ticked: ticked.to_vec(),
            typed: typed.map(str::to_string),
            done: vec![question > 0 || !ticked.is_empty(), false],
        };
        let at: Vec<At> = plan.iter().map(|p| p.at.clone()).collect();
        assert_eq!(
            at,
            [
                form(0, 0, &[], None),                // Down to Cat
                form(0, 1, &[], None),                // Enter: tick Cat
                form(0, 1, &[1], None),               // Down
                form(0, 2, &[1], None),               // Down to "Type something"
                form(0, 3, &[1], None),               // type "hamster"
                form(0, 3, &[1, 3], Some("hamster")), // Down to Next
                form(0, 4, &[1, 3], Some("hamster")), // Enter: next question
                form(1, 0, &[], None),                // Enter: Paris
                At::Review {
                    expect: vec![
                        ("Which pets do you like?".into(), "Cat, hamster".into()),
                        ("Which city?".into(), "Paris".into()),
                    ],
                    if_shown: false,
                }, // Enter: submit
            ]
        );
        assert_eq!(
            keys(&answer_steps(
                &q,
                &ans(
                    json!([{ "options": [1], "text": "hamster" }, { "options": [0] }]),
                    &q
                )
            )),
            "Down Enter Down Down \"hamster\" Down Enter Enter Enter"
        );
    }

    #[test]
    fn picked_matches_labels_longest_first() {
        let q = normalize_questions(
            &json!({ "questions": [{ "question": "Q", "multiSelect": true,
            "options": [{ "label": "Red" }, { "label": "Red, white" }, { "label": "Blue" }] }] }),
        )
        .unwrap()
        .remove(0);
        assert_eq!(picked(&q, "Red, white"), vec![1]);
        assert_eq!(picked(&q, "Red, white, Blue"), vec![1, 2]);
        assert_eq!(picked(&q, "Red, Blue"), vec![0, 2]);
        assert_eq!(picked(&q, "Blue, Red"), vec![0, 2]);
        // Typed text alongside picks: only the picks count; typed alone selects nothing.
        assert_eq!(picked(&q, "Blue, teal"), vec![2]);
        assert_eq!(picked(&q, "teal"), Vec::<usize>::new());
        let single = normalize_questions(&json!({ "questions": [{ "question": "Q",
            "options": [{ "label": "Yes" }, { "label": "No" }] }] }))
        .unwrap()
        .remove(0);
        assert_eq!(picked(&single, "No"), vec![1]);
        assert_eq!(picked(&single, "Yes, No"), Vec::<usize>::new());
        assert_eq!(picked(&single, "maybe later"), Vec::<usize>::new());
    }

    // Claude Code 2.1.332 records a multi-select pick with a comma or a quote in it as a JSON
    // string (the answers of captures M1 to M3, from their transcripts).
    #[test]
    fn picked_reads_a_quoted_part_as_its_label() {
        let q = |labels: &[&str]| {
            let options: Vec<Value> = labels.iter().map(|l| json!({ "label": l })).collect();
            normalize_questions(
                &json!({ "questions": [{ "question": "Q", "multiSelect": true, "options": options }] }),
            )
            .unwrap()
            .remove(0)
        };
        let m1 = q(&[
            "Ham, cooked (Recommended)",
            "Mushrooms",
            "Olives \"black\" ones",
            "Pineapple",
        ]);
        assert_eq!(
            picked(&m1, r#""Ham, cooked (Recommended)", Mushrooms"#),
            vec![0, 1]
        );
        assert_eq!(picked(&m1, r#""Ham, cooked (Recommended)""#), vec![0]);
        assert_eq!(
            picked(&m1, r#"Mushrooms, "Olives \"black\" ones", Pineapple"#),
            vec![1, 2, 3]
        );
        let m2 = q(&["Water, still", "Tea", "Juice \"fresh\""]);
        // The typed "milk, cold" is quoted too, and selects nothing.
        assert_eq!(
            picked(&m2, r#""Water, still", "Juice \"fresh\"", "milk, cold""#),
            vec![0, 2]
        );
        let m3 = q(&["Back\\slash", "Both\\here, too", "It's; fine", "Plain"]);
        assert_eq!(
            picked(
                &m3,
                r#"Back\slash, "Both\\here, too", It's; fine, Plain,  padded "#
            ),
            vec![0, 1, 2, 3]
        );
        // Unquoted, as a transcript may still hold it, and a label that only starts with a quote.
        assert_eq!(
            picked(&m1, "Ham, cooked (Recommended), Mushrooms"),
            vec![0, 1]
        );
        let odd = q(&["\"Maybe\" later", "Now"]);
        assert_eq!(picked(&odd, r#""Maybe" later, Now"#), vec![0, 1]);
        assert_eq!(picked(&odd, r#""\"Maybe\" later", Now"#), vec![0, 1]);
    }
}
