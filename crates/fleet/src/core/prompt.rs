//! Prompts a session's terminal shows, read off its screen (`tmux capture-pane`): Claude
//! Code's permission prompts ("Do you want to proceed?") and `AskUserQuestion` form, and
//! Codex's approval prompts ("Would you like to run the following command?").
//!
//! A prompt counts only when it is the **live** one: its numbered answers sit at the bottom of
//! the screen with at most a short footer under them and no input box (composer). The same
//! words quoted in the conversation are followed by more conversation and the composer, so
//! they never count.

use serde::Serialize;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::core::harness::Harness;
use crate::core::questions::Question;
use crate::core::transcript::fnv1a;

/// At most this many non-empty lines may follow a live prompt's last answer (its footer:
/// "Esc to cancel · Tab to amend", "Press enter to confirm or esc to cancel").
const MAX_FOOTER_LINES: usize = 4;
/// How far above its answers a Codex prompt's title may be (the command, its reason and the
/// environment lie between them).
const MAX_CODEX_PROMPT_LINES: usize = 60;
/// How far above its answers a Claude Code prompt's frame may be: a tall command pushes it
/// up, into the scrollback the caller captures.
const MAX_CLAUDE_PROMPT_LINES: usize = 1000;
/// How far above its first answer a question form's top may be.
const MAX_FORM_HEAD_LINES: usize = 40;

/// The line a capture puts between scrollback and the visible screen. Only the visible
/// screen decides whether a prompt is live; the scrollback above only extends it upward (the
/// top of a tall prompt). A text without it is all visible.
pub const VISIBLE_MARK: &str = "\u{1}fleet:visible\u{1}";

/// The screen's lines without their frames, and the index of the first visible one.
fn screen_lines(screen: &str) -> (Vec<&str>, usize) {
    let mut lines = Vec::new();
    let mut visible_from = 0;
    for l in screen.lines() {
        if l == VISIBLE_MARK {
            visible_from = lines.len();
        } else {
            lines.push(content(l));
        }
    }
    (lines, visible_from)
}

/// Characters drawing boxes around a prompt or the screen, never part of its text.
const FRAME: &[char] = &['│', '┃', '╭', '╮', '╰', '╯', '║'];

/// Cursor markers a selection list puts before the focused answer.
const MARKERS: &[char] = &['❯', '›', '>'];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Choice {
    /// 1-based, as on screen.
    pub n: usize,
    pub label: String,
    /// The one key that picks this answer outright (tmux key name): Claude Code takes the
    /// answer's number, Codex the shortcut in its label (`(y)`, `(esc)`). `None`: pick it by
    /// moving the cursor.
    #[serde(skip)]
    pub key: Option<String>,
}

/// A permission / approval prompt on screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScreenPrompt {
    /// Fingerprint of the prompt's wording (title, detail, answers): pass it back with
    /// `--prompt` so the answer lands only on this very prompt.
    pub id: String,
    /// The question it asks ("Do you want to proceed?").
    pub title: String,
    /// What it is about: the lines between its top and its answers (a command, a file).
    pub detail: Vec<String>,
    pub choices: Vec<Choice>,
    /// The answer the cursor is on (1 when untouched).
    pub selected: usize,
}

/// Why the prompt on screen cannot be answered as it stands: a code from a fixed set (`detail`
/// in `fleet answer --json`), so a caller can log it. Never screen or transcript text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// No prompt or form of the kind asked about ends the screen.
    NoForm,
    /// One is there, but not all of it is on the captured screen: its top cut off, or only some
    /// of its answers shown (a list too tall for the pane, drawn a window at a time).
    Clipped,
    /// One is there in a layout fleet cannot read for sure: a form with the preview layout's
    /// footer it cannot walk (no box edge on option 1's row, numbers with a gap, a row left of
    /// the box that is neither an option nor a wrapped label), a frame or a title it cannot
    /// tell, answers it cannot walk.
    LayoutUnsupported,
    /// The form's tabs are not the question's.
    Tabs,
    /// The form asks another question.
    Question,
    /// The form's answers are not the question's: labels, descriptions, single or
    /// multi-select, the rows after them.
    Options,
    /// Something is done to it already: a tab answered, a box ticked, text typed.
    Touched,
    /// Its cursor is off the first answer (or the form shows another of its questions).
    CursorMoved,
    /// The screen shows another prompt than the one asked about.
    DifferentPrompt,
}

impl Detail {
    pub const ALL: [Detail; 9] = [
        Detail::NoForm,
        Detail::Clipped,
        Detail::LayoutUnsupported,
        Detail::Tabs,
        Detail::Question,
        Detail::Options,
        Detail::Touched,
        Detail::CursorMoved,
        Detail::DifferentPrompt,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Detail::NoForm => "no_form",
            Detail::Clipped => "clipped",
            Detail::LayoutUnsupported => "layout_unsupported",
            Detail::Tabs => "tabs",
            Detail::Question => "question",
            Detail::Options => "options",
            Detail::Touched => "touched",
            Detail::CursorMoved => "cursor_moved",
            Detail::DifferentPrompt => "different_prompt",
        }
    }

    /// The failure kind a refusal for it is: a prompt on screen but not read whole is
    /// `prompt_incomplete`; one that is not there, another, or touched `prompt_not_on_screen`.
    pub fn kind(self) -> &'static str {
        match self {
            Detail::Clipped | Detail::LayoutUnsupported => "prompt_incomplete",
            _ => "prompt_not_on_screen",
        }
    }
}

/// What reading a permission prompt off the screen found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptRead {
    None,
    /// A prompt is there, but not all of it: what it is about is out of the captured text, so
    /// it could not be told apart from another prompt with the same answers. Why, as a code
    /// ([`Detail::Clipped`] or [`Detail::LayoutUnsupported`]) and in words.
    Incomplete(Detail, String),
    Prompt(ScreenPrompt),
}

/// A screen line without its frame and surrounding whitespace.
fn content(line: &str) -> &str {
    line.trim().trim_matches(FRAME).trim()
}

/// A screen line as drawn, only without a side frame (`│ … │`: a box character at column 0
/// and one at the end) and trailing blanks: its indentation kept. A prompt's identity is made
/// of these, because whitespace is part of a command (`os.remove(x)` inside or outside an `if`
/// block is another command). And a rule at column 0 is the prompt's frame, while the lines
/// inside the frame are padded: a rule-like line of a command is indented, never mistaken for
/// the frame. So a line that starts with blanks keeps them, box characters at both ends or not:
/// an indented `╭────╮` or `│x│` is a line of the command, never one drawn from column 0.
fn literal(line: &str) -> &str {
    let l = line.trim_end();
    let mut ends = l.chars();
    match (ends.next(), ends.next_back()) {
        (Some(a), Some(b)) if FRAME.contains(&a) && FRAME.contains(&b) => {
            l[a.len_utf8()..l.len() - b.len_utf8()].trim_end()
        }
        _ => l,
    }
}

/// [`literal`] for every line [`screen_lines`] returns, at the same indexes.
fn literal_lines(screen: &str) -> Vec<&str> {
    screen
        .lines()
        .filter(|l| *l != VISIBLE_MARK)
        .map(literal)
        .collect()
}

/// A horizontal rule: solid (`───`, the top of Claude Code's prompt frame) or dashed (`╌╌╌`,
/// around the command inside it).
fn is_rule(c: &str) -> bool {
    c.chars().count() >= 8 && c.chars().all(|ch| "─━═╌╍┄┅-▔▁".contains(ch))
}

fn is_solid_rule(c: &str) -> bool {
    c.chars().count() >= 8 && c.chars().all(|ch| "─━═".contains(ch))
}

/// The top of Claude Code's confirmation dialogs (`▔▔▔`): "Switch model?" after `/model`,
/// "Change effort level?" after `/effort`, both while the prompt cache is warm. Its title is
/// the dialog's first line, right under it. Claude Code 2.1.308 may draw the hint it shows
/// above the input box over its right end (`▔▔▔ ◐ medium · /effort ▔`): a run of at least 8
/// `▔`, then that hint between blanks, then `▔` to the end.
fn is_dialog_top(c: &str) -> bool {
    let run = c.chars().take_while(|&ch| ch == '▔').count();
    if run < 8 {
        return false;
    }
    let rest = &c[run * '▔'.len_utf8()..];
    if rest.is_empty() {
        return true;
    }
    let hint = rest.trim_end_matches('▔');
    hint.len() < rest.len()
        && hint.starts_with(' ')
        && hint.ends_with(' ')
        && !hint.trim().is_empty()
        && !hint.contains('▔')
}

/// `❯ 1. Yes` → (cursor here, 1, "Yes").
fn option_line(c: &str) -> Option<(bool, usize, &str)> {
    let (cursor, rest) = match c.strip_prefix(MARKERS) {
        Some(r) => (true, r.trim_start()),
        None => (false, c),
    };
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 || digits > 2 {
        return None;
    }
    let n: usize = rest[..digits].parse().ok()?;
    let label = rest[digits..].strip_prefix(". ")?.trim();
    (n >= 1 && !label.is_empty()).then_some((cursor, n, label))
}

/// The input box: a prompt marker with no numbered answer after it.
fn is_composer(c: &str) -> bool {
    c.starts_with(MARKERS) && option_line(c).is_none() && unnumbered_row(c).is_none()
}

fn is_title(c: &str) -> bool {
    const STARTS: [&str; 5] = [
        "Do you want to",
        "Would you like to",
        "Allow ",
        "Do you trust",
        "Proceed?",
    ];
    STARTS.iter().any(|s| c.starts_with(s)) || c.contains("needs your approval")
}

/// The non-empty lines under the last numbered answer, if the screen ends in a live answer
/// list: (index of that answer, the footer lines).
fn live_answers<'a>(lines: &[&'a str], visible_from: usize) -> Option<(usize, Vec<&'a str>)> {
    let last = lines.iter().rposition(|c| option_line(c).is_some())?;
    if last < visible_from {
        return None; // only in the scrollback: no longer on screen
    }
    let footer: Vec<&str> = lines[last + 1..]
        .iter()
        .copied()
        .filter(|c| !c.is_empty())
        .collect();
    if footer.len() > MAX_FOOTER_LINES || footer.iter().any(|c| is_composer(c)) {
        return None;
    }
    Some((last, footer))
}

/// Claude Code's `AskUserQuestion` form (its footer says "Enter to select"), in either layout,
/// or with Claude Code 2.1.339's footer of hints ([`hint_footer`]; its review screen too).
pub fn is_question_form(screen: &str) -> bool {
    let (lines, visible_from) = screen_lines(screen);
    let drawn = literal_lines(screen);
    preview_footer(&lines).is_some_and(|f| f >= visible_from)
        || live_answers(&lines, visible_from)
            .is_some_and(|(_, footer)| footer.iter().any(|c| c.contains("Enter to select")))
        || ends_in_ask_block(&lines, &drawn)
        || ask_form_footer(&lines, visible_from)
            .is_some_and(|f| last_row_over(&lines, &drawn, visible_from, f).is_some())
}

/// The key a Codex answer's label names as its shortcut: `… (y)` → `y`, `… (esc)` → `Escape`.
fn codex_shortcut(label: &str) -> Option<String> {
    let inner = label.strip_suffix(')')?.rsplit_once('(')?.1;
    match inner {
        "esc" => Some("Escape".into()),
        k if k.chars().count() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) => {
            Some(k.into())
        }
        _ => None,
    }
}

/// Does the live list ending at `last` have the shape of Codex's approval answers, read whole
/// or not? An answer (or a line it wraps onto) names its shortcut (`(y)`, `(p)`, `(esc)`), or
/// the footer is the approval's ("Press enter to confirm or esc to cancel", wrapped or not).
/// Its popups (/model, /approvals, /review: "… or esc to go back"), its transcript pager and a
/// numbered draft have neither.
fn codex_answer_shape(lines: &[&str], last: usize, footer: &[&str]) -> bool {
    let answers = lines[..=last].iter().rev().take_while(|c| !c.is_empty());
    answers.chain(footer).any(|c| codex_shortcut(c).is_some())
        || footer.join(" ").contains("esc to cancel")
}

/// Is the live list typed into the input box — a draft, not a prompt? Claude Code draws its
/// input box between two plain rules from column 0, pi its editor too: a raw screen line that
/// is such a rule under the list (not a boxed prompt's bottom, `╰───╯`, nor a padded line).
/// Codex's composer has a footer of its own: "? for shortcuts", "92% context left", "⏎ send ⌃J
/// newline …". Neither is ever under a live prompt's answers.
fn in_input_box(raw_below: &[&str], footer: &[&str], claude: bool) -> bool {
    const COMPOSER: [&str; 3] = ["? for shortcuts", "context left", "⏎ send"];
    let composer = |c: &&str| COMPOSER.iter().any(|m| c.contains(m));
    raw_below.iter().any(|l| is_solid_rule(l.trim_end()))
        || (!claude && footer.iter().any(composer))
}

/// The permission / approval prompt the screen ends in, if any, read the way `harness` draws
/// it. Claude Code frames its prompt (a solid rule above it) and puts what it is about inside
/// the frame; Codex has no frame and puts it between the title and the answers.
pub fn permission_prompt(screen: &str, harness: Harness) -> PromptRead {
    let (lines, visible_from) = screen_lines(screen);
    let Some((last, footer)) = live_answers(&lines, visible_from) else {
        return PromptRead::None;
    };
    if footer.iter().any(|c| c.contains("Enter to select"))
        || ask_form_footer(&lines, visible_from).is_some()
        || ends_in_ask_block(&lines, &literal_lines(screen))
    {
        return PromptRead::None; // an AskUserQuestion form: answered with --question
    }
    let claude = harness == Harness::Claude;
    let raw: Vec<&str> = screen.lines().filter(|l| *l != VISIBLE_MARK).collect();
    if in_input_box(&raw[last + 1..], &footer, claude) {
        return PromptRead::None;
    }
    // Codex (and pi, read by its rules): a list with the approval's answer shape is an approval,
    // and one that cannot be read whole is never taken for no prompt — a rename typed into it
    // would be its answer, and after a key it may be the one answered or a queued one. A list
    // without that shape (a popup, the transcript pager, a draft) is an approval only when it
    // is read whole under its title.
    let shaped = !claude && codex_answer_shape(&lines, last, &footer);
    let unread = |detail: Detail, why: &str| {
        if shaped {
            PromptRead::Incomplete(detail, why.into())
        } else {
            PromptRead::None
        }
    };
    const UNREAD_ANSWERS: &str = "the approval prompt's answers cannot be read whole";
    // Walk up the answer list: numbered N, N-1, … 1; a label that wraps continues on
    // un-numbered lines under it (Claude Code: up to 3; Codex wraps a long one further: the
    // command prefix in "don't ask again for commands that start with …").
    let Some((_, mut expect, _)) = option_line(lines[last]) else {
        return PromptRead::None;
    };
    let mut choices: Vec<(bool, Choice)> = Vec::new();
    let mut wrapped: Vec<&str> = Vec::new();
    let mut i = last;
    let top = loop {
        let c = lines[i];
        if let Some((cursor, n, label)) = option_line(c) {
            if n != expect {
                // Answers left out: a list drawn a window at a time.
                return unread(Detail::Clipped, UNREAD_ANSWERS);
            }
            let mut full = label.to_string();
            for w in wrapped.drain(..).rev() {
                full.push(' ');
                full.push_str(w);
            }
            choices.push((
                cursor,
                Choice {
                    n,
                    label: full,
                    key: None,
                },
            ));
            if n == 1 {
                break i;
            }
            expect -= 1;
        } else if !c.is_empty() && (wrapped.len() < 3 || !claude) && !is_rule(c) {
            wrapped.push(c);
        } else {
            return unread(Detail::LayoutUnsupported, UNREAD_ANSWERS);
        }
        let Some(up) = i.checked_sub(1) else {
            // The captured text starts inside the answers: answer 1 is above it.
            return unread(Detail::Clipped, UNREAD_ANSWERS);
        };
        i = up;
    };
    choices.reverse();
    if choices.len() < 2 {
        return unread(Detail::LayoutUnsupported, UNREAD_ANSWERS);
    }
    let cursors: Vec<usize> = choices
        .iter()
        .filter(|(cur, _)| *cur)
        .map(|(_, c)| c.n)
        .collect();
    let [selected] = cursors[..] else {
        return unread(Detail::LayoutUnsupported, UNREAD_ANSWERS);
    };
    let reach = if claude {
        MAX_CLAUDE_PROMPT_LINES
    } else {
        MAX_CODEX_PROMPT_LINES
    };
    let mut floor = top.saturating_sub(reach);
    let literal = literal_lines(screen);
    if !claude {
        // Codex draws no frame: its title, command and reason share one indent, under the last
        // conversation item (`•`, `›`), which starts at column 0. All between it and the
        // answers is the prompt; out of reach — or not on the captured text at all (a fresh or
        // cleared pane) — the prompt cannot be told whole. It is one if it has the answer shape
        // or a title in sight.
        let Some(above) = (floor..top)
            .rev()
            .find(|&j| literal[j].starts_with(|c: char| !c.is_whitespace()))
        else {
            const TOPLESS: &str = "the top of the approval prompt is off the captured screen";
            return if (floor..top).any(|j| is_title(lines[j])) {
                PromptRead::Incomplete(Detail::Clipped, TOPLESS.into())
            } else {
                unread(Detail::Clipped, TOPLESS)
            };
        };
        floor = above + 1;
    }
    // The title: the nearest prompt-like line above the answers. In a Codex prompt it must be
    // the only one, and read as a title: a line of its command that does ("Allow …") or ends
    // in "?" would otherwise cut the real title and everything above it out of the prompt. So
    // a Codex approval with none — not even a line ending in "?" — is not told whole either;
    // a list with no title and without the answer shape is no approval at all.
    // A rule of the frame: drawn from column 0. A rule-like line inside it is padded content.
    let frame_rule = |j: usize| {
        (is_rule(lines[j]) || (claude && is_dialog_top(lines[j])))
            && !literal[j].starts_with(char::is_whitespace)
    };
    // Claude Code's confirmation dialog: its `▔` top is the nearest frame rule above the
    // answers, with a question right under it. That question is the title, whatever the
    // conversation above the dialog says.
    let dialog = (floor..top).rev().find(|&j| frame_rule(j)).filter(|&j| {
        claude && is_dialog_top(lines[j]) && j + 1 < top && lines[j + 1].ends_with('?')
    });
    let titles: Vec<usize> = (floor..top).filter(|&j| is_title(lines[j])).collect();
    let asks: Vec<usize> = (floor..top).filter(|&j| lines[j].ends_with('?')).collect();
    let t = match (claude, &titles[..], &asks[..]) {
        _ if dialog.is_some() => dialog.map_or(top, |j| j + 1),
        (true, [.., t], _) | (true, [], [.., t]) | (false, [t], _) => *t,
        (true, [], []) => return PromptRead::None,
        (false, [], _) => {
            return unread(
                Detail::LayoutUnsupported,
                "no line of the approval prompt reads as its title",
            );
        }
        (false, _, _) => {
            return PromptRead::Incomplete(
                Detail::LayoutUnsupported,
                "more than one line of the approval prompt reads as its title (one is inside its command)".into(),
            );
        }
    };
    let detail_range = if claude {
        // Everything inside the frame, which starts at the solid rule above the title — or, for
        // a confirmation dialog, at its `▔` top. A frame out of sight would leave the prompt
        // unidentifiable: refuse it.
        let Some(rule) = dialog.or_else(|| {
            (floor..t)
                .rev()
                .find(|&j| frame_rule(j) && is_solid_rule(lines[j]))
        }) else {
            return PromptRead::Incomplete(
                Detail::Clipped,
                "the top of the permission prompt is off the captured screen".into(),
            );
        };
        // The frame's own shape, exactly: its top, then either no other rule before the title
        // or one dashed pair around the command, with the header (" Bash command") between
        // the top and the pair. (The top is the nearest solid rule, so every rule under it is
        // dashed.) Any other rule at column 0 — a lone or a third dashed one, a pair right under
        // the top — means the rule taken for the top may be inside the command: the frame
        // cannot be told, and nothing is guessed.
        let inner: Vec<usize> = (rule + 1..t).filter(|&j| frame_rule(j)).collect();
        let shaped = match inner[..] {
            [] => true,
            [open, _] => (rule + 1..open).any(|j| !lines[j].is_empty()),
            _ => false,
        };
        if !shaped {
            return PromptRead::Incomplete(
                Detail::LayoutUnsupported,
                "the permission prompt's frame is ambiguous (a rule inside its command)".into(),
            );
        }
        rule + 1..top
    } else {
        floor..top
    };
    let detail: Vec<String> = detail_range
        .clone()
        .filter(|&j| j != t && !lines[j].is_empty())
        // Claude Code: all but the frame (a rule-like line of the command is the command);
        // Codex draws no frame, and its rules are decoration.
        .filter(|&j| {
            !if claude {
                frame_rule(j)
            } else {
                is_rule(lines[j])
            }
        })
        .map(|j| lines[j].to_string())
        .collect();
    let title = lines[t].to_string();
    let mut choices: Vec<Choice> = choices
        .into_iter()
        .map(|(_, mut c)| {
            c.key = match harness {
                Harness::Claude if c.n <= 9 => Some(c.n.to_string()),
                Harness::Codex => codex_shortcut(&c.label),
                _ => None,
            };
            c
        })
        .collect();
    // A key two answers claim picks neither for sure: those answers go by the cursor.
    let keys: Vec<Option<String>> = choices.iter().map(|c| c.key.clone()).collect();
    for c in &mut choices {
        if c.key.is_some() && keys.iter().filter(|k| **k == c.key).count() > 1 {
            c.key = None;
        }
    }
    // The identity: the title and every line of what it is about exactly as drawn — the
    // command's indentation, blank lines and rule-like lines included — then the answers. Not
    // Claude Code's frame rules: as wide as the pane, they would make one prompt another at
    // another width.
    let mut wording = literal[t].to_string();
    for j in detail_range.filter(|&j| j != t && !(claude && frame_rule(j))) {
        wording.push('\n');
        wording.push_str(literal[j]);
    }
    for c in &choices {
        wording.push_str(&format!("\n{}. {}", c.n, c.label));
    }
    PromptRead::Prompt(ScreenPrompt {
        id: format!("p2.{:08x}", fnv1a(wording.as_bytes())),
        title,
        detail,
        choices,
        selected,
    })
}

// ------------------------------------------------------------------ question forms

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One row of a question form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormRow {
    /// The number on screen; `None` for multi-select's "Submit" / "Next" row.
    pub n: Option<usize>,
    /// Without its checkbox.
    pub label: String,
    /// Multi-select: whether the box is ticked; `None` without a box.
    pub checked: Option<bool>,
    /// The option's description (wrapped lines joined).
    pub description: String,
    pub cursor: bool,
}

impl FormRow {
    /// The "Type something" row with nothing typed in it: its placeholder as each Claude Code
    /// draws it — `Type something.` (single-select) and `Type something` (multi-select) before
    /// 2.1.339, `Type something else` since. Text typed there replaces it, so text that starts
    /// the same way is typed text.
    pub fn untyped(&self) -> bool {
        self.description.is_empty() && PLACEHOLDERS.contains(&self.label.as_str())
    }

    /// The row's text as typed: its label, then the lines it wraps onto (read as its
    /// description) joined with one space — Claude Code 2.1.339 wraps a long typed answer
    /// under its row (capture Q3-q1-typed).
    pub fn typed(&self) -> String {
        if self.description.is_empty() {
            self.label.clone()
        } else {
            format!("{} {}", self.label, self.description)
        }
    }
}

/// The "Type something" row's placeholders ([`FormRow::untyped`]).
pub const PLACEHOLDERS: [&str; 3] = ["Type something.", "Type something", "Type something else"];

/// Claude Code's `AskUserQuestion` form as the screen shows it: one tab per question, the
/// active question and its rows — the options, "Type something", (multi-select) "Submit" /
/// "Next", "Chat about this" (in the preview layout: the options, then "Chat about this").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    /// (header, touched: ☒ — answered, or an option ticked; `✔` after the header on the `Ask`
    /// row).
    pub tabs: Vec<(String, bool)>,
    /// The active question, its wrapped lines joined.
    pub question: String,
    pub rows: Vec<FormRow>,
    /// The head (tabs, question) was read up to the form's top: its rule or its tab bar. Not
    /// when the walk up from row 1 ran off the captured text (the form taller than the pane,
    /// which a fullscreen TUI keeps no scrollback for) or past [`MAX_FORM_HEAD_LINES`].
    pub head_whole: bool,
    /// The head is Claude Code 2.1.339's `Ask` row ([`ask_row_at`]), its text: a form with no
    /// "Chat about this" row under its answers, its tabs read against the question's headers
    /// ([`Form::marks`]).
    pub ask_row: Option<String>,
    /// How the active question is drawn: each question of a form in its own layout.
    pub layout: Layout,
}

/// How a question form draws its active question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    /// Each option with its description, "Type something", (multi-select) "Submit" / "Next",
    /// a numbered "Chat about this" (none under an `Ask` row: Claude Code 2.1.339).
    Plain,
    /// Claude Code 2.1.312's layout for a single-select question whose options have previews
    /// ([`Question::preview_layout`]): the options in a left column, the focused option's
    /// preview in a box right of `column` (never read), no descriptions, no "Type something",
    /// a notes row, "Chat about this" unnumbered — the last of [`Form::rows`].
    Preview {
        /// The box's left edge, in terminal cells: the `┌` on option 1's row.
        column: usize,
        notes: Notes,
        /// The footer is the notes field's ("ctrl+g to edit in Vim"): the field is open.
        notes_field: bool,
    },
}

/// The preview layout's notes row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notes {
    /// `Notes: press n to add notes`.
    Untouched,
    /// `Notes: Add notes on this design…`: the field open, nothing typed.
    Open,
    /// `Notes: <text>`.
    Typed(String),
}

/// "Submit" / "Next" in a multi-select form (no number), with or without the cursor.
fn unnumbered_row(c: &str) -> Option<bool> {
    let (cursor, rest) = match c.strip_prefix(MARKERS) {
        Some(r) => (true, r.trim_start()),
        None => (false, c),
    };
    matches!(rest, "Submit" | "Next").then_some(cursor)
}

/// `[ ] Apple` / `[✔] Apple` → (Some(ticked), "Apple").
fn checkbox(label: &str) -> (Option<bool>, &str) {
    if let Some(rest) = label.strip_prefix("[ ]") {
        return (Some(false), rest.trim_start());
    }
    for tick in ["[✔]", "[✓]", "[x]", "[X]", "[■]"] {
        if let Some(rest) = label.strip_prefix(tick) {
            return (Some(true), rest.trim_start());
        }
    }
    (None, label)
}

/// `←  ☐ Color  ☒ Fruits  ✔ Submit  →` → [("Color", false), ("Fruits", true)].
fn parse_tabs(c: &str) -> Option<Vec<(String, bool)>> {
    if !c.starts_with('←') && !c.contains('☐') && !c.contains('☒') {
        return None;
    }
    // The row's own arrows are at its ends ("←  ☐ Color  ☐ Fruits  ✔ Submit  →"); an arrow
    // inside a header ("A→B→A") is the header's, so a tab ends only at the next box or Submit.
    let row = c.trim_end();
    let row = row.strip_suffix('→').unwrap_or(row);
    let mut tabs = Vec::new();
    let mut rest = row;
    while let Some(i) = rest.find(['☐', '☒']) {
        let touched = rest[i..].starts_with('☒');
        let after = &rest[i + '☐'.len_utf8()..];
        let end = after.find(['☐', '☒', '✔']).unwrap_or(after.len());
        tabs.push((after[..end].trim().to_string(), touched));
        rest = &after[end..];
    }
    (!tabs.is_empty()).then_some(tabs)
}

/// Claude Code 2.1.339's head at line `at`, right under the form's top rule, up to the blank
/// line over the question (before `first`, row 1): `Ask · Door` for a lone question, `Ask
/// Color ✔   Fruits   Submit` for several — a tab per question, `✔` after one answered (or
/// with a box ticked), at least two blanks between tabs (the active tab is drawn in reverse
/// video, a blank padding it on each side). A narrow pane wraps the row onto more lines, whole
/// tabs at a time, never inside a header (captures Q2 at 64 to 80 columns): its lines are
/// joined with three blanks. The tabs
/// are split at two or more blanks, so a header holding two blanks (or ending in ` ✔`) reads
/// wrongly here: matching reads the row against the question's headers ([`ask_marks`]).
fn ask_row_at(lines: &[&str], at: usize, first: usize) -> Option<AskRow> {
    let end = (at..first).find(|&i| lines[i].is_empty())?;
    if end == at {
        return None;
    }
    let row = lines[at..end].join("   ");
    if let Some(header) = row.strip_prefix("Ask · ") {
        let tabs = vec![(header.trim().to_string(), false)];
        return (end == at + 1).then(|| AskRow {
            tabs,
            text: row.clone(),
            end,
        });
    }
    let parts: Vec<&str> = row
        .strip_prefix("Ask  ")?
        .split("  ")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let (last, tabs) = parts.split_last()?;
    if *last != "Submit" || tabs.is_empty() {
        return None;
    }
    let tabs = tabs
        .iter()
        .map(|t| match t.strip_suffix(" ✔") {
            Some(header) => (header.trim_end().to_string(), true),
            None => (t.to_string(), false),
        })
        .collect();
    Some(AskRow {
        tabs,
        text: row,
        end,
    })
}

/// An `Ask` row as [`ask_row_at`] reads it.
struct AskRow {
    /// Split at two or more blanks, `✔` read as a mark.
    tabs: Vec<(String, bool)>,
    /// Its lines joined with three blanks.
    text: String,
    /// The blank line under it, over the question.
    end: usize,
}

/// An `Ask` row's text ([`ask_row_at`]) read against `headers`, in order: `Ask · <header>` for
/// one, else `Ask  ` then each header with ` ✔` after it or not, three blanks after each, then
/// `Submit`. Which are marked answered; `None` when the row is not these headers'.
fn ask_marks(row: &str, headers: &[&str]) -> Option<Vec<bool>> {
    if let [header] = headers {
        return (row.strip_prefix("Ask · ") == Some(*header)).then(|| vec![false]);
    }
    let mut rest = row.strip_prefix("Ask  ")?;
    let mut marks = Vec::new();
    for header in headers {
        rest = rest.strip_prefix(*header)?;
        let marked = rest.starts_with(" ✔   ");
        if marked {
            rest = &rest[" ✔".len()..];
        }
        marks.push(marked);
        rest = rest.strip_prefix("   ")?;
    }
    (rest == "Submit").then_some(marks)
}

/// The hints Claude Code 2.1.339 puts in a question form's footer, as many as the pane's width
/// and the cursor's row call for.
const FORM_HINTS: [&str; 8] = [
    "↑/↓ to navigate",
    "←/→ to switch",
    "Enter to select",
    "Enter to submit",
    "Enter to confirm",
    "Space to toggle",
    "ctrl+g to edit in Vim",
    "Esc to cancel",
];

/// Claude Code 2.1.339's question form (and review screen) footer: hints only, `·` between
/// them, the last "Esc to cancel" — `↑/↓ to navigate · ←/→ to switch · Enter to select · Esc
/// to cancel`; on the "Type something else" row `… · Enter to submit · ctrl+g to edit in Vim ·
/// …`, on a multi-select one `… · Space to toggle · …`, on its "Submit" / "Next" row `… · Enter
/// to confirm · …`; a narrow pane leaves hints out (`←/→ to switch · Enter to select · Esc to
/// cancel` at 64 columns). Its index, when it is the screen's last non-empty line, visible.
/// Never "Esc to cancel" alone: the second line of a longer footer wrapped at 80 columns
/// (Claude Code 2.1.312's preview layout, capture P2). A permission prompt's footer holds
/// other hints (2.1.339: `Tab to amend · ctrl+x r to report unwanted prompt · Esc to cancel`).
/// Claude Code 2.1.345 draws the form's hints in lower case (`enter to select · esc to cancel`;
/// `ctrl+g to edit in Vim` as before), its permission prompt's and its folder-trust dialog's
/// too, so hints are matched whatever their case ([`is_hint`]).
fn hint_footer(lines: &[&str], visible_from: usize) -> Option<usize> {
    let i = lines.iter().rposition(|c| !c.is_empty())?;
    let hints: Vec<&str> = lines[i].split(" · ").map(str::trim).collect();
    (i >= visible_from
        && hints.len() >= 2
        && hints.last().is_some_and(|h| is_hint(h, "Esc to cancel"))
        && hints
            .iter()
            .all(|h| FORM_HINTS.iter().any(|f| is_hint(h, f))))
    .then_some(i)
}

/// Is `shown` the footer hint `hint`, in any case? Claude Code 2.1.339 capitalises a key's name
/// (`Enter to select`), 2.1.345 does not (`enter to select`).
fn is_hint(shown: &str, hint: &str) -> bool {
    shown.eq_ignore_ascii_case(hint)
}

/// [`hint_footer`], when it is a question form's or its review's: it holds a hint only a
/// question form shows, or the nearest solid rule above it tops an `Ask` row. Never Claude
/// Code's bypass-permissions warning (`Enter to confirm · Esc to cancel`, no `Ask` row) nor
/// another confirmation dialog, which are read as permission prompts.
fn ask_form_footer(lines: &[&str], visible_from: usize) -> Option<usize> {
    const QUESTION_ONLY: [&str; 5] = [
        "←/→ to switch",
        "Enter to select",
        "Enter to submit",
        "Space to toggle",
        "ctrl+g to edit in Vim",
    ];
    let footer = hint_footer(lines, visible_from)?;
    let own = lines[footer]
        .split(" · ")
        .any(|h| QUESTION_ONLY.iter().any(|q| is_hint(h.trim(), q)));
    let under_ask = || {
        (footer.saturating_sub(MAX_FORM_HEAD_LINES * 4)..footer)
            .rev()
            .find(|&i| is_solid_rule(lines[i]))
            .and_then(|rule| lines.get(rule + 1))
            .is_some_and(|c| c.starts_with("Ask  ") || c.starts_with("Ask · "))
    };
    (own || under_ask()).then_some(footer)
}

/// How far up from the screen's end [`ends_in_ask_block`] looks for the form's top rule.
const MAX_ASK_BLOCK_LINES: usize = 400;

/// Does the screen end in a block drawn as Claude Code's question form (2.1.339 on) and its
/// review are, whatever its footer says? Up from the last line (`drawn`: the lines as drawn),
/// every non-blank line is indented, up to a solid rule from the left edge whose next line is an
/// `Ask` row (`Ask  <header>   …` or `Ask · <header>`), with a numbered row among them. A line
/// drawn from the left edge on the way — the transcript (`⏺ …`), a dialog's `▔` top, an input
/// box's rule and its `❯` — ends the block first: no form, nor one whose top was left in the
/// scrollback.
///
/// Such a block is a question form even with a footer fleet doesn't know yet (a hint it has not
/// seen): one it cannot read ([`Detail::LayoutUnsupported`]), never a permission prompt with the
/// question for its title, and never a screen without a prompt that `send` would type into.
fn ends_in_ask_block(lines: &[&str], drawn: &[&str]) -> bool {
    let mut numbered = false;
    for i in (lines.len().saturating_sub(MAX_ASK_BLOCK_LINES)..lines.len()).rev() {
        if lines[i].is_empty() {
            continue;
        }
        if drawn[i].starts_with('─') && is_solid_rule(lines[i]) {
            return numbered
                && lines
                    .get(i + 1)
                    .is_some_and(|c| c.starts_with("Ask  ") || c.starts_with("Ask · "));
        }
        if !drawn[i].starts_with(' ') {
            return false;
        }
        numbered |= option_line(lines[i]).is_some();
    }
    false
}

/// The last numbered row of a form whose screen ends in [`hint_footer`] `footer`, if the rows
/// run down to it: between them only a typed answer's or a description's wrapped lines
/// (indented, whatever they read), "Submit" / "Next" and blank lines — no input box, no rule
/// drawn from the left edge (an input box's, under the rows) — at most
/// [`MAX_FORM_HEAD_LINES`] lines. `drawn`: the same lines as drawn ([`literal_lines`]).
fn last_row_over(
    lines: &[&str],
    drawn: &[&str],
    visible_from: usize,
    footer: usize,
) -> Option<usize> {
    let last = (0..footer)
        .rev()
        .find(|&i| option_line(lines[i]).is_some())?;
    (last >= visible_from
        && footer - last <= MAX_FORM_HEAD_LINES
        && !(last + 1..footer).any(|i| is_composer(lines[i]) || edge_rule(lines[i], drawn[i])))
    .then_some(last)
}

/// A rule drawn from the left edge (`c` the line's content, `drawn` the line as drawn): a
/// frame's or an input box's, never a wrapped line of text indented under a row.
fn edge_rule(c: &str, drawn: &str) -> bool {
    is_rule(c) && !drawn.starts_with(' ')
}

/// The screen ends in rows over a footer of form hints ([`hint_footer`]) — a question form's,
/// even one whose top is off the screen and that [`read_form`] cannot read.
pub fn shows_form_rows(screen: &str) -> bool {
    let (lines, visible_from) = screen_lines(screen);
    let drawn = literal_lines(screen);
    hint_footer(&lines, visible_from)
        .is_some_and(|f| last_row_over(&lines, &drawn, visible_from, f).is_some())
}

/// The question form the screen ends in, if any.
pub fn parse_form(screen: &str) -> Option<Form> {
    read_form(screen).ok()
}

/// The question form the screen ends in, or why there is none to read: [`Detail::NoForm`] (no
/// live list with the form's footer, "Enter to select"), [`Detail::Clipped`] (the footer is
/// there, but its numbered rows do not run whole up to row 1 on the captured text: row 1 above
/// it, or rows left out — a list too tall for the pane is drawn a window at a time),
/// [`Detail::LayoutUnsupported`] (the preview layout's footer, but rows it cannot walk; see
/// [`read_preview_form`]; or a list under an `Ask` row whose footer holds a hint fleet doesn't
/// know, see [`ends_in_ask_block`]).
pub fn read_form(screen: &str) -> Result<Form, Detail> {
    if let Some(form) = read_preview_form(screen) {
        return form;
    }
    let (lines, visible_from) = screen_lines(screen);
    let drawn = literal_lines(screen);
    // Where the rows end: Claude Code 2.1.339's footer, the screen's last line, under them —
    // a typed answer wrapped under its row and multi-select's "Submit" / "Next" row come after
    // the last numbered row there — or, before it, the last numbered row ("Chat about this")
    // over a footer holding "Enter to select" (and no rule: an input box's).
    let (last, end) = match ask_form_footer(&lines, visible_from) {
        Some(footer) => (
            last_row_over(&lines, &drawn, visible_from, footer).ok_or(Detail::NoForm)?,
            footer,
        ),
        None => {
            if ends_in_ask_block(&lines, &drawn) {
                // A form drawn as 2.1.339's is, its footer holding a hint fleet doesn't know.
                return Err(Detail::LayoutUnsupported);
            }
            let (last, footer) = live_answers(&lines, visible_from).ok_or(Detail::NoForm)?;
            if !footer.iter().any(|c| c.contains("Enter to select"))
                || footer.iter().any(|c| is_rule(c))
            {
                return Err(Detail::NoForm);
            }
            (last, last + 1)
        }
    };
    // Up from the last numbered row to row 1, over descriptions, the Submit/Next row and the
    // rule before "Chat about this".
    let mut first = None;
    let mut expect = option_line(lines[last]).ok_or(Detail::NoForm)?.1;
    for i in (0..=last).rev() {
        if let Some((_, n, _)) = option_line(lines[i]) {
            if n != expect {
                return Err(Detail::Clipped);
            }
            if n == 1 {
                first = Some(i);
                break;
            }
            expect -= 1;
        }
        if last - i > 200 {
            return Err(Detail::Clipped);
        }
    }
    let first = first.ok_or(Detail::Clipped)?;
    let head = read_head(&lines, first);
    // Rows past the last numbered one only under an `Ask` row: an older form's end at
    // "Chat about this".
    let end = if head.ask_row.is_some() {
        end
    } else {
        last + 1
    };
    // Under an `Ask` row "Submit" / "Next" is multi-select's last row, right over the footer:
    // a typed answer's wrapped line reading so is the answer's.
    let tail = (first..end).rev().find(|&i| !lines[i].is_empty());
    let mut rows: Vec<FormRow> = Vec::new();
    for i in first..end {
        let c = lines[i];
        if c.is_empty() || edge_rule(c, drawn[i]) {
            continue;
        }
        let control = head.ask_row.is_none()
            || (Some(i) == tail
                && rows
                    .iter()
                    .rev()
                    .find(|r| r.n.is_some())
                    .is_some_and(|r| r.checked.is_some()));
        if let Some((cursor, n, label)) = option_line(c) {
            let (checked, label) = checkbox(label);
            rows.push(FormRow {
                n: Some(n),
                label: label.to_string(),
                checked,
                description: String::new(),
                cursor,
            });
        } else if let Some(cursor) = unnumbered_row(c).filter(|_| control) {
            let label = c.trim_start_matches(MARKERS).trim().to_string();
            rows.push(FormRow {
                n: None,
                label,
                checked: None,
                description: String::new(),
                cursor,
            });
        } else if let Some(row) = rows.last_mut() {
            if !row.description.is_empty() {
                row.description.push(' ');
            }
            row.description.push_str(c);
        }
    }
    Ok(Form {
        tabs: head.tabs,
        question: head.question,
        rows,
        head_whole: head.whole,
        ask_row: head.ask_row,
        layout: Layout::Plain,
    })
}

/// What [`read_head`] read above a form's row 1.
struct Head {
    tabs: Vec<(String, bool)>,
    /// The question's lines joined.
    question: String,
    /// Read up to the form's top ([`Form::head_whole`]).
    whole: bool,
    /// The top's `Ask` row ([`Form::ask_row`]).
    ask_row: Option<String>,
}

/// A form's head above its row 1 (`first`): the tabs line and the question, up to the form's
/// top rule or tab bar. Under the rule may be Claude Code 2.1.339's `Ask` row, then a blank
/// line, then the question ([`ask_row_at`]). A question longer than 80 characters (Claude Code
/// 2.1.312, in either layout; captures N1, H2–H4), or one that wraps (2.1.339, captures Q1),
/// carries a `│ ` gutter on every line: [`content`] drops it with the frame.
fn read_head(lines: &[&str], first: usize) -> Head {
    let floor = first.saturating_sub(MAX_FORM_HEAD_LINES);
    let mut tabs = Vec::new();
    // The first line of the question, when the head was read up to its top.
    let mut top = None;
    let mut ask_row = None;
    for j in (floor..first).rev() {
        let c = lines[j];
        if is_solid_rule(c) {
            top = Some(j + 1);
            if let Some(row) = ask_row_at(lines, j + 1, first) {
                tabs = row.tabs;
                ask_row = Some(row.text);
                top = Some(row.end);
            }
            break;
        }
        if let Some(t) = parse_tabs(c) {
            tabs = t;
            top = Some(j + 1);
            break;
        }
    }
    let question: Vec<&str> = lines[top.unwrap_or(floor)..first]
        .iter()
        .copied()
        .filter(|c| !c.is_empty())
        .collect();
    Head {
        tabs,
        question: squash(&question.join(" ")),
        whole: top.is_some(),
        ask_row,
    }
}

// ------------------------------------------------------------------ the preview layout

/// What the preview layout's footer holds, every variant: "Enter to select · ↑/↓ to navigate ·
/// n to add notes · [Tab to switch questions · ][ctrl+g to edit in Vim · ]Esc to cancel".
const PREVIEW_FOOTER: [&str; 2] = ["Enter to select", "n to add notes"];
/// How far above "Chat about this"'s rule the notes row may be (a typed note wrapped under it).
const MAX_NOTES_LINES: usize = 12;
/// How far above the notes row option 1 may be (a box as tall as the pane, labels wrapped).
const MAX_PREVIEW_ROWS: usize = 200;

/// The preview layout's footer, if the screen ends in one: its index. It is the last non-empty
/// line — or the one right above it when that is a rule from the left edge (the input box's
/// top, which Claude Code 2.1.312 drew under a live form when it carried a badge: `─── PR #N
/// ─`) — and holds both "Enter to select" and "n to add notes". At 80 columns the longer
/// footers wrap (`… · Tab to switch questions · ` / `Esc to cancel`; `… · ctrl+g to edit in
/// Vim · Esc` / `to cancel`, captures P2 and P3): when the last line alone doesn't hold the
/// markers, the two last non-empty lines joined with a space do, and the index is the first's.
fn preview_footer(lines: &[&str]) -> Option<usize> {
    let mut filled = (0..lines.len()).rev().filter(|&i| !lines[i].is_empty());
    let mut footer = filled.next()?;
    if lines[footer].starts_with("────────") {
        footer = filled.next()?;
    }
    let holds = |text: &str| PREVIEW_FOOTER.iter().all(|m| text.contains(m));
    if holds(lines[footer]) {
        return Some(footer);
    }
    let first = (0..footer).rev().find(|&i| !lines[i].is_empty())?;
    let joined = format!("{} {}", lines[first].trim(), lines[footer].trim());
    holds(&joined).then_some(first)
}

/// `❯ 1. Label` / `  2. Label` from the left edge (a line as drawn): (cursor, number, label).
/// Never a box row (spaces up to the box) nor a wrapped label (four spaces).
fn preview_option(line: &str) -> Option<(bool, usize, &str)> {
    let (cursor, rest) = match line.strip_prefix("❯ ") {
        Some(rest) => (true, rest),
        None => (false, line.strip_prefix("  ")?),
    };
    if !rest.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let (_, n, label) = option_line(rest)?;
    Some((cursor, n, label))
}

/// The terminal cell where the box's top-left corner (`┌` then `─`) starts on `line`.
fn box_column(line: &str) -> Option<usize> {
    let mut col = 0;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '┌' && chars.peek() == Some(&'─') {
            return Some(col);
        }
        col += c.width().unwrap_or(0);
    }
    None
}

/// `line` (as drawn) split at terminal cell `column`: (left of it, trailing blanks dropped; from
/// it on).
fn cut_at(line: &str, column: usize) -> (&str, &str) {
    let mut col = 0;
    for (i, c) in line.char_indices() {
        if col >= column {
            return (line[..i].trim_end(), &line[i..]);
        }
        col += c.width().unwrap_or(0);
    }
    (line.trim_end(), "")
}

/// The question form in Claude Code 2.1.312's preview layout the screen ends in (`None`: the
/// screen does not end in its footer, see [`preview_footer`]). Read from the bottom up: the
/// footer, "Chat about this" (`❯ ` when the cursor is on it), a solid rule, the notes row,
/// then the options and the box — every row from option 1's down to the notes row cut at the
/// column of the `┌` on option 1's row, what is right of it the box (never read), left of it
/// an option row, a label's wrapped line (four spaces in, joined to the label with one space)
/// or nothing — then the question and the tab bar as [`read_form`] reads them.
///
/// [`Detail::Clipped`] when option 1 is not on the captured text (the head is checked by
/// [`Form::ready`], as for any form); [`Detail::LayoutUnsupported`] when the footer is there
/// but the rest cannot be walked so — never [`Detail::NoForm`]. The box may be cut short
/// (`├─── ✂ ─── N lines hidden ───┤`): it is not read, so that clips nothing.
fn read_preview_form(screen: &str) -> Option<Result<Form, Detail>> {
    let (lines, visible_from) = screen_lines(screen);
    let footer = preview_footer(&lines)?;
    if footer < visible_from {
        return Some(Err(Detail::NoForm)); // only in the scrollback: no longer on screen
    }
    let drawn: Vec<&str> = screen
        .lines()
        .filter(|l| *l != VISIBLE_MARK)
        .map(str::trim_end)
        .collect();
    Some(walk_preview_form(&lines, &drawn, footer))
}

fn walk_preview_form(lines: &[&str], drawn: &[&str], footer: usize) -> Result<Form, Detail> {
    const UNREAD: Detail = Detail::LayoutUnsupported;
    let above = |from: usize| (0..from).rev().find(|&j| !lines[j].is_empty());
    // "Chat about this", unnumbered, then the rule above it.
    let chat = above(footer).ok_or(UNREAD)?;
    let chat_cursor = match lines[chat].strip_prefix(MARKERS) {
        Some(rest) if rest.trim() == "Chat about this" => true,
        None if lines[chat] == "Chat about this" => false,
        _ => return Err(UNREAD),
    };
    let rule = above(chat)
        .filter(|&j| is_solid_rule(lines[j]))
        .ok_or(UNREAD)?;
    // The notes row: the nearest "Notes:" above the rule; anything between them is a typed
    // note's wrapped lines, checked against the box's column below.
    let notes_row = (rule.saturating_sub(MAX_NOTES_LINES)..rule)
        .rev()
        .find(|&j| lines[j].starts_with("Notes:"))
        .ok_or(UNREAD)?;
    // Option 1's row, up over the options and the box: rows as drawn, from the left edge. A
    // line that starts there and is no option (the question, the tab bar, the form's top rule)
    // is above the options: option 1 is not under it.
    let floor = notes_row.saturating_sub(MAX_PREVIEW_ROWS);
    let mut first = None;
    for j in (floor..notes_row).rev() {
        match preview_option(drawn[j]) {
            Some((_, 1, _)) => {
                first = Some(j);
                break;
            }
            Some(_) => {}
            None if drawn[j].starts_with(|c: char| !c.is_whitespace()) => return Err(UNREAD),
            None => {}
        }
    }
    let first = first.ok_or(Detail::Clipped)?;
    let column = box_column(drawn[first]).ok_or(UNREAD)?;
    let mut rows: Vec<FormRow> = Vec::new();
    // A label's wrapped line may follow its option row or another wrapped line only.
    let mut wraps = false;
    for line in &drawn[first..notes_row] {
        let (left, _box) = cut_at(line, column);
        if let Some((cursor, n, label)) = preview_option(left) {
            if n != rows.len() + 1 {
                return Err(UNREAD);
            }
            rows.push(FormRow {
                n: Some(n),
                label: label.to_string(),
                checked: None,
                description: String::new(),
                // With the cursor on "Chat about this", the option last focused keeps its `❯`
                // (the box still shows its preview; captures A-down3, A-down4, G-step2–5):
                // the cursor is on "Chat about this".
                cursor: cursor && !chat_cursor,
            });
            wraps = true;
        } else if left.is_empty() {
            wraps = false;
        } else if wraps && left.starts_with("    ") {
            let row = rows.last_mut().ok_or(UNREAD)?;
            row.label.push(' ');
            row.label.push_str(left.trim());
        } else {
            return Err(UNREAD);
        }
    }
    // The notes row and what lies under it: nothing left of the box's column.
    for line in &drawn[notes_row..rule] {
        if !cut_at(line, column).0.is_empty() {
            return Err(UNREAD);
        }
    }
    let note = std::iter::once(&lines[notes_row]["Notes:".len()..])
        .chain(lines[notes_row + 1..rule].iter().copied())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let notes = match note.as_str() {
        "press n to add notes" => Notes::Untouched,
        "Add notes on this design…" => Notes::Open,
        _ => Notes::Typed(note),
    };
    rows.push(FormRow {
        n: None,
        label: "Chat about this".into(),
        checked: None,
        description: String::new(),
        cursor: chat_cursor,
    });
    let head = read_head(lines, first);
    Ok(Form {
        tabs: head.tabs,
        question: head.question,
        rows,
        head_whole: head.whole,
        ask_row: head.ask_row,
        layout: Layout::Preview {
            column,
            notes,
            notes_field: lines[footer].contains("ctrl+g"),
        },
    })
}

impl Form {
    /// The row the cursor is on (exactly one).
    pub fn cursor(&self) -> Option<usize> {
        let mut at = self.rows.iter().enumerate().filter(|(_, r)| r.cursor);
        let (i, _) = at.next()?;
        at.next().is_none().then_some(i)
    }

    /// Which of `questions` the form shows, checked whole against them: the tabs (one per
    /// question, by header), the active question's full text, its options in order with
    /// their descriptions, then "Type something" (or what was typed there) and the rest.
    pub fn shows(&self, questions: &[Question]) -> Result<usize, String> {
        self.check(questions).map_err(|(_, why)| why)
    }

    /// [`Form::shows`], saying why not as a code as well as in words. A form whose head was
    /// not read up to its top that fails on its tabs or its question is
    /// [`Detail::Clipped`] (what was read is the tail of a question, not another one), and so
    /// is one showing only the first of the question's options.
    pub fn check(&self, questions: &[Question]) -> Result<usize, (Detail, String)> {
        let head = |d: Detail| {
            if self.head_whole { d } else { Detail::Clipped }
        };
        if let Some(row) = &self.ask_row {
            if self.marks(questions).is_none() {
                return Err((
                    Detail::Tabs,
                    format!("the form's tabs ({row}) are not this question's"),
                ));
            }
        } else if !self.tabs.is_empty() {
            let headers: Vec<&str> = self.tabs.iter().map(|(h, _)| h.as_str()).collect();
            let want: Vec<&str> = questions.iter().map(|q| q.header.trim()).collect();
            if headers.len() != want.len()
                || headers
                    .iter()
                    .zip(&want)
                    .any(|(h, w)| !w.is_empty() && h != w)
            {
                return Err((
                    head(Detail::Tabs),
                    format!(
                        "the form's tabs ({}) are not this question's",
                        headers.join(", ")
                    ),
                ));
            }
        } else if questions.len() != 1 {
            return Err((
                head(Detail::Tabs),
                "the form has no tabs, the question has several parts".into(),
            ));
        }
        let Some(active) = questions
            .iter()
            .position(|q| squash(&q.question) == self.question)
        else {
            return Err((
                head(Detail::Question),
                "the form asks another question".into(),
            ));
        };
        let q = &questions[active];
        if let Layout::Preview { .. } = self.layout {
            return self.check_preview(q).map(|()| active);
        }
        // Claude Code draws such a question in the preview layout, never plainly: a plain form
        // is one fleet cannot read for sure here (no capture shows it), not another question's.
        if q.preview_layout() {
            return Err((
                Detail::LayoutUnsupported,
                "the question's options have previews; the form draws them in no layout fleet reads"
                    .into(),
            ));
        }
        let k = q.options.len();
        // The rows the question takes: its options, "Type something", then, under an `Ask`
        // row (Claude Code 2.1.339), multi-select's "Submit" / "Next" and nothing more; before,
        // at least "Chat about this" (multi-select: "Submit" / "Next" first).
        let need = match self.ask_row {
            Some(_) => k + 1 + usize::from(q.multi_select),
            None => k + 2,
        };
        if self.ask_row.is_some() && self.rows.len() > need {
            return Err((Detail::Options, "the form has other answers".into()));
        }
        if self.rows.len() < need {
            // The question's first options and nothing after them: a list drawn a window at
            // a time, the rest out of it.
            let numbered: Vec<&FormRow> = self.rows.iter().filter(|r| r.n.is_some()).collect();
            let cut = numbered.len() <= k
                && numbered
                    .iter()
                    .zip(&q.options)
                    .all(|(r, o)| squash(&r.label) == squash(&o.label));
            // A head not read up to its top may be a 2.1.339 form's, which has fewer rows.
            return Err(if cut {
                (
                    Detail::Clipped,
                    "the form shows only some of its answers".into(),
                )
            } else {
                (head(Detail::Options), "the form has other answers".into())
            });
        }
        for (row, opt) in self.rows.iter().zip(&q.options) {
            if row.n.is_none()
                || squash(&row.label) != squash(&opt.label)
                || (!opt.description.trim().is_empty()
                    && squash(&row.description) != squash(&opt.description))
            {
                return Err((
                    Detail::Options,
                    format!("the form's answer \"{}\" is not this question's", row.label),
                ));
            }
            if q.multi_select != row.checked.is_some() {
                return Err((
                    Detail::Options,
                    "the form's kind (single / multi-select) is not this question's".into(),
                ));
            }
        }
        if self.rows[k].n != Some(k + 1) {
            return Err((Detail::Options, "the form has other answers".into()));
        }
        if q.multi_select && self.rows[k + 1].n.is_some() {
            return Err((
                Detail::Options,
                "the multi-select form has no Submit / Next row".into(),
            ));
        }
        Ok(active)
    }

    /// Nothing done to it yet: every tab unanswered, no box ticked, nothing typed, the cursor
    /// on the first answer. An `Ask` row's tabs are read against all the questions: see
    /// [`Form::tabs_marked`].
    pub fn untouched(&self, q: &Question) -> bool {
        self.fresh(q).is_ok()
    }

    /// Which tabs are marked answered, read against `questions`' headers: an `Ask` row's by
    /// [`ask_marks`] (`None` when the row is not these headers'), a tab bar's as read.
    pub fn marks(&self, questions: &[Question]) -> Option<Vec<bool>> {
        match &self.ask_row {
            Some(row) => {
                let headers: Vec<&str> = questions.iter().map(|q| q.header.trim()).collect();
                ask_marks(row, &headers)
            }
            None => Some(self.tabs.iter().map(|(_, marked)| *marked).collect()),
        }
    }

    /// A tab is marked answered (or has a box ticked), read against `questions`.
    pub fn tabs_marked(&self, questions: &[Question]) -> bool {
        self.marks(questions).is_some_and(|m| m.contains(&true))
    }

    /// The preview layout's part of [`Form::check`] for the active question `q`: a question
    /// Claude Code draws so (single-select, a preview on an option), its options exactly the
    /// rows, in order, by label (wrapped lines joined, compared squashed). Descriptions are not
    /// drawn, and the box is not compared: it renders the preview as Markdown and may be cut.
    /// So two questions with the same headers, text and labels but other descriptions or
    /// previews read as the same here — knowingly weaker than the plain layout's check.
    fn check_preview(&self, q: &Question) -> Result<(), (Detail, String)> {
        if !q.preview_layout() {
            return Err((
                Detail::Options,
                "the form draws previews beside its answers; this question is not drawn so".into(),
            ));
        }
        let numbered: Vec<&FormRow> = self.rows.iter().filter(|r| r.n.is_some()).collect();
        let k = q.options.len();
        let same = numbered
            .iter()
            .zip(&q.options)
            .all(|(r, o)| squash(&r.label) == squash(&o.label));
        match (numbered.len(), same) {
            (n, true) if n == k => Ok(()),
            (n, true) if n < k => Err((
                Detail::Clipped,
                "the form shows only some of its answers".into(),
            )),
            _ => Err((Detail::Options, "the form has other answers".into())),
        }
    }

    /// [`Form::untouched`], or what was done to it: [`Detail::Touched`] (a tab answered, a box
    /// ticked, text typed; in the preview layout, notes typed or their field open), else
    /// [`Detail::CursorMoved`] (the cursor off the first answer — in the preview layout on
    /// another option or on "Chat about this").
    pub fn fresh(&self, q: &Question) -> Result<(), Detail> {
        if let Layout::Preview {
            notes, notes_field, ..
        } = &self.layout
        {
            if *notes != Notes::Untouched
                || *notes_field
                || self.tabs.iter().any(|(_, touched)| *touched)
            {
                return Err(Detail::Touched);
            }
            return match self.cursor() {
                Some(0) => Ok(()),
                _ => Err(Detail::CursorMoved),
            };
        }
        let k = q.options.len();
        let typed = !self.rows.get(k).is_some_and(FormRow::untyped);
        // An `Ask` row's marks need the headers: [`Form::ready`] reads them.
        let marked = self.ask_row.is_none() && self.tabs.iter().any(|(_, touched)| *touched);
        if typed || marked || self.rows.iter().any(|r| r.checked == Some(true)) {
            return Err(Detail::Touched);
        }
        if self.cursor() != Some(0) {
            return Err(Detail::CursorMoved);
        }
        Ok(())
    }

    /// Can `questions` be answered on this form as it stands? It shows them whole
    /// ([`Form::check`]) with its head read up to its top — so no part of it is off the
    /// captured screen — on the first question, untouched. Else why not, as a code and in words.
    pub fn ready(&self, questions: &[Question]) -> Result<(), (Detail, String)> {
        let active = self.check(questions)?;
        if !self.head_whole {
            return Err((
                Detail::Clipped,
                "the form's top is off the captured screen".into(),
            ));
        }
        const TOUCHED: &str = "the form has been touched (moved, ticked, typed or answered)";
        if self.tabs_marked(questions) {
            return Err((Detail::Touched, TOUCHED.into()));
        }
        self.fresh(&questions[active])
            .map_err(|d| (d, TOUCHED.into()))?;
        if active != 0 {
            return Err((Detail::CursorMoved, TOUCHED.into()));
        }
        Ok(())
    }

    /// The ticked rows of a multi-select (indexes into `rows`).
    pub fn ticked(&self) -> Vec<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.checked == Some(true))
            .map(|(i, _)| i)
            .collect()
    }
}

/// Is the screen showing this `AskUserQuestion` prompt, untouched, as its live form?
pub fn screen_shows_question(screen: &str, questions: &[Question]) -> bool {
    parse_form(screen).is_some_and(|f| f.ready(questions).is_ok())
}

/// The review screen after the last question: the tabs, each question with the answer it
/// got (as shown: Claude Code joins a multi-select's picks and typed text with `", "`), and
/// whether "Submit answers" is focused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub tabs: Vec<(String, bool)>,
    /// (the question, its answer) — or, with [`Review::by_header`], (the question's header,
    /// its answer).
    pub items: Vec<(String, String)>,
    pub submit_focused: bool,
    /// Claude Code 2.1.339's review ([`parse_ask_review`]): each answer under its question's
    /// header, not its text.
    pub by_header: bool,
}

/// The review screen the screen ends in, if any.
///
/// ```text
/// ←  ☒ Color  ☒ Fruits  ✔ Submit  →
/// Review your answers
///  ● Pick a color
///    → Blue
///  ● Pick fruits
///    → Apple, kiwi  fruit
/// Ready to submit your answers?
/// ❯ 1. Submit answers
///   2. Cancel
/// ```
///
/// A question longer than 80 characters carries a `│ ` gutter (Claude Code 2.1.312, captures
/// N1, H2–H4): its item reads ` │ ● <question>`, its wrapped lines ` │   …`. [`content`] drops it
/// with the frame; the wrapped lines are joined to the item's question with one space, as an
/// answer's are. It never stands before a `→` answer line, "Submit answers" or "Cancel".
pub fn parse_review(screen: &str) -> Option<Review> {
    let (lines, visible_from) = screen_lines(screen);
    if let Some(r) = ask_form_footer(&lines, visible_from)
        .and_then(|footer| parse_ask_review(screen, &lines, visible_from, footer))
    {
        return Some(r);
    }
    let (last, _) = live_answers(&lines, visible_from)?;
    let submit = (0..=last)
        .rev()
        .take(4)
        .find(|&i| option_line(lines[i]).is_some_and(|(_, _, l)| l == "Submit answers"))?;
    let head = (0..submit)
        .rev()
        .take(MAX_FORM_HEAD_LINES * 4)
        .find(|&i| lines[i] == "Review your answers")?;
    let tabs = head
        .checked_sub(1)
        .and_then(|i| parse_tabs(lines[i]))
        .unwrap_or_default();
    let mut items: Vec<(String, String)> = Vec::new();
    // What a line that is neither an item nor an answer continues: the item's question (until
    // its answer), its answer, or nothing (after a blank line).
    #[derive(PartialEq)]
    enum Open {
        Nothing,
        Question,
        Answer,
    }
    let mut open = Open::Nothing;
    for c in &lines[head + 1..submit] {
        if c.is_empty() || c.starts_with("Ready to submit") {
            open = Open::Nothing;
            continue;
        }
        if let Some(q) = c.strip_prefix("● ") {
            items.push((q.to_string(), String::new()));
            open = Open::Question;
        } else if let Some(a) = c.strip_prefix("→ ") {
            let item = items.last_mut()?;
            item.1 = a.to_string();
            open = Open::Answer;
        } else if open != Open::Nothing {
            // A long question or answer wraps: the TUI breaks it at a space.
            let item = items.last_mut()?;
            let text = if open == Open::Question {
                &mut item.0
            } else {
                &mut item.1
            };
            text.push(' ');
            text.push_str(c);
        } else {
            return None;
        }
    }
    Some(Review {
        tabs,
        items,
        submit_focused: option_line(lines[submit]).is_some_and(|(cur, _, _)| cur),
        by_header: false,
    })
}

/// Claude Code 2.1.339's review screen, over its [`hint_footer`] `footer`: the `Ask` row, every
/// tab answered, then each answer under its question's header, the answers in one column two
/// cells right of the longest header's colon; an answer too long for the pane wraps onto lines
/// starting at that column (joined with one space). Then "Submit answers" and "Cancel".
///
/// ```text
///   Ask  Path ✔   Bring ✔   Submit
///
///   Path:   the hill path, then back by the lake if the weather holds and nobody
///           is too tired by then
///   Bring:  Umbrella, "a map, \"folded\""
///
///   ❯ 1. Submit answers
///     2. Cancel
///
///   ↑/↓ to navigate · ←/→ to switch · Enter to select · Esc to cancel
/// ```
///
/// The items are read against the `Ask` row's headers, in order, at the drawn indentation
/// ([`literal_lines`]): an answer is what follows its header's colon and padding, as it is.
/// "Submit answers" and "Cancel" must be on the visible screen, and the form's top rule drawn
/// from the left edge (a wrapped answer that reads like a rule is indented).
fn parse_ask_review(
    screen: &str,
    lines: &[&str],
    visible_from: usize,
    footer: usize,
) -> Option<Review> {
    let filled = |below: usize| (0..below).rev().find(|&i| !lines[i].is_empty());
    let cancel = filled(footer)?;
    if option_line(lines[cancel]).map(|(_, n, l)| (n, l)) != Some((2, "Cancel")) {
        return None;
    }
    let submit = filled(cancel)?;
    let (focused, n, label) = option_line(lines[submit])?;
    if (n, label) != (1, "Submit answers") || submit < visible_from {
        return None;
    }
    let drawn = literal_lines(screen);
    let rule = (submit.saturating_sub(MAX_FORM_HEAD_LINES * 4)..submit)
        .rev()
        .find(|&i| drawn[i].starts_with('─') && is_solid_rule(lines[i]))?;
    let AskRow { tabs, end, .. } = ask_row_at(lines, rule + 1, submit)?;
    let indent = |l: &str| l.len() - l.trim_start_matches(' ').len();
    let left = indent(drawn[rule + 1]);
    let widest = tabs.iter().map(|(h, _)| h.width()).max()?;
    let column = " ".repeat(left + widest + 3);
    let mut headers = tabs.iter().map(|(h, _)| h);
    let mut items: Vec<(String, String)> = Vec::new();
    for l in &drawn[end..submit] {
        if l.trim().is_empty() {
            continue;
        }
        if let Some(rest) = l.strip_prefix(column.as_str()) {
            // A wrapped answer's next line.
            let item = items.last_mut()?;
            item.1.push(' ');
            item.1.push_str(rest);
            continue;
        }
        if indent(l) != left {
            return None;
        }
        let header = headers.next()?;
        let answer = l[left..]
            .strip_prefix(header.as_str())?
            .strip_prefix(':')?
            .strip_prefix(" ".repeat(widest - header.width() + 2).as_str())?;
        items.push((header.clone(), answer.to_string()));
    }
    Some(Review {
        tabs,
        items,
        submit_focused: focused,
        by_header: true,
    })
}

/// The review screen after the last question, its "Submit answers" focused.
pub fn review_submit_focused(screen: &str) -> bool {
    parse_review(screen).is_some_and(|r| r.submit_focused)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::questions::normalize_questions;
    use serde_json::json;

    fn prompt(screen: &str, h: Harness) -> ScreenPrompt {
        match permission_prompt(screen, h) {
            PromptRead::Prompt(p) => p,
            other => panic!("no prompt: {other:?}"),
        }
    }

    // The layout of Claude Code 2.1's permission prompt (wording synthetic).
    const CLAUDE_BASH: &str = "\
❯ Clean the build output
⏺ Removing the build output
  ⎿  $ rm -rf build

────────────────────────────────────────────────────────────────────────────────
 Bash command

 Remove the build output
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 rm -rf build
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and always allow access to
      /w/app from this project
   3. No

 Esc to cancel · Tab to amend
";

    const CODEX_EXEC: &str = "\
› Run the shell command: touch probe.txt

• Running touch probe.txt


  Would you like to run the following command?

  Environment: local

  Reason: May I create probe.txt? The workspace is read-only.

  $ touch probe.txt


› 1. Yes, proceed (y)
  2. Yes, and don't ask again for commands that start with `touch probe-
     file.txt` (p)
  3. No, and tell Codex what to do differently (esc)

  Press enter to confirm or esc to cancel
";

    #[test]
    fn claude_permission_prompt_is_read_with_its_choices_and_keys() {
        let p = prompt(CLAUDE_BASH, Harness::Claude);
        assert_eq!(p.title, "Do you want to proceed?");
        assert_eq!(p.selected, 1);
        assert_eq!(
            p.choices
                .iter()
                .map(|c| (c.label.as_str(), c.key.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("Yes", Some("1")),
                (
                    "Yes, and always allow access to /w/app from this project",
                    Some("2")
                ),
                ("No", Some("3"))
            ]
        );
        assert_eq!(
            p.detail,
            ["Bash command", "Remove the build output", "rm -rf build"]
        );
        assert!(p.id.starts_with("p2."));
        let other = prompt(
            &CLAUDE_BASH.replace("rm -rf build", "rm -rf dist"),
            Harness::Claude,
        );
        assert_ne!(p.id, other.id);
        assert!(!is_question_form(CLAUDE_BASH));
    }

    // The layout of Claude Code 2.1.306's confirmation after `/effort high` while the prompt
    // cache is warm (captured from a live session; the conversation above it synthetic).
    const CLAUDE_EFFORT_DIALOG: &str = "\
❯ Do you want to check the build?
⏺ ok

✻ Worked for 1s · done 11:06 PM
▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔
   Change effort level?
   Your next response will be slower and use more tokens

   This conversation is cached for the current effort level. Switching to high
   means the full history gets re-read on your next message.

   ❯ 1. Yes, switch to high
     2. No, go back

";

    #[test]
    fn claude_confirmation_dialog_is_read_with_its_choices_and_keys() {
        let p = prompt(CLAUDE_EFFORT_DIALOG, Harness::Claude);
        assert_eq!(p.title, "Change effort level?");
        assert_eq!(p.selected, 1);
        assert_eq!(
            p.choices
                .iter()
                .map(|c| (c.label.as_str(), c.key.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("Yes, switch to high", Some("1")),
                ("No, go back", Some("2"))
            ]
        );
        assert_eq!(
            p.detail,
            [
                "Your next response will be slower and use more tokens",
                "This conversation is cached for the current effort level. Switching to high",
                "means the full history gets re-read on your next message."
            ]
        );
        // `/model`'s, the same dialog with other words, is another prompt.
        let model = prompt(
            &CLAUDE_EFFORT_DIALOG
                .replace("Change effort level?", "Switch model?")
                .replace(
                    "effort level. Switching to high",
                    "model. Switching to Opus 5.5",
                )
                .replace("switch to high", "switch to Opus 5.5"),
            Harness::Claude,
        );
        assert_eq!(model.title, "Switch model?");
        assert_ne!(model.id, p.id);
        // The dialog quoted in the conversation, the input box under it, is not live.
        let quoted = format!(
            "{CLAUDE_EFFORT_DIALOG}────────────────────────────────────────\n❯ \n────────────────────────────────────────\n"
        );
        assert_eq!(
            permission_prompt(&quoted, Harness::Claude),
            PromptRead::None
        );
        // Claude Code 2.1.308 draws the hint above the box over the top's right end: the same
        // prompt. A top broken any other way is no top.
        let rule = "▔".repeat(64);
        let short = "▔".repeat(40);
        let hinted = CLAUDE_EFFORT_DIALOG.replace(&rule, &format!("{short} ◐ medium · /effort ▔"));
        assert_ne!(hinted, CLAUDE_EFFORT_DIALOG);
        assert_eq!(prompt(&hinted, Harness::Claude).id, p.id);
        for broken in [
            format!("{short} ◐ medium · /effort"),
            format!("{short}◐ medium · /effort ▔"),
            format!("{short} ◐ med ▔ ium ▔"),
            format!("{short}  ▔"),
            format!("▔▔▔ ◐ medium · /effort {short}"),
        ] {
            assert!(!is_dialog_top(&broken), "{broken}");
        }
        assert!(is_dialog_top(&rule) && is_dialog_top(&format!("{rule} hint ▔")));
        // Without its top, it is not told whole.
        let topless = CLAUDE_EFFORT_DIALOG.replace('▔', "");
        assert!(matches!(
            permission_prompt(&topless, Harness::Claude),
            PromptRead::Incomplete(Detail::Clipped, _)
        ));
    }

    #[test]
    fn a_command_taller_than_the_window_still_identifies_the_prompt() {
        let tall = |cmd: &str| {
            let body: String = (0..80).map(|i| format!(" {cmd} part {i}\n")).collect();
            CLAUDE_BASH.replace(" rm -rf build\n╌", &format!("{body}╌"))
        };
        let a = prompt(&tall("echo a"), Harness::Claude);
        let b = prompt(&tall("echo b"), Harness::Claude);
        assert_eq!(a.detail.len(), 82);
        assert_ne!(a.id, b.id, "different commands, different prompts");
        // Only the visible window (frame scrolled off): refused, not fingerprinted blind.
        let full = tall("echo a");
        let window: Vec<&str> = full.lines().rev().take(45).collect();
        let window: String = window.into_iter().rev().map(|l| format!("{l}\n")).collect();
        assert!(matches!(
            permission_prompt(&window, Harness::Claude),
            PromptRead::Incomplete(..)
        ));
    }

    // Codex draws no frame: its title, command and reason share one indent. A command line that
    // reads like a title ("Allow …") once became the title, and everything above it — the real
    // title, the reason, the head of the command — left the id: `rm -rf` and `echo` collided.
    #[test]
    fn a_codex_command_line_that_reads_like_a_title_never_hides_the_lines_above_it() {
        let with = |first: &str| {
            CODEX_EXEC.replace(
                "  $ touch probe.txt\n",
                &format!("  $ bash -lc '{first}\n  Allow listing\n  ls'\n"),
            )
        };
        let reads = [
            permission_prompt(&with("rm -rf /w/app"), Harness::Codex),
            permission_prompt(&with("echo hi"), Harness::Codex),
        ];
        // Two title-like lines in one prompt: which is the title cannot be told. Refused.
        for r in &reads {
            assert!(matches!(r, PromptRead::Incomplete(..)), "{r:?}");
        }
        // The id covers the whole prompt, from the conversation above it down to the answers:
        // two commands that differ only above a line ending in "?" are two prompts.
        let ask = |first: &str| {
            CODEX_EXEC.replace(
                "  $ touch probe.txt\n",
                &format!("  $ bash -lc '{first}\n  echo really?\n  ls'\n"),
            )
        };
        let a = prompt(&ask("rm -rf /w/app"), Harness::Codex);
        let b = prompt(&ask("echo hi"), Harness::Codex);
        assert_eq!(a.title, "Would you like to run the following command?");
        assert_ne!(a.id, b.id);
        assert!(a.detail.iter().any(|d| d.contains("rm -rf /w/app")));
    }

    // The recorded Codex screens, at 40, 60 and full width: one title each, read whole.
    #[test]
    fn recorded_codex_approval_screens_are_read_whole() {
        for screen in [
            include_str!("../../../../testdata/codex/exec-approval-pane.txt"),
            include_str!("../../../../testdata/codex/exec-approval-pane-60.txt"),
            include_str!("../../../../testdata/codex/exec-approval-pane-40.txt"),
        ] {
            let p = prompt(screen, Harness::Codex);
            assert!(p.title.starts_with("Would you like to run the"), "{p:?}");
            assert!(
                p.detail
                    .iter()
                    .any(|d| d.contains("touch approval-probe.txt")),
                "{p:?}"
            );
            assert_eq!(p.choices.len(), 3);
        }
    }

    #[test]
    fn codex_approval_prompt_with_a_wrapped_label_and_shortcuts() {
        let p = prompt(CODEX_EXEC, Harness::Codex);
        assert_eq!(p.title, "Would you like to run the following command?");
        assert_eq!(
            p.choices[1].label,
            "Yes, and don't ask again for commands that start with `touch probe- file.txt` (p)"
        );
        assert_eq!(
            p.choices
                .iter()
                .map(|c| c.key.as_deref())
                .collect::<Vec<_>>(),
            [Some("y"), Some("p"), Some("Escape")]
        );
        assert_eq!(p.selected, 1);
        assert_eq!(
            p.detail,
            [
                "Environment: local",
                "Reason: May I create probe.txt? The workspace is read-only.",
                "$ touch probe.txt"
            ]
        );
    }

    #[test]
    fn a_moved_cursor_is_reported() {
        let moved = CLAUDE_BASH
            .replace(" ❯ 1. Yes", "   1. Yes")
            .replace("   2. Yes, and", " ❯ 2. Yes, and");
        assert_eq!(prompt(&moved, Harness::Claude).selected, 2);
    }

    #[test]
    fn a_prompt_quoted_in_the_conversation_does_not_count() {
        let quoted = "\
● Claude Code will then ask:

   Do you want to proceed?
   ❯ 1. Yes
     2. No

● Want me to go ahead?

────────────────────────────────────────
❯ \n────────────────────────────────────────
  ? for shortcuts
";
        assert_eq!(permission_prompt(quoted, Harness::Claude), PromptRead::None);
        let codex_quoted = "• Codex asks \"Would you like to run the following command?\" first.\n\
                            › 1. Yes, proceed (y)\n  2. No (esc)\n\n› Ask Codex to do anything\n\n  gpt-6 medium · 0% used\n";
        assert_eq!(
            permission_prompt(codex_quoted, Harness::Codex),
            PromptRead::None
        );
        let scrolled = format!("{CLAUDE_BASH}\nline\nline\nline\nline\nline\n");
        assert_eq!(
            permission_prompt(&scrolled, Harness::Claude),
            PromptRead::None
        );
        assert_eq!(permission_prompt("", Harness::Claude), PromptRead::None);
        assert_eq!(
            permission_prompt("Steps:\n❯ 1. build\n  2. test\n", Harness::Claude),
            PromptRead::None
        );
        // Codex: a live list under no title is an approval only with the approval's answer shape
        // (a shortcut, its footer); then it is not told whole, so not "no prompt" either (a
        // rename typed into it would be its answer).
        assert_eq!(
            permission_prompt("Steps:\n❯ 1. build\n  2. test\n", Harness::Codex),
            PromptRead::None
        );
        for shaped in [
            "Steps:\n❯ 1. build (y)\n  2. test (esc)\n",
            "Steps:\n❯ 1. build\n  2. test\n\n  Press enter to confirm or esc to cancel\n",
        ] {
            let r = permission_prompt(shaped, Harness::Codex);
            assert!(matches!(r, PromptRead::Incomplete(..)), "{r:?}");
        }
    }

    fn two() -> Vec<Question> {
        normalize_questions(&json!({ "questions": [
            { "question": "Pick a color", "header": "Color",
              "options": [{ "label": "Red", "description": "The color red" }, { "label": "Blue", "description": "The color blue" }] },
            { "question": "Pick fruits", "header": "Fruits", "multiSelect": true,
              "options": [{ "label": "Apple", "description": "An apple" }, { "label": "Pear", "description": "A pear" }, { "label": "Plum", "description": "A plum" }] }
        ] }))
        .unwrap()
    }

    const RULE: &str = "────────────────────────────────────────────────────────────";

    // Claude Code 2.1's form, as captured (wording synthetic).
    fn color_form() -> String {
        format!(
            "❯ Ask me about colors and fruits\n{RULE}\n←  ☐ Color  ☐ Fruits  ✔ Submit  →\n\nPick a color\n\n\
             ❯ 1. Red\n     The color red\n  2. Blue\n     The color blue\n  3. Type something.\n\
             {RULE}\n  4. Chat about this\n\nEnter to select · Tab/Arrow keys to navigate · Esc to cancel\n"
        )
    }

    fn fruits_form() -> String {
        format!(
            "{RULE}\n←  ☐ Color  ☐ Fruits  ✔ Submit  →\n\nPick fruits\n\n\
             ❯ 1. [ ] Apple\n         An apple\n  2. [ ] Pear\n         A pear\n  3. [ ] Plum\n         A plum\n\
             \x20 4. [ ] Type something\n     Submit\n{RULE}\n  5. Chat about this\n\n\
             Enter to select · Tab/Arrow keys to navigate · Esc to cancel\n"
        )
    }

    #[test]
    fn the_live_form_is_parsed_whole() {
        let f = parse_form(&color_form()).unwrap();
        assert_eq!(
            f.tabs,
            [("Color".to_string(), false), ("Fruits".to_string(), false)]
        );
        assert_eq!(f.question, "Pick a color");
        assert_eq!(
            f.rows
                .iter()
                .map(|r| (r.n, r.label.as_str(), r.description.as_str()))
                .collect::<Vec<_>>(),
            [
                (Some(1), "Red", "The color red"),
                (Some(2), "Blue", "The color blue"),
                (Some(3), "Type something.", ""),
                (Some(4), "Chat about this", "")
            ]
        );
        assert_eq!(f.cursor(), Some(0));
        let q = two();
        assert_eq!(f.shows(&q), Ok(0));
        assert!(f.untouched(&q[0]));
        assert!(screen_shows_question(&color_form(), &q));

        let m = parse_form(&fruits_form()).unwrap();
        assert_eq!(m.shows(&q), Ok(1));
        assert_eq!(m.rows[4].label, "Submit");
        assert_eq!(m.rows[0].checked, Some(false));
        assert!(m.untouched(&q[1]));
        // The first question's form is the one asked about.
        assert!(!screen_shows_question(&fruits_form(), &q));
    }

    #[test]
    fn a_touched_form_is_not_untouched() {
        let q = two();
        // A box ticked, the cursor back on 1.
        let ticked = fruits_form().replace("[ ] Pear", "[✔] Pear");
        let f = parse_form(&ticked).unwrap();
        assert!(!f.untouched(&q[1]));
        assert_eq!(f.ticked(), [1]);
        // Another tab answered (☒), this one pristine.
        let answered = color_form().replace("☐ Fruits", "☒ Fruits");
        assert!(!parse_form(&answered).unwrap().untouched(&q[0]));
        // Something typed.
        let typed = fruits_form().replace("[ ] Type something", "[✔] kiwi");
        assert!(!parse_form(&typed).unwrap().untouched(&q[1]));
        // The cursor moved.
        let moved = color_form()
            .replace("❯ 1. Red", "  1. Red")
            .replace("  2. Blue", "❯ 2. Blue");
        let f = parse_form(&moved).unwrap();
        assert_eq!(f.cursor(), Some(1));
        assert!(!f.untouched(&q[0]));
    }

    #[test]
    fn a_quoted_question_above_another_live_form_does_not_count() {
        let q = two();
        let other = normalize_questions(&json!({ "questions": [
            { "question": "Pick a color for the logo", "header": "Logo",
              "options": [{ "label": "Red", "description": "The color red" }, { "label": "Blue", "description": "The color blue" }] }
        ] }))
        .unwrap();
        // The question we want, quoted in the conversation; the live form asks another.
        let screen = format!(
            "● Earlier I asked: Pick a color\n❯ 1. Red\n  2. Blue\n\n{}",
            color_form()
                .replace("☐ Color  ☐ Fruits", "☐ Logo")
                .replace("Pick a color\n", "Pick a color for the logo\n")
        );
        assert!(!screen_shows_question(&screen, &q));
        assert!(screen_shows_question(&screen, &other));
        // Two questions sharing a prefix: only the active one's full text matches.
        let shared = normalize_questions(&json!({ "questions": [
            { "question": "Pick a color", "header": "Color",
              "options": [{ "label": "Red", "description": "The color red" }, { "label": "Blue", "description": "The color blue" }] },
            { "question": "Pick a color for the border", "header": "Border",
              "options": [{ "label": "Red", "description": "The color red" }, { "label": "Blue", "description": "The color blue" }] }
        ] }))
        .unwrap();
        let border = color_form()
            .replace("☐ Fruits", "☐ Border")
            .replace("Pick a color\n", "Pick a color for the border\n");
        let f = parse_form(&border).unwrap();
        assert_eq!(f.shows(&shared), Ok(1));
        assert!(!screen_shows_question(&border, &shared));
    }

    #[test]
    fn the_review_screen_needs_submit_focused() {
        assert!(review_submit_focused(
            "Review your answers\n\n● Pick a color\n  → Red\n\nReady to submit your answers?\n\n❯ 1. Submit answers\n  2. Cancel\n"
        ));
        assert!(!review_submit_focused(
            "Ready to submit your answers?\n\n  1. Submit answers\n❯ 2. Cancel\n"
        ));
        assert!(!review_submit_focused(
            "❯ 1. Submit answers\n\n❯ \n? for shortcuts\n"
        ));
    }

    #[test]
    fn duplicate_shortcuts_fall_back_to_the_cursor() {
        let dup = CODEX_EXEC.replace("(p)", "(y)");
        let p = prompt(&dup, Harness::Codex);
        assert_eq!(
            p.choices
                .iter()
                .map(|c| c.key.as_deref())
                .collect::<Vec<_>>(),
            [None, None, Some("Escape")]
        );
    }

    #[test]
    fn a_rule_inside_the_command_makes_the_frame_ambiguous() {
        let inside = CLAUDE_BASH.replace(
            " rm -rf build\n",
            " echo start\n────────────────────────────────────────\n echo end\n",
        );
        assert!(matches!(
            permission_prompt(&inside, Harness::Claude),
            PromptRead::Incomplete(..)
        ));
    }

    // Two heredocs that differ only in indentation: one deletes the file, one does not.
    #[test]
    fn command_indentation_is_part_of_the_prompts_identity() {
        let with = |body: &str| {
            CLAUDE_BASH.replace(
                " rm -rf build\n╌",
                &format!(" python3 - <<'EOF'\n if False:\n{body}\n EOF\n╌"),
            )
        };
        let guarded = prompt(&with("     os.remove('data.db')"), Harness::Claude);
        let deletes = prompt(&with(" os.remove('data.db')"), Harness::Claude);
        assert_ne!(guarded.id, deletes.id);
        // The same prompt read twice is the same prompt.
        let again = prompt(&with("     os.remove('data.db')"), Harness::Claude);
        assert_eq!(guarded.id, again.id);
    }

    // A command drawing a solid rule, then a dashed one: indented, as everything inside the
    // frame is, they are the command's own lines — the frame is still the one at column 0,
    // and what comes before them is part of the prompt's identity.
    #[test]
    fn rules_inside_the_command_never_hide_the_lines_above_them() {
        let with = |first: &str| {
            CLAUDE_BASH.replace(
                " rm -rf build\n",
                &format!(
                    " {first}\n ────────────────────────────────────────\n ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌\n echo end\n"
                ),
            )
        };
        let a = prompt(&with("rm -rf /w/app"), Harness::Claude);
        let b = prompt(&with("echo start"), Harness::Claude);
        assert_ne!(a.id, b.id);
        assert!(a.detail.contains(&"rm -rf /w/app".to_string()));
        assert!(a.detail.contains(&"Bash command".to_string()));
        // The same lines drawn from column 0 are not the frame's shape (a solid rule right
        // above a dashed pair, no header between): refused, not guessed.
        let flush = CLAUDE_BASH.replace(
            " rm -rf build\n",
            " rm -rf /w/app\n────────────────────────────────────────\n╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌\n echo end\n",
        );
        assert!(matches!(
            permission_prompt(&flush, Harness::Claude),
            PromptRead::Incomplete(..)
        ));
    }

    // The frame's rules are as wide as the pane: hashed, they made one prompt two ids at two
    // widths, and a resize between `--list` and `--choice --prompt` refused the answer.
    #[test]
    fn the_frame_width_is_not_part_of_the_prompts_identity() {
        let at = |cols: usize| -> String {
            CLAUDE_BASH
                .lines()
                .map(|l| match l.chars().next() {
                    Some(c @ ('─' | '╌')) if is_rule(l) => c.to_string().repeat(cols),
                    _ => l.to_string(),
                })
                .map(|l| l + "\n")
                .collect()
        };
        let narrow = prompt(&at(60), Harness::Claude);
        assert_eq!(narrow.id, prompt(&at(120), Harness::Claude).id);
        assert_eq!(narrow.id, prompt(CLAUDE_BASH, Harness::Claude).id);
        // A rule-like line of the command (padded) still counts.
        let ruled = CLAUDE_BASH.replace(" rm -rf build\n", " rm -rf build\n ────────────\n");
        assert_ne!(narrow.id, prompt(&ruled, Harness::Claude).id);
    }

    // A box character at one end only is the command's, and so is the indentation before it:
    // only a side frame (a box character at both ends) is dropped.
    #[test]
    fn a_lone_box_character_keeps_its_indentation_in_the_identity() {
        let with = |line: &str| CLAUDE_BASH.replace(" rm -rf build\n", &format!("{line}\n"));
        let deep = prompt(&with("     │ y"), Harness::Claude);
        let shallow = prompt(&with(" │ y"), Harness::Claude);
        assert_ne!(deep.id, shallow.id);
        assert_eq!(literal("│  a │"), "  a");
        assert_eq!(literal("   │ y"), "   │ y");
        // Boxed at both ends but indented: a line of the command, its indentation kept.
        assert_eq!(literal("  ╭────╮"), "  ╭────╮");
        let deep = prompt(&with("     │ y │"), Harness::Claude);
        let shallow = prompt(&with(" │ y │"), Harness::Claude);
        assert_ne!(deep.id, shallow.id);
    }

    // A command line boxed at both ends (`╭────╮`, `│x│`) once lost its indentation and read as
    // drawn from column 0: it forged the frame's top and the dashed pair, the real header and
    // the head of the command left the id, and `rm -rf` and `echo` got one id.
    #[test]
    fn a_boxed_command_line_never_reads_as_the_claude_frame() {
        let with = |first: &str| {
            CLAUDE_BASH.replace(
                " rm -rf build\n",
                &format!(
                    " {first}\n ╭────────────────╮\n Bash command\n ╭╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╮\n echo hi\n"
                ),
            )
        };
        let a = prompt(&with("rm -rf /w/app"), Harness::Claude);
        let b = prompt(&with("echo start"), Harness::Claude);
        assert_ne!(a.id, b.id);
        assert!(a.detail.contains(&"rm -rf /w/app".to_string()), "{a:?}");
        assert!(
            a.detail.contains(&"Remove the build output".to_string()),
            "{a:?}"
        );
    }

    // The same for Codex: a boxed command line once read as the last conversation item, and
    // the prompt's top moved under it.
    #[test]
    fn a_boxed_command_line_never_reads_as_the_codex_conversation() {
        let with = |first: &str, after: &str| {
            CODEX_EXEC.replace(
                "  $ touch probe.txt\n",
                &format!("  $ bash -lc '{first}\n  │x│\n  {after}\n  ls'\n"),
            )
        };
        for first in ["rm -rf /w/app", "echo hi"] {
            let r = permission_prompt(&with(first, "Allow listing"), Harness::Codex);
            assert!(matches!(r, PromptRead::Incomplete(..)), "{r:?}");
        }
        let a = prompt(&with("rm -rf /w/app", "echo really?"), Harness::Codex);
        let b = prompt(&with("echo hi", "echo really?"), Harness::Codex);
        assert_eq!(a.title, "Would you like to run the following command?");
        assert_ne!(a.id, b.id);
        assert!(
            a.detail.iter().any(|d| d.contains("rm -rf /w/app")),
            "{a:?}"
        );
    }

    // Codex: the last conversation item out of reach above a tall command. The prompt's top
    // cannot be found, so it cannot be told whole: refused, never read from mid-command.
    #[test]
    fn a_codex_prompt_whose_top_is_out_of_reach_is_incomplete() {
        let tall = |n: usize| {
            let body: String = (0..n).map(|i| format!("  echo part {i}\n")).collect();
            CODEX_EXEC.replace(
                "  $ touch probe.txt\n",
                &format!("  $ bash -lc '\n{body}  echo really?\n  ls'\n"),
            )
        };
        let r = permission_prompt(&tall(MAX_CODEX_PROMPT_LINES + 10), Harness::Codex);
        assert!(matches!(r, PromptRead::Incomplete(..)), "{r:?}");
        // Within reach, the same prompt is read whole.
        let p = prompt(&tall(10), Harness::Codex);
        assert_eq!(p.title, "Would you like to run the following command?");
    }

    /// [`CODEX_EXEC`] running a command that starts with `first` and has a line ending in "?".
    fn codex_asking(first: &str) -> String {
        CODEX_EXEC.replace(
            "  $ touch probe.txt\n",
            &format!("  $ bash -lc '{first}\n  echo really?\n  echo same\n  echo part 2\n  ls'\n"),
        )
    }

    // Codex, the capture holding no line at column 0 (a fresh or cleared pane, the prompt's head
    // clipped off): read from its first line, a command line ending in "?" became the title, and
    // two commands differing only in the clipped head got one id. Refused, like a top out of reach.
    #[test]
    fn a_codex_prompt_with_no_column_0_line_captured_is_incomplete() {
        let clipped = |first: &str| {
            let full = codex_asking(first);
            full[full.find("  echo really?").unwrap()..].to_string()
        };
        for first in ["rm -rf /w/app", "echo hi"] {
            let r = permission_prompt(&clipped(first), Harness::Codex);
            assert!(matches!(r, PromptRead::Incomplete(..)), "{r:?}");
        }
    }

    // The top in sight (a column-0 line above), but no line under it reads as a title. A command
    // line ending in "?" was once taken for one ("echo really?": the command's head and the real
    // title cut off); with no such line it was no prompt at all, so a rename was typed into it
    // and the post-answer check took it for gone. Either way: not told whole.
    #[test]
    fn a_codex_prompt_under_its_top_but_without_a_title_is_incomplete() {
        let untitled = |first: &str| {
            codex_asking(first).replace("  Would you like to run the following command?\n", "")
        };
        for first in ["rm -rf /w/app", "echo hi"] {
            let asks = untitled(first);
            assert!(asks.contains("\n• Running") && asks.contains("\n  echo really?\n"));
            let r = permission_prompt(&asks, Harness::Codex);
            assert!(matches!(r, PromptRead::Incomplete(..)), "{r:?}");
            let plain = asks.replace("echo really?", "echo really");
            let r = permission_prompt(&plain, Harness::Codex);
            assert!(matches!(r, PromptRead::Incomplete(..)), "{r:?}");
        }
    }

    // The reach, exactly: the last conversation item 60 lines above the first answer is in it,
    // 61 lines above is not.
    #[test]
    fn a_codex_prompt_is_read_from_at_most_60_lines_above_its_answers() {
        assert_eq!(MAX_CODEX_PROMPT_LINES, 60, "the docs say 60");
        let tall = |n: usize| {
            let body: String = (0..n).map(|i| format!("  echo part {i}\n")).collect();
            CODEX_EXEC.replace(
                "  $ touch probe.txt\n",
                &format!("  $ bash -lc '\n{body}  ls'\n"),
            )
        };
        let up = |screen: &str| {
            let lines: Vec<&str> = screen.lines().collect();
            let item = lines.iter().position(|l| l.starts_with("• ")).unwrap();
            let first = lines.iter().position(|l| l.starts_with("› 1. ")).unwrap();
            first - item
        };
        let n = (0..100).find(|&n| up(&tall(n)) == 60).unwrap();
        let p = prompt(&tall(n), Harness::Codex);
        assert_eq!(p.title, "Would you like to run the following command?");
        assert!(p.detail.iter().any(|d| d == "echo part 0"), "{p:?}");
        assert_eq!(up(&tall(n + 1)), 61);
        let r = permission_prompt(&tall(n + 1), Harness::Codex);
        assert!(matches!(r, PromptRead::Incomplete(..)), "{r:?}");
    }

    // With the last conversation item captured, even as the first line, the prompt is read whole.
    #[test]
    fn a_codex_prompt_under_a_column_0_line_is_read_whole() {
        let full = codex_asking("rm -rf /w/app");
        let from_item = &full[full.find("• Running").unwrap()..];
        let p = prompt(from_item, Harness::Codex);
        assert_eq!(p.title, "Would you like to run the following command?");
        assert!(
            p.detail.iter().any(|d| d.contains("rm -rf /w/app")),
            "{p:?}"
        );
        assert_eq!(p.id, prompt(&full, Harness::Codex).id);
        assert_ne!(p.id, prompt(&codex_asking("echo hi"), Harness::Codex).id);
    }

    /// `screen` without the approval's answer shape: no shortcut in an answer, no footer.
    fn unshaped(screen: &str) -> String {
        let s = [" (y)", " (p)", " (esc)"]
            .iter()
            .fold(screen.to_string(), |s, k| s.replace(k, ""));
        s.replace("  Press enter to confirm or esc to cancel\n", "")
            .replace("  Press enter to confirm or esc to\n  cancel\n", "")
    }

    // The title in sight, but no line at column 0 captured above it (a fresh or cleared pane):
    // what stood above the title is unknown, so the prompt is not told whole — read from its
    // first line, it would be. With or without the answer shape: the title makes it an approval.
    #[test]
    fn a_codex_title_in_sight_with_no_column_0_line_captured_is_incomplete() {
        let full = codex_asking("rm -rf /w/app");
        let from_title = &full[full.find("  Would you like").unwrap()..];
        for screen in [from_title.to_string(), unshaped(from_title)] {
            let r = permission_prompt(&screen, Harness::Codex);
            assert!(matches!(r, PromptRead::Incomplete(..)), "{r:?}");
        }
        assert_eq!(
            prompt(&full, Harness::Codex).title,
            "Would you like to run the following command?"
        );
    }

    const CODEX_40: &str = include_str!("../../../../testdata/codex/exec-approval-pane-40.txt");

    /// The recorded 40-column approval, its "don't ask again" answer naming a longer prefix: it
    /// wraps onto 4 lines under the answer.
    fn codex_40_long_prefix() -> String {
        let s = CODEX_40.replace(
            "     commands that start with `touch\n     approval-probe.txt` (p)\n",
            "     commands that start with `npm run\n     build --workspace packages/web\n     \
             --if-present --include-workspace-\n     root` (p)\n",
        );
        assert_ne!(s, CODEX_40);
        s
    }

    // Codex wraps a long answer onto as many lines as it takes. Capped at 3 like Claude Code's,
    // a 4th made the walk give up: a live approval read as no prompt, and after a key as
    // answered while it was still on screen.
    #[test]
    fn a_codex_answer_wrapped_onto_more_than_3_lines_is_read_whole() {
        let p = prompt(&codex_40_long_prefix(), Harness::Codex);
        assert_eq!(p.title, "Would you like to run the following");
        assert_eq!(
            p.choices[1].label,
            "Yes, and don't ask again for commands that start with `npm run build --workspace \
             packages/web --if-present --include-workspace- root` (p)"
        );
        assert_eq!(
            p.choices
                .iter()
                .map(|c| c.key.as_deref())
                .collect::<Vec<_>>(),
            [Some("y"), Some("p"), None]
        );
        assert_ne!(p.id, prompt(CODEX_40, Harness::Codex).id);
        // Claude Code's labels keep the cap: its prompts read as before.
        assert_eq!(
            permission_prompt(&codex_40_long_prefix(), Harness::Claude),
            PromptRead::None
        );
    }

    // Once a live list has the approval's answer shape, answers the walk cannot read are an
    // approval not told whole — never "no prompt". Without the shape, the same list is none.
    #[test]
    fn a_codex_approval_whose_answers_cannot_be_read_is_incomplete() {
        let screen = codex_40_long_prefix();
        let broken = [
            // The capture starts inside the answers: answer 1 is off it.
            screen[screen.find("  2. Yes, and").unwrap()..].to_string(),
            // A wrapped line that reads as a rule.
            screen.replace(
                "     build --workspace packages/web\n",
                "     ------------\n",
            ),
            // A wrapped line that reads as another answer.
            screen.replace("     build --workspace", "     12. build --workspace"),
            // A blank line inside the answers.
            screen.replace("     root` (p)\n", "\n     root` (p)\n"),
        ];
        for s in &broken {
            let r = permission_prompt(s, Harness::Codex);
            assert!(matches!(r, PromptRead::Incomplete(..)), "{r:?}\n{s}");
            let bare = unshaped(s);
            assert!(!bare.contains("(y)") && !bare.contains("esc to"), "{bare}");
            assert_eq!(permission_prompt(&bare, Harness::Codex), PromptRead::None);
        }
    }

    // Screens ending in a numbered list with the cursor on it that are no prompt: Codex's
    // popups (/model, /approvals, /review) and transcript pager, a numbered draft in its
    // composer, one in Claude Code's input box under a line ending in "?", pi's editor under a
    // tool's output quoting an approval's answers. Read as an incomplete approval, they made
    // `--list` report one and every answer after which one came back `outcome_uncertain`.
    // Synthetic layouts.
    const NOT_PROMPTS: [(&str, &str); 8] = [
        (
            "/model popup",
            "\
› Fix the flaky tests

• I pinned the seed in parser.rs; the suite passes.

  Select Model and Effort
  Access legacy models by running codex -m <model_name> or in your config.toml

› 1. gpt-5-codex (current)  Optimized for coding tasks with many tools.
  2. gpt-5                  Broad world knowledge with strong general reasoning.

  Press enter to confirm or esc to go back
",
        ),
        (
            "/approvals popup",
            "\
• I pinned the seed in parser.rs; the suite passes.

  Select Approval Mode

› 1. Read Only (current)  Codex can read files and answer questions.
  2. Auto                 Codex can read, edit and run commands in the workspace.
  3. Full Access          Codex can edit and run commands with network access.

  Press enter to confirm or esc to go back
",
        ),
        (
            "/review popup",
            "\
• I pinned the seed in parser.rs; the suite passes.

  Select a review preset

› 1. Review against a base branch  (PR Style)
  2. Review uncommitted changes
  3. Review a commit
  4. Custom review instructions

  Press enter to confirm or esc to go back
",
        ),
        (
            "Ctrl+T transcript pager",
            "\
/ T R A N S C R I P T / / / / / / / / / / / / / / / / / / / / / / / / / / / /
• I pinned the seed in parser.rs; the suite passes.

› 1. Run the full suite again
  2. Then open a PR

───────────────────────────────────────────────────────────────── 100% ─
  ↑/↓ to scroll   pgup/pgdn to page   home/end to jump
  q to quit   esc to edit prev
",
        ),
        (
            "Codex composer, numbered draft",
            "\
› Fix the flaky tests

• I pinned the seed in parser.rs; the suite passes.

› 1. Run the full suite again
  2. Then open a PR

  ? for shortcuts                                           92% context left
",
        ),
        (
            "Codex composer after an approval, numbered draft",
            "\
✔ You approved codex to run touch approval-probe.txt this time

• Working (2s • esc to interrupt)

› 1. Run the full suite again (y)
  2. Then open a PR (esc)

  ⏎ send   ⌃J newline   ⌃T transcript   ⌃C quit
",
        ),
        (
            "Claude Code input box, numbered draft under a question",
            "\
❯ Clean the build output
⏺ Should I also clear the cache?
⏺ Bash(rm -rf build)
  ⎿  (No content)
⏺ Removed build/.

────────────────────────────────────────────────────────────────────────────────
❯ 1. clear the cache too
  2. then rebuild
────────────────────────────────────────────────────────────────────────────────
  ? for shortcuts
",
        ),
        (
            "pi editor under a tool's output",
            concat!(
                " $ fleet answer worker-3 --list | sed -n 2,5p\n",
                "   $ rm -rf build\n",
                " ❯ 1. Yes, proceed (y)\n",
                "   2. No, and tell Codex what to do differently (esc)\n",
                "\n",
                "────────────────────────────────────────────────────────────────────────────────\n",
                "\n",
                "────────────────────────────────────────────────────────────────────────────────\n",
                "~/code/app (main)\n",
                "↑1.2k ↓300 R12k $0.012 3.1%/200k\n",
            ),
        ),
    ];

    #[test]
    fn popups_pagers_and_drafts_are_no_prompt() {
        use crate::core::title::shows_prompt;
        for (what, screen) in NOT_PROMPTS {
            for h in [Harness::Codex, Harness::Pi, Harness::Claude] {
                assert_eq!(
                    permission_prompt(screen, h),
                    PromptRead::None,
                    "{what}, {h:?}"
                );
                assert!(!shows_prompt(screen, h), "{what}, {h:?}");
            }
        }
        // A real approval with the answer shape and no title stays incomplete: the recorded
        // 40-column one without its title, and the /approvals popup were its footer the approval's.
        let untitled = CODEX_40.replace("  Would you like to run the following\n  command?\n", "");
        assert_ne!(untitled, CODEX_40);
        let approval_footer = NOT_PROMPTS[1].1.replace("esc to go back", "esc to cancel");
        for s in [&untitled, &approval_footer] {
            for h in [Harness::Codex, Harness::Pi] {
                let r = permission_prompt(s, h);
                assert!(matches!(r, PromptRead::Incomplete(..)), "{h:?}: {r:?}");
                assert!(shows_prompt(s, h));
            }
        }
    }

    // Claude Code 2.1's review screen, as captured (wording synthetic).
    const REVIEW: &str = "\
❯ Ask me about colors and fruits
────────────────────────────────────────────────────────────
←  ☒ Color  ☒ Fruits  ✔ Submit  →
Review your answers
 ● Pick a color
   → Blue
 ● Pick fruits
   → Apple, kiwi  fruit
Ready to submit your answers?
❯ 1. Submit answers
  2. Cancel
";

    #[test]
    fn the_review_screen_is_parsed_whole() {
        let r = parse_review(REVIEW).unwrap();
        assert_eq!(
            r.tabs,
            [("Color".to_string(), true), ("Fruits".to_string(), true)]
        );
        assert_eq!(
            r.items,
            [
                ("Pick a color".to_string(), "Blue".to_string()),
                ("Pick fruits".to_string(), "Apple, kiwi  fruit".to_string())
            ]
        );
        assert!(r.submit_focused);
        let cancel = REVIEW
            .replace("❯ 1. Submit", "  1. Submit")
            .replace("  2. Cancel", "❯ 2. Cancel");
        assert!(!parse_review(&cancel).unwrap().submit_focused);
        assert!(review_submit_focused(REVIEW));
        // Under the composer: not the live screen.
        assert_eq!(
            parse_review(&format!("{REVIEW}\n❯ \n? for shortcuts\n")),
            None
        );
    }

    #[test]
    fn a_prompt_left_in_the_scrollback_is_not_live() {
        // Cleared off the screen into the scrollback; the screen now shows something else.
        let screen = format!("{CLAUDE_BASH}{VISIBLE_MARK}\n● done\n\n\n\n");
        assert_eq!(
            permission_prompt(&screen, Harness::Claude),
            PromptRead::None
        );
        // On screen, its frame in the scrollback above: live, read whole.
        let (above, below) = CLAUDE_BASH.split_at(CLAUDE_BASH.find(" Do you want").unwrap());
        let split = format!("{above}{VISIBLE_MARK}\n{below}");
        assert_eq!(
            prompt(&split, Harness::Claude).detail,
            ["Bash command", "Remove the build output", "rm -rf build"]
        );
    }

    // --- refusal codes; forms that do not fit the pane -------------------------------------
    //
    // SYNTHETIC: the screens below are drawn by these helpers in the layout of the fixtures
    // above (Claude Code 2.1's form, wording synthetic), as a fullscreen TUI shows them: no
    // scrollback, the last rows of the drawing. They are not captures of Claude Code 2.1.303;
    // real fullscreen captures (a long question, long descriptions, previews, tabs,
    // multi-select) are to replace them, from a live test.

    /// About `n` characters of synthetic prose (whole words), starting at word `seed`.
    fn prose(seed: usize, n: usize) -> String {
        const WORDS: [&str; 13] = [
            "the", "build", "cache", "keeps", "every", "artifact", "until", "the", "next",
            "release", "so", "rebuilds", "stay",
        ];
        let mut s = String::new();
        let mut i = seed;
        while s.len() < n {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(WORDS[i % WORDS.len()]);
            i += 1;
        }
        s
    }

    /// `text` wrapped at `cols` columns, every line after `indent` blanks.
    fn wrap(text: &str, cols: usize, indent: usize) -> Vec<String> {
        let pad = " ".repeat(indent);
        let mut out = Vec::new();
        let mut line = String::new();
        for w in text.split_whitespace() {
            if !line.is_empty() && indent + line.len() + 1 + w.len() > cols {
                out.push(format!("{pad}{line}"));
                line.clear();
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(w);
        }
        if !line.is_empty() {
            out.push(format!("{pad}{line}"));
        }
        out
    }

    /// One question shaped like the one refused in the field: 4 options, a question of about
    /// 177 characters, descriptions of about 174 to 358 (wording synthetic).
    fn long_question() -> Vec<Question> {
        let options: Vec<serde_json::Value> = [174, 230, 290, 358]
            .iter()
            .enumerate()
            .map(|(i, n)| json!({ "label": format!("Option {}", i + 1), "description": prose(i + 1, *n) }))
            .collect();
        normalize_questions(&json!({ "questions": [
            { "question": format!("{}?", prose(0, 176)), "header": "Plan", "options": options }
        ] }))
        .unwrap()
    }

    /// Everything the fullscreen TUI draws at `cols` columns: some conversation, then the form
    /// for `qs` (its first question) untouched, wrapped to the width.
    fn tui(qs: &[Question], cols: usize) -> Vec<String> {
        let q = &qs[0];
        let rule = "─".repeat(cols);
        let tabs: Vec<String> = qs.iter().map(|q| format!("☐ {}", q.header)).collect();
        let mut l = vec![
            "❯ Plan the release".to_string(),
            "⏺ A few options first.".into(),
            String::new(),
            rule.clone(),
            format!("←  {}  ✔ Submit  →", tabs.join("  ")),
            String::new(),
        ];
        l.extend(wrap(&q.question, cols, 0));
        l.push(String::new());
        for (i, o) in q.options.iter().enumerate() {
            let m = if i == 0 { "❯ " } else { "  " };
            l.push(format!("{m}{}. {}", i + 1, o.label));
            l.extend(wrap(&o.description, cols, 5));
        }
        let k = q.options.len();
        l.push(format!("  {}. Type something.", k + 1));
        l.push(rule);
        l.push(format!("  {}. Chat about this", k + 2));
        l.push(String::new());
        l.push("Enter to select · Tab/Arrow keys to navigate · Esc to cancel".into());
        l
    }

    /// What a pane `rows` high captures of `lines` with no scrollback (a fullscreen TUI keeps
    /// none): the last `rows` of them, all on the visible screen.
    fn pane(lines: &[String], rows: usize) -> String {
        let from = lines.len().saturating_sub(rows);
        let mut s = format!("{VISIBLE_MARK}\n");
        for l in &lines[from..] {
            s.push_str(l);
            s.push('\n');
        }
        s
    }

    /// Why an answer to `qs` would be refused on `screen` (`None`: it would be typed), as
    /// `fleet answer --question` decides it from the screen.
    fn why(screen: &str, qs: &[Question]) -> Option<Detail> {
        match read_form(screen) {
            Err(d) => Some(d),
            Ok(f) => f.ready(qs).err().map(|(d, _)| d),
        }
    }

    #[test]
    fn refusal_codes_are_a_fixed_set_and_documented() {
        let codes: Vec<&str> = Detail::ALL.iter().map(|d| d.code()).collect();
        assert_eq!(
            codes,
            [
                "no_form",
                "clipped",
                "layout_unsupported",
                "tabs",
                "question",
                "options",
                "touched",
                "cursor_moved",
                "different_prompt"
            ]
        );
        let docs = include_str!("../../../../docs/cli.md");
        for d in Detail::ALL {
            assert!(docs.contains(&format!("`{}`", d.code())), "{d:?}");
            let kind = if matches!(d, Detail::Clipped | Detail::LayoutUnsupported) {
                "prompt_incomplete"
            } else {
                "prompt_not_on_screen"
            };
            assert_eq!(d.kind(), kind, "{d:?}");
        }
    }

    // The question refused in the field, at tmux's default size for a detached session (80x24)
    // and at the size fleet now gives the sessions it creates (200x50).
    #[test]
    fn a_form_taller_than_the_pane_is_clipped_and_fits_at_200_by_50() {
        let qs = long_question();
        let narrow = tui(&qs, 80);
        assert!(narrow.len() > 30, "taller than 80x24: {}", narrow.len());
        let screen = pane(&narrow, 24);
        assert_eq!(why(&screen, &qs), Some(Detail::Clipped), "{screen}");
        assert!(is_question_form(&screen), "the footer is on screen");
        let wide = tui(&qs, 200);
        assert!(wide.len() <= 50, "{}", wide.len());
        let screen = pane(&wide, 50);
        assert_eq!(why(&screen, &qs), None, "{screen}");
        assert!(screen_shows_question(&screen, &qs));
        let f = read_form(&screen).unwrap();
        assert!(f.head_whole);
        assert_eq!(f.rows.len(), 6);
    }

    #[test]
    fn a_form_cut_anywhere_is_clipped() {
        let qs = long_question();
        let full = tui(&qs, 80);
        let at = |pred: &dyn Fn(&str) -> bool| full.iter().position(|l| pred(l)).unwrap();
        let tabs = at(&|l: &str| l.starts_with('←'));
        let row1 = at(&|l: &str| l.starts_with("❯ 1. "));
        let below = |i: usize| pane(&full, full.len() - i - 1);
        // The tab bar just off screen, the question whole: it reads as the question, but a tab
        // answered (☒) up there could not be seen. Not whole: clipped.
        let screen = below(tabs);
        let f = read_form(&screen).unwrap();
        assert!(!f.head_whole);
        assert_eq!(f.shows(&qs), Ok(0));
        assert_eq!(why(&screen, &qs), Some(Detail::Clipped));
        // The question's first line off screen: what is left reads as another question, but it
        // is the tail of this one.
        let screen = below(tabs + 2);
        assert_eq!(
            read_form(&screen).unwrap().check(&qs).map_err(|(d, _)| d),
            Err(Detail::Clipped)
        );
        assert_eq!(why(&screen, &qs), Some(Detail::Clipped));
        // Row 1 off screen: the rows do not run up to 1.
        assert_eq!(read_form(&below(row1)), Err(Detail::Clipped));
        // Some options left out, the rows after them shown (a list drawn a window at a time):
        // the numbers skip.
        let opt3 = at(&|l: &str| l.starts_with("  3. "));
        let typed = at(&|l: &str| l.contains("5. Type something."));
        let mut windowed = full.clone();
        windowed.drain(opt3..typed);
        assert_eq!(
            read_form(&pane(&windowed, 50)),
            Err(Detail::Clipped),
            "{windowed:#?}"
        );
        // Only the first options shown, nothing numbered after them (at 200 columns, where the
        // last one's description stays within the footer's few lines).
        let wide = tui(&qs, 200);
        let opt3 = wide.iter().position(|l| l.starts_with("  3. ")).unwrap();
        let mut first_two = wide[..opt3].to_vec();
        first_two.extend([
            String::new(),
            "Enter to select · Tab/Arrow keys to navigate · Esc to cancel".into(),
        ]);
        let screen = pane(&first_two, 50);
        let f = read_form(&screen).unwrap();
        assert!(f.head_whole);
        assert_eq!(f.check(&qs).map_err(|(d, _)| d), Err(Detail::Clipped));
        // Fewer rows that are not the question's first options: other answers, not a cut list.
        let renamed = normalize_questions(&json!({ "questions": [{
            "question": "Pick a color", "header": "Color",
            "options": [{ "label": "Green" }, { "label": "Blue" }, { "label": "Teal" }] }] }))
        .unwrap();
        let single = color_form().replace("☐ Color  ☐ Fruits", "☐ Color");
        assert_eq!(why(&single, &renamed), Some(Detail::Options));
    }

    #[test]
    fn an_arrow_in_a_header_is_the_header_s() {
        // Found 2026-11-12: a question headed "A→B→A" read as "A", so its form was never
        // the question's and could not be answered.
        let screen = color_form().replace("☐ Fruits", "☐ A→B→A");
        let f = parse_form(&screen).unwrap();
        assert_eq!(
            f.tabs,
            [("Color".to_string(), false), ("A→B→A".to_string(), false)]
        );
        let mut qs = two();
        qs[1].header = "A→B→A".into();
        assert_eq!(why(&screen, &qs), None);
        // The last tab before Submit, and a row with no Submit, end at the row's own arrow.
        let last = color_form().replace("☐ Fruits  ✔ Submit  →", "☐ A→B→A  →");
        assert_eq!(parse_form(&last).unwrap().tabs[1].0, "A→B→A");
    }

    #[test]
    fn every_other_refusal_says_which_check_failed() {
        let q = two();
        assert_eq!(why(&color_form(), &q), None);
        let cases = [
            (color_form().replace("☐ Fruits", "☐ Shapes"), Detail::Tabs),
            (color_form().replace("  ☐ Fruits", ""), Detail::Tabs),
            (
                color_form().replace("Pick a color\n", "Pick a colour\n"),
                Detail::Question,
            ),
            (color_form().replace("1. Red", "1. Rose"), Detail::Options),
            (
                color_form().replace("The color blue", "The colour blue"),
                Detail::Options,
            ),
            (
                color_form().replace("☐ Fruits", "☒ Fruits"),
                Detail::Touched,
            ),
            (
                color_form().replace("3. Type something.", "3. Oslo"),
                Detail::Touched,
            ),
            (
                fruits_form().replace("[ ] Pear", "[✔] Pear"),
                Detail::Touched,
            ),
            (
                color_form()
                    .replace("❯ 1. Red", "  1. Red")
                    .replace("  2. Blue", "❯ 2. Blue"),
                Detail::CursorMoved,
            ),
            // The second question's tab active, nothing done: the cursor moved to it.
            (fruits_form(), Detail::CursorMoved),
            (CLAUDE_BASH.to_string(), Detail::NoForm),
            (String::new(), Detail::NoForm),
        ];
        for (screen, want) in cases {
            assert_eq!(why(&screen, &q), Some(want), "{screen}");
        }
    }

    #[test]
    fn an_incomplete_permission_prompt_says_why_as_a_code() {
        let detail = |screen: &str, h: Harness| match permission_prompt(screen, h) {
            PromptRead::Incomplete(d, _) => d,
            other => panic!("not incomplete: {other:?}"),
        };
        // A command taller than the window: the frame's top is off the captured text.
        let body: String = (0..80).map(|i| format!(" echo part {i}\n")).collect();
        let tall = CLAUDE_BASH.replace(" rm -rf build\n╌", &format!("{body}╌"));
        let window: Vec<&str> = tall.lines().rev().take(45).collect();
        let window: String = window.into_iter().rev().map(|l| format!("{l}\n")).collect();
        assert_eq!(detail(&window, Harness::Claude), Detail::Clipped);
        // A rule inside the command: the frame cannot be told.
        let inside = CLAUDE_BASH.replace(
            " rm -rf build\n",
            " echo start\n────────────────────────────────────────\n echo end\n",
        );
        assert_eq!(detail(&inside, Harness::Claude), Detail::LayoutUnsupported);
        // Codex: the capture starting inside the answers is clipped; a blank line inside them, a
        // wrapped line that reads as a rule, two titles are a layout it cannot walk.
        let screen = codex_40_long_prefix();
        let from_2 = screen[screen.find("  2. Yes, and").unwrap()..].to_string();
        assert_eq!(detail(&from_2, Harness::Codex), Detail::Clipped);
        let blank = screen.replace("     root` (p)\n", "\n     root` (p)\n");
        assert_eq!(detail(&blank, Harness::Codex), Detail::LayoutUnsupported);
        let titles = CODEX_EXEC.replace(
            "  $ touch probe.txt\n",
            "  $ bash -lc 'rm -rf x\n  Allow listing\n  ls'\n",
        );
        assert_eq!(detail(&titles, Harness::Codex), Detail::LayoutUnsupported);
        // The top out of reach above a tall command.
        let body: String = (0..70).map(|i| format!("  echo part {i}\n")).collect();
        let far = CODEX_EXEC.replace(
            "  $ touch probe.txt\n",
            &format!("  $ bash -lc '\n{body}  ls'\n"),
        );
        assert_eq!(detail(&far, Harness::Codex), Detail::Clipped);
    }

    // --- the preview layout and the long question's gutter, on real captures --------------
    //
    // Claude Code 2.1.312, 2026-10-28: testdata/screens/live/claude-question-preview-*
    // (see claude-question-preview-README.md). Point numbers (C2, C2a, C3, C4, C5) are the
    // contract's: docs/cli.md, "Answering prompts".

    const LIVE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/screens/live");

    /// A recorded screen as `fleet answer` captures it (`capture-pane -p`: no SGR).
    fn captured(name: &str) -> String {
        let path = format!("{LIVE}/claude-question-preview-{name}");
        let raw = std::fs::read_to_string(format!("{path}.ans"))
            .or_else(|_| std::fs::read_to_string(format!("{path}.txt")))
            .unwrap_or_else(|e| panic!("{path}: {e}"));
        raw.lines()
            .map(crate::core::backend::strip_ansi)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    }

    /// A recorded `AskUserQuestion` input.
    fn asked(name: &str) -> Vec<Question> {
        let text =
            std::fs::read_to_string(format!("{LIVE}/claude-question-preview-{name}-input.json"))
                .unwrap();
        normalize_questions(&serde_json::from_str(&text).unwrap()).unwrap()
    }

    /// The questions a capture's call asked. A's for B and G (the same input). D, E and F are
    /// A's as their prompts on screen show them: only option 1 with a preview; multi-select;
    /// option 1's preview 45 lines (its text is never compared). N1 is the four-question input
    /// of the live form's shape; H2's capture asked the first three of its file's four
    /// questions (its tab bar).
    fn scenario(name: &str) -> Vec<Question> {
        let mut q = asked("A");
        match name.split('-').next().unwrap() {
            "A" | "B" | "G" => {}
            "C" => return asked("C"),
            "D" => {
                q[0].options.truncate(2);
                q[0].options[1].preview = None;
            }
            "E" => q[0].multi_select = true,
            "F" => {
                q[0].options.truncate(2);
                q[0].options[0].preview = Some(
                    (1..=43)
                        .map(|i| format!("line {i:02}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
            "H2" => {
                let mut h = asked("H2");
                h.truncate(3);
                return h;
            }
            h => return asked(h),
        }
        q
    }

    fn preview_of(f: &Form) -> (usize, &Notes, bool) {
        match &f.layout {
            Layout::Preview {
                column,
                notes,
                notes_field,
            } => (*column, notes, *notes_field),
            Layout::Plain => panic!("read in the plain layout: {f:?}"),
        }
    }

    fn labels(f: &Form) -> Vec<&str> {
        f.rows.iter().map(|r| r.label.as_str()).collect()
    }

    /// (screen, the row the cursor is on: the option's index, or the options' count for "Chat
    /// about this").
    const PREVIEW_SCREENS: [(&str, usize); 27] = [
        ("A-initial", 0),
        ("A-down1", 1),
        ("A-down2", 2),
        ("A-down3", 3),
        ("A-down4", 3),
        ("A-notes-open", 0),
        ("A-notes-typed", 0),
        ("B-initial-80x24", 0),
        ("B-down1-80x24", 1),
        ("C-initial", 0),
        ("D-initial", 0),
        ("D-down1", 1),
        ("F-initial", 0),
        ("G-step1", 2),
        ("G-step2", 3),
        ("G-step3", 3),
        ("G-step4", 3),
        ("G-step5", 3),
        ("G-tab", 1),
        ("G-right", 1),
        ("G-down1", 1),
        ("N1-q1", 0),
        ("P2-q1", 0),
        ("P3-initial", 0),
        ("P3-notes-open", 0),
        ("P3-notes-typed", 0),
        ("P3-after-esc", 0),
    ];

    // C2 on every capture of the layout: the box's column (34 at 200 and at 80 columns),
    // labels wrapped over two or three lines and joined, the box never read (cut by
    // `✂ … lines hidden` at 80x24 and in the 45-line preview at 200x50: not clipped),
    // "Chat about this" with the cursor, the notes row's three states, the live `│ ` question.
    #[test]
    fn c2_every_recorded_preview_form_is_read() {
        for (name, cursor) in PREVIEW_SCREENS {
            let screen = captured(name);
            let f = read_form(&screen).unwrap_or_else(|d| panic!("{name}: {d:?}"));
            assert!(is_question_form(&screen), "{name}");
            let qs = scenario(name);
            let q = &qs[0];
            let (column, notes, notes_field) = preview_of(&f);
            assert_eq!(column, 34, "{name}");
            // The notes row's state, and whether the notes field is open (its footer says so).
            let (want, field) = match name {
                "A-notes-open" | "P3-notes-open" => (Notes::Open, true),
                "A-notes-typed" => (Notes::Typed("my note here".into()), true),
                "P3-notes-typed" => (Notes::Typed("a note".into()), true),
                // Esc closed only the field; the note stays.
                "P3-after-esc" => (Notes::Typed("a note".into()), false),
                _ => (Notes::Untouched, false),
            };
            assert_eq!((notes, notes_field), (&want, field), "{name}");
            assert!(f.head_whole, "{name}");
            assert_eq!(
                f.tabs,
                qs.iter()
                    .map(|q| (q.header.clone(), false))
                    .collect::<Vec<_>>(),
                "{name}"
            );
            assert_eq!(f.question, q.question, "{name}");
            let mut want: Vec<&str> = q.options.iter().map(|o| o.label.as_str()).collect();
            want.push("Chat about this");
            assert_eq!(labels(&f), want, "{name}");
            assert_eq!(
                f.rows.iter().map(|r| r.n).collect::<Vec<_>>(),
                (1..=q.options.len())
                    .map(Some)
                    .chain([None])
                    .collect::<Vec<_>>(),
                "{name}"
            );
            assert!(
                f.rows
                    .iter()
                    .all(|r| r.description.is_empty() && r.checked.is_none())
            );
            assert_eq!(f.cursor(), Some(cursor), "{name}");
        }
        // The live-shaped question carries the gutter; it is dropped (C2.4, C2a).
        assert!(captured("N1-q1").contains("\n│ New recipe on the Planner"));
        // At 80 columns the longer footers wrap (P2, P3): read from the last two lines.
        assert!(captured("P2-q1").contains("Tab to switch questions · \nEsc to cancel"));
        assert!(captured("P3-notes-open").contains("in Vim · Esc\nto cancel"));
        // At 80 columns the box is cut (`✂`) beside option 1's wrapped label, and option 3 is
        // drawn under the box: all of it read, nothing clipped.
        let narrow = captured("B-initial-80x24");
        assert!(narrow.contains("(Recommended)                 ├─── ✂ ─── 7 lines hidden"));
        assert!(captured("F-initial").contains("├─── ✂ ─── 21 lines hidden"));
    }

    // C2: the column is read off option 1's row, never assumed.
    #[test]
    fn c2_the_box_column_is_read_not_assumed() {
        let lines: Vec<String> = captured("A-initial").lines().map(String::from).collect();
        let first = lines.iter().position(|l| l.starts_with("❯ 1. ")).unwrap();
        let notes = lines.iter().position(|l| l.contains("Notes:")).unwrap();
        let moved: String = lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let at = l.char_indices().nth(34).map(|(b, _)| b);
                match at {
                    Some(b) if (first..=notes).contains(&i) => {
                        format!("{}    {}\n", &l[..b], &l[b..])
                    }
                    _ => format!("{l}\n"),
                }
            })
            .collect();
        let f = read_form(&moved).unwrap();
        assert_eq!(preview_of(&f).0, 38);
        assert_eq!(f.ready(&scenario("A")), Ok(()));
    }

    // C2's last paragraph: the footer is there, the rest cannot be walked — never `no_form`.
    #[test]
    fn c2_a_preview_footer_it_cannot_walk_is_layout_unsupported() {
        let a = captured("A-initial");
        for (why, screen) in [
            (
                "no ┌ on option 1's row",
                a.replacen("with      ┌", "with       ", 1),
            ),
            (
                "numbers with a gap",
                a.replace("  3. Single scrolling page", "  4. Single scrolling page"),
            ),
            (
                "a row left of the box neither an option nor a wrapped label",
                a.replace("    grouped sections  ", "  x grouped sections"),
            ),
            (
                "a wrapped label after a blank row",
                a.replacen(
                    "                                  │ │          │      [Save changes]",
                    "    more label                    │ │          │      [Save changes]",
                    1,
                ),
            ),
            (
                "no Chat about this",
                a.replace("  Chat about this", "  Chat about that"),
            ),
            (
                "no notes row",
                a.replace("Notes: press n", "Nodes: press n"),
            ),
            (
                "the notes row not at the box's column",
                a.replace("                                  Notes:", "Notes:"),
            ),
        ] {
            assert_ne!(screen, a, "{why}: the screen must change");
            assert_eq!(read_form(&screen), Err(Detail::LayoutUnsupported), "{why}");
            assert!(is_question_form(&screen), "{why}");
        }
    }

    // C2: a preview form whose option rows or head run off the captured screen is clipped;
    // one left in the scrollback is no form.
    #[test]
    fn c2_a_preview_form_cut_off_is_clipped() {
        let a = captured("A-initial");
        let lines: Vec<&str> = a.lines().collect();
        let first = lines.iter().position(|l| l.starts_with("❯ 1. ")).unwrap();
        let from = |i: usize| format!("{VISIBLE_MARK}\n{}\n", lines[i..].join("\n"));
        // Option 1's row off screen.
        assert_eq!(read_form(&from(first + 1)), Err(Detail::Clipped));
        // The tab bar off screen: read, but not whole.
        let headless = from(first - 2);
        let f = read_form(&headless).unwrap();
        assert!(!f.head_whole);
        assert_eq!(why(&headless, &scenario("A")), Some(Detail::Clipped));
        // In the scrollback, the screen now showing something else.
        assert_eq!(
            read_form(&format!("{a}{VISIBLE_MARK}\n● done\n")),
            Err(Detail::NoForm)
        );
    }

    // C3: which question it shows, and untouched, against each capture's question.
    #[test]
    fn c3_shows_and_untouched_on_every_capture() {
        for (name, _) in PREVIEW_SCREENS {
            let screen = captured(name);
            let qs = scenario(name);
            let f = read_form(&screen).unwrap();
            assert_eq!(f.shows(&qs), Ok(0), "{name}");
            let want = match name {
                "A-notes-open" | "A-notes-typed" | "P3-notes-open" | "P3-notes-typed"
                | "P3-after-esc" => Some(Detail::Touched),
                _ if f.cursor() != Some(0) => Some(Detail::CursorMoved),
                _ => None,
            };
            assert_eq!(why(&screen, &qs), want, "{name}");
            assert_eq!(f.untouched(&qs[0]), want.is_none(), "{name}");
            assert_eq!(
                screen_shows_question(&screen, &qs),
                want.is_none(),
                "{name}"
            );
        }
        let a = captured("A-initial");
        let qa = scenario("A");
        // A tab answered (☒) is touched: P1's question 2, a preview question after a plain one
        // answered (P1-q1 is the plain question 1, its form not in this layout).
        let p1 = asked("P1");
        let q2 = captured("P1-q2");
        let f = read_form(&q2).unwrap();
        assert_eq!(preview_of(&f).0, 34);
        assert_eq!(
            f.tabs,
            [("Fruit".to_string(), true), ("Layout".to_string(), false)]
        );
        assert_eq!(f.shows(&p1), Ok(1));
        assert_eq!(why(&q2, &p1), Some(Detail::Touched));
        assert_eq!(why(&captured("P1-q1"), &p1), None);
        assert_eq!(
            why(&captured("P1-q2-down1"), &p1),
            Some(Detail::Touched),
            "the tab answered comes first"
        );
        // The notes field open with the plain notes row: its footer says so — touched.
        assert_eq!(
            why(
                &a.replace(
                    "n to add notes · Esc",
                    "n to add notes · ctrl+g to edit in Vim · Esc"
                ),
                &qa
            ),
            Some(Detail::Touched)
        );
    }

    // C3: what the preview layout's check compares, and what it knowingly does not.
    #[test]
    fn c3_the_preview_check_compares_tabs_question_and_labels_only() {
        let a = captured("A-initial");
        let f = read_form(&a).unwrap();
        let qa = scenario("A");
        // Other descriptions and previews, the same labels: the same question here.
        let mut other = qa.clone();
        for o in &mut other[0].options {
            o.description = "something else".into();
            o.preview = Some("another mockup".into());
        }
        assert_eq!(f.ready(&other), Ok(()));
        let check = |qs: &[Question]| f.check(qs).map_err(|(d, _)| d);
        let mut renamed = qa.clone();
        renamed[0].options[1].label = "Side tabs".into();
        assert_eq!(check(&renamed), Err(Detail::Options));
        let mut more = qa.clone();
        let mut wizard = more[0].options[2].clone();
        wizard.label = "Wizard".into();
        more[0].options.push(wizard);
        assert_eq!(check(&more), Err(Detail::Clipped), "its first options only");
        let mut fewer = qa.clone();
        fewer[0].options.truncate(2);
        assert_eq!(check(&fewer), Err(Detail::Options));
        // Not drawn in this layout: without previews, or multi-select (capture E).
        let mut plain = qa.clone();
        for o in &mut plain[0].options {
            o.preview = None;
        }
        assert_eq!(check(&plain), Err(Detail::Options));
        assert_eq!(check(&scenario("E")), Err(Detail::Options));
        let mut asked_other = qa.clone();
        asked_other[0].question = "Which layout should the profile page use?".into();
        assert_eq!(check(&asked_other), Err(Detail::Question));
        assert_eq!(check(&scenario("C")), Err(Detail::Tabs));
        // And the plain layout never shows a question Claude Code draws with previews.
        let mut color = two();
        color[0].options[0].preview = Some("red".into());
        // — a form fleet cannot read for sure (no capture shows it), not another question's.
        let (detail, reason) = parse_form(&color_form())
            .unwrap()
            .check(&color)
            .unwrap_err();
        assert_eq!(detail, Detail::LayoutUnsupported);
        assert!(!reason.contains("another question"), "{reason}");
    }

    // C4: E, a multi-select question with previews, is drawn plainly and read as a plain form.
    #[test]
    fn c4_a_multi_select_question_with_previews_is_a_plain_form() {
        let qs = scenario("E");
        let screen = captured("E-initial");
        assert!(!screen.contains("n to add notes"));
        let f = read_form(&screen).unwrap();
        assert_eq!(f.layout, Layout::Plain);
        assert_eq!(f.rows[0].checked, Some(false));
        assert_eq!(f.rows[0].label, qs[0].options[0].label);
        assert_eq!(why(&screen, &qs), None);
        assert_eq!(why(&captured("E-down1"), &qs), Some(Detail::CursorMoved));
    }

    // C2a: a question longer than 80 characters carries a `│ ` gutter on every line, in either
    // layout; it is dropped. H2–H4 at 60, 73, 80 (none) and 81 to 230 (always), N1 the live
    // form's shape (a preview question, then three plain ones; 165, 72, 105 and 100 characters).
    #[test]
    fn c2a_the_long_questions_gutter_is_dropped_in_both_layouts() {
        for (set, n) in [("N1", 4), ("H2", 3), ("H3", 4), ("H4", 4)] {
            let qs = scenario(set);
            assert_eq!(qs.len(), n);
            for (i, q) in qs.iter().enumerate() {
                let name = format!("{set}-q{}", i + 1);
                let screen = captured(&name);
                let head = q.question.split(' ').take(3).collect::<Vec<_>>().join(" ");
                assert_eq!(
                    screen.contains(&format!("\n│ {head}")),
                    q.question.chars().count() > 80,
                    "{name}: the gutter stands before every question over 80 characters"
                );
                let f = read_form(&screen).unwrap_or_else(|d| panic!("{name}: {d:?}"));
                assert_eq!(f.question, q.question, "{name}");
                assert_eq!(f.shows(&qs), Ok(i), "{name}");
                assert_eq!(
                    f.layout != Layout::Plain,
                    q.preview_layout(),
                    "{name}: each question in its own layout"
                );
                // The first question untouched; later ones show the earlier tabs answered.
                let want = (i > 0).then_some(Detail::Touched);
                assert_eq!(why(&screen, &qs), want, "{name}");
            }
        }
        // 230 characters wrap: both lines carry the gutter, joined without it.
        let long = captured("H4-q4");
        assert!(long.contains("\n│ foxtrot golf hotel india juliet ki?"));
    }

    /// Every pending answer as the review lists it: `(question, answer)`.
    fn listed(qs: &[Question], answers: &[&str]) -> Vec<(String, String)> {
        qs.iter()
            .zip(answers)
            .map(|(q, a)| (q.question.clone(), a.to_string()))
            .collect()
    }

    // C5 / C2a: the review screen, with and without the gutter, a gutter-carrying item
    // wrapped over two lines.
    #[test]
    fn c5_the_review_is_read_with_and_without_the_gutter() {
        let recommended = [
            "Cookbook field in form (Recommended)",
            "All public books (Recommended)",
            "Pick, then grey Save (Recommended)",
            "Re-fill everything (Recommended)",
        ];
        let live = scenario("N1");
        let screen = captured("N1-review");
        assert!(screen.contains(" │ ● New recipe"));
        let r = parse_review(&screen).unwrap();
        assert_eq!(r.items, listed(&live, &recommended));
        assert!(r.submit_focused);
        assert!(r.tabs.iter().all(|(_, done)| *done));
        // After a plain question 1, a preview question 2 (P1, P2): the review as drawn.
        let p1 = parse_review(&captured("P1-review")).unwrap();
        assert_eq!(p1.items, listed(&scenario("P1"), &["Apple", "Sidebar"]));
        let p2 = parse_review(&captured("P2-review")).unwrap();
        assert_eq!(
            p2.items,
            listed(
                &scenario("P2"),
                &[
                    "Sidebar navigation with grouped sections (Recommended)",
                    "Beta"
                ]
            )
        );
        let c = parse_review(&captured("C-review")).unwrap();
        assert_eq!(c.items, listed(&scenario("C"), &["Top tabs", "Beta"]));
        for (name, set, n) in [
            ("H2-q4", "H2", 3),
            ("H3-review", "H3", 4),
            ("H4-review", "H4", 4),
        ] {
            let screen = captured(name);
            let r = parse_review(&screen).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(r.items, listed(&scenario(set), &["Yes"; 4][..n]), "{name}");
        }
        // The 230-character question wraps on the review: ` │   …` continues the item.
        assert!(captured("H4-review").contains("\n │   foxtrot golf hotel india juliet ki?"));
    }

    // Claude Code 2.1.332 (captures M1 to M3): a lone multi-select question ends on the review
    // screen, and the review writes a multi-select pick with a comma or a double quote in it
    // as a JSON string. The answer's last check expects that very screen.
    #[test]
    fn m_a_lone_multi_select_question_is_reviewed_and_its_picks_quoted() {
        use crate::core::questions::{At, answer_plan, validate_answer};
        let expected = |name: &str, answers: serde_json::Value| {
            let qs = asked(name);
            let a = validate_answer(&answers, &qs).unwrap();
            match answer_plan(&qs, &a).pop().unwrap().at {
                At::Review { expect, .. } => expect,
                at @ At::Form { .. } => panic!("{name}: {at:?}"),
            }
        };
        let m1 = asked("M1");
        // The form of one multi-select question, untouched, then on its "Submit" row.
        let form = parse_form(&captured("M1-initial")).unwrap();
        assert!(form.ready(&m1).is_ok());
        assert_eq!(form.tabs, [("Toppings".to_string(), false)]);
        let on_submit = parse_form(&captured("M1-submit-row")).unwrap();
        assert_eq!(on_submit.check(&m1), Ok(0));
        assert_eq!(on_submit.ticked(), [0, 1]);
        assert_eq!(on_submit.cursor(), Some(5));
        assert!(parse_review(&captured("M1-submit-row")).is_none());
        // Enter there: the review, not the answer.
        let r = parse_review(&captured("M1-review")).unwrap();
        assert!(r.submit_focused);
        assert_eq!(r.items, expected("M1", json!([{ "options": [0, 1] }])));
        assert_eq!(r.items[0].1, r#""Ham, cooked (Recommended)", Mushrooms"#);
        // After "Submit answers": no form, no review.
        let after = captured("M1-after");
        assert!(parse_form(&after).is_none() && parse_review(&after).is_none());
        // Two questions: quoted picks and typed text, the single-select label as it is.
        let r = parse_review(&captured("M2-review")).unwrap();
        assert_eq!(
            r.items,
            expected(
                "M2",
                json!([{ "options": [0, 2], "text": "milk, cold" }, { "options": [0] }])
            )
        );
        assert_eq!(r.items[1].1, "By the window, left");
        // A backslash alone quotes nothing; beside a comma it is escaped as JSON escapes it.
        let r = parse_review(&captured("M3-review")).unwrap();
        assert_eq!(
            r.items[0].1,
            r#"Back\slash, "Both\\here, too", It's; fine, Plain,  padded"#
        );
    }

    // --- Claude Code 2.1.339's form: the `Ask` row, no "Chat about this", a footer of hints --
    //
    // Captures Q1 to Q5 (2026-12-08, 80x25 unless the name says otherwise; see
    // claude-question-preview-README.md). R1, R3 and R5 (2026-12-11, Claude Code 2.1.345) ask
    // Q1's, Q3's and Q5's input on the same form, its hints lowercased (`enter to select · esc to
    // cancel`).

    /// (screen, its questions, the active question, the cursor's row, the tabs' marks, the
    /// ticked rows).
    type AskScreen = (
        &'static str,
        &'static str,
        usize,
        usize,
        &'static [bool],
        &'static [usize],
    );

    /// The recorded input a capture was asked: its own (`Q3-q1-80x25` → `Q3`), or for a 2.1.345
    /// capture the 2.1.339 one it replays (`R3-q1-80x25` → `Q3`).
    fn input_of(name: &str) -> &'static str {
        match name.split('-').next().unwrap() {
            "Q1" | "R1" => "Q1",
            "Q2" => "Q2",
            "Q3" | "R3" => "Q3",
            "Q4" => "Q4",
            "Q5" | "R5" => "Q5",
            other => panic!("no recorded input for {other}"),
        }
    }

    const ASK_SCREENS: [AskScreen; 38] = [
        ("Q1-initial", "Q1", 0, 0, &[false, false, false], &[]),
        ("Q1-initial-80x25", "Q1", 0, 0, &[false, false, false], &[]),
        ("Q1-q2-80x25", "Q1", 1, 0, &[true, false, false], &[]),
        ("Q1-q2-down1-80x25", "Q1", 1, 1, &[true, false, false], &[]),
        ("Q1-q3-80x25", "Q1", 2, 0, &[true, true, false], &[]),
        ("Q2-q1-80x25", "Q2", 0, 0, &[false; 4], &[]),
        ("Q2-q1-64x25", "Q2", 0, 0, &[false; 4], &[]),
        ("Q2-q3-80x25", "Q2", 2, 0, &[true, true, false, false], &[]),
        (
            "Q2-q3-next-80x25",
            "Q2",
            2,
            4,
            &[true, true, true, false],
            &[0, 2],
        ),
        ("Q2-q4-80x25", "Q2", 3, 0, &[true, true, true, false], &[]),
        ("Q3-q1-80x25", "Q3", 0, 0, &[false, false], &[]),
        ("Q3-q1-other-80x25", "Q3", 0, 2, &[false, false], &[]),
        ("Q3-q1-typed-80x25", "Q3", 0, 2, &[false, false], &[]),
        ("Q3-q2-80x25", "Q3", 1, 0, &[true, false], &[]),
        ("Q3-q2-other-80x25", "Q3", 1, 2, &[true, true], &[0]),
        ("Q3-q2-typed-80x25", "Q3", 1, 2, &[true, true], &[0, 2]),
        ("Q3-q2-next-80x25", "Q3", 1, 3, &[true, true], &[0, 2]),
        ("Q4-initial-80x25", "Q4", 0, 0, &[false], &[]),
        ("Q4-down1-80x25", "Q4", 0, 1, &[false], &[]),
        ("Q5-initial-80x25", "Q5", 0, 0, &[false], &[]),
        ("Q5-space1-80x25", "Q5", 0, 0, &[false], &[0]),
        ("Q5-enter3-80x25", "Q5", 0, 2, &[false], &[0, 2]),
        ("Q5-submit-row-80x25", "Q5", 0, 5, &[false], &[0, 2]),
        ("R1-initial-80x25", "Q1", 0, 0, &[false, false, false], &[]),
        ("R1-q2-80x25", "Q1", 1, 0, &[true, false, false], &[]),
        ("R1-q2-down1-80x25", "Q1", 1, 1, &[true, false, false], &[]),
        ("R1-q3-80x25", "Q1", 2, 0, &[true, true, false], &[]),
        ("R1-q3-other-80x25", "Q1", 2, 3, &[true, true, false], &[]),
        ("R3-q1-80x25", "Q3", 0, 0, &[false, false], &[]),
        ("R3-q1-other-80x25", "Q3", 0, 2, &[false, false], &[]),
        ("R3-q1-typed-80x25", "Q3", 0, 2, &[false, false], &[]),
        ("R3-q2-80x25", "Q3", 1, 0, &[true, false], &[]),
        ("R3-q2-space1-80x25", "Q3", 1, 0, &[true, true], &[0]),
        ("R3-q2-next-80x25", "Q3", 1, 3, &[true, true], &[0]),
        ("R5-initial-80x25", "Q5", 0, 0, &[false], &[]),
        ("R5-enter2-80x25", "Q5", 0, 1, &[false], &[0, 1]),
        ("R5-other-80x25", "Q5", 0, 4, &[false], &[0, 1]),
        ("R5-submit-row-80x25", "Q5", 0, 5, &[false], &[0, 1]),
    ];

    // Every 2.1.339 and 2.1.345 form screen is read whole and matched: the `Ask` row's headers
    // and marks (a lone question's `Ask · <header>`, a row wrapped at 64 columns), the question
    // (a `│ ` gutter on a wrapped one), the options with their wrapped descriptions, "Type
    // something else" (or the text typed there, wrapped), multi-select's boxes and "Submit" /
    // "Next" under the last numbered row, the cursor on any of them — and no "Chat about this".
    #[test]
    fn q_every_recorded_2_1_339_and_2_1_345_form_is_read_and_matched() {
        for (name, set, active, cursor, marks, ticked) in &ASK_SCREENS {
            let screen = captured(name);
            let qs = asked(set);
            let f = read_form(&screen).unwrap_or_else(|d| panic!("{name}: {d:?}"));
            assert!(f.ask_row.is_some() && f.head_whole, "{name}");
            assert_eq!(f.check(&qs), Ok(*active), "{name}");
            assert_eq!(f.cursor(), Some(*cursor), "{name}");
            let headers: Vec<&str> = qs.iter().map(|q| q.header.as_str()).collect();
            assert_eq!(
                f.tabs,
                headers
                    .iter()
                    .zip(*marks)
                    .map(|(h, m)| (h.to_string(), *m))
                    .collect::<Vec<_>>(),
                "{name}"
            );
            assert_eq!(f.ticked(), *ticked, "{name}");
            let q = &qs[*active];
            assert_eq!(f.question, squash(&q.question), "{name}");
            assert!(
                f.rows.iter().all(|r| r.label != "Chat about this"),
                "{name}"
            );
            assert_eq!(
                f.rows.len(),
                q.options.len() + 1 + usize::from(q.multi_select),
                "{name}"
            );
            assert!(is_question_form(&screen), "{name}");
            assert!(
                screen_shows_question(&screen, &qs) == f.ready(&qs).is_ok(),
                "{name}"
            );
            assert_eq!(
                permission_prompt(&screen, Harness::Claude),
                PromptRead::None,
                "{name}"
            );
            assert!(parse_review(&screen).is_none(), "{name}");
        }
        // Typed text wraps under its row; a description wraps the same way.
        let typed = read_form(&captured("Q3-q1-typed-80x25")).unwrap();
        assert_eq!(
            typed.rows[2].typed(),
            "the hill path, then back by the lake if the weather holds and nobody is too tired by then"
        );
        assert_eq!(
            read_form(&captured("Q3-q2-typed-80x25")).unwrap().rows[2].typed(),
            r#"a map, "folded""#
        );
        assert!(
            read_form(&captured("Q3-q1-80x25")).unwrap().rows[0]
                .description
                .ends_with("with a stop at the bakery that opens early on weekdays.")
        );
    }

    // Untouched means on its first question, the cursor on option 1, nothing ticked or typed,
    // no tab answered: those screens can be answered, the others not, each with its reason.
    #[test]
    fn q_only_an_untouched_2_1_339_or_2_1_345_form_is_ready() {
        for name in [
            "Q1-initial",
            "Q1-initial-80x25",
            "Q2-q1-80x25",
            "Q2-q1-64x25",
            "Q3-q1-80x25",
            "Q4-initial-80x25",
            "Q5-initial-80x25",
            "R1-initial-80x25",
            "R3-q1-80x25",
            "R5-initial-80x25",
        ] {
            let f = read_form(&captured(name)).unwrap();
            assert_eq!(f.ready(&asked(input_of(name))), Ok(()), "{name}");
        }
        let why = |name: &str| {
            let set = input_of(name);
            read_form(&captured(name))
                .unwrap()
                .ready(&asked(set))
                .map_err(|(d, _)| d)
        };
        assert_eq!(why("Q1-q2-80x25"), Err(Detail::Touched));
        assert_eq!(why("Q4-down1-80x25"), Err(Detail::CursorMoved));
        assert_eq!(why("Q3-q1-other-80x25"), Err(Detail::CursorMoved));
        assert_eq!(why("Q3-q1-typed-80x25"), Err(Detail::Touched));
        assert_eq!(why("Q5-space1-80x25"), Err(Detail::Touched));
        assert_eq!(why("R1-q2-80x25"), Err(Detail::Touched));
        assert_eq!(why("R3-q1-other-80x25"), Err(Detail::CursorMoved));
        assert_eq!(why("R3-q1-typed-80x25"), Err(Detail::Touched));
        // Another question's form: its tabs (several) or its lone header.
        let f = read_form(&captured("Q1-initial-80x25")).unwrap();
        assert_eq!(f.check(&asked("Q2")).map_err(|(d, _)| d), Err(Detail::Tabs));
        let f = read_form(&captured("Q4-initial-80x25")).unwrap();
        let mut renamed = asked("Q4");
        renamed[0].header = "Window".into();
        assert_eq!(f.check(&renamed).map_err(|(d, _)| d), Err(Detail::Tabs));
    }

    // The review lists each answer under its question's header, the answers in one column (a
    // long one wrapped onto it), the `Ask` row (wrapped at 80 columns) all answered; a
    // multi-select pick with a comma or a quote written as a JSON string, as before.
    #[test]
    fn q_the_2_1_339_and_2_1_345_review_lists_answers_by_header() {
        let by = |items: &[(&str, &str)]| -> Vec<(String, String)> {
            items
                .iter()
                .map(|(h, a)| (h.to_string(), a.to_string()))
                .collect()
        };
        for (name, items) in [
            (
                "Q1-review-80x25",
                by(&[
                    ("#1 seed view", "Accept as-is"),
                    ("#2 tests", "Reject"),
                    ("#3 hint text", "Accept as-is"),
                ]),
            ),
            (
                "Q1-review",
                by(&[
                    ("#1 seed view", "Accept as-is"),
                    ("#2 tests", "Reject"),
                    ("#3 hint text", "Edit…"),
                ]),
            ),
            (
                "Q2-review-80x25",
                by(&[
                    ("Soup choice!", "Tomato"),
                    ("Bread choice", "Spelt"),
                    ("Drink choice", "Water, Tea"),
                    ("Dessert pick", "Cake"),
                ]),
            ),
            (
                "Q3-review-80x25",
                by(&[
                    (
                        "Path",
                        "the hill path, then back by the lake if the weather holds and nobody is too tired by then",
                    ),
                    ("Bring", r#"Umbrella, "a map, \"folded\"""#),
                ]),
            ),
            (
                "R1-review-80x25",
                by(&[
                    ("#1 seed view", "Accept as-is"),
                    ("#2 tests", "Edit…"),
                    ("#3 hint text", "Accept as-is"),
                ]),
            ),
            (
                "R3-review-80x25",
                by(&[
                    ("Path", "a long way past the fields"),
                    ("Bring", "Umbrella"),
                ]),
            ),
        ] {
            let screen = captured(name);
            let r = parse_review(&screen).unwrap_or_else(|| panic!("{name}"));
            assert!(r.by_header && r.submit_focused, "{name}");
            assert_eq!(r.items, items, "{name}");
            assert!(
                !r.tabs.is_empty() && r.tabs.iter().all(|(_, done)| *done),
                "{name}"
            );
            assert!(is_question_form(&screen), "{name}");
            assert_eq!(
                permission_prompt(&screen, Harness::Claude),
                PromptRead::None,
                "{name}"
            );
        }
        // "Cancel" focused: not ready to submit.
        let cancel = captured("Q1-review-80x25")
            .replace("❯ 1. Submit answers", "  1. Submit answers")
            .replace("    2. Cancel", "  ❯ 2. Cancel");
        assert!(!parse_review(&cancel).unwrap().submit_focused);
        // An item under another header than its tab's: no review read.
        assert!(
            parse_review(&captured("Q1-review-80x25").replace("#2 tests:  ", "#2 test:   "))
                .is_none()
        );
    }

    // After the answer: no form, no review. And a 2.1.339 or 2.1.345 permission prompt, whose
    // footer holds other hints, is still read as one, never as a form.
    #[test]
    fn q_after_a_2_1_339_or_2_1_345_answer_no_form_and_permission_prompts_unchanged() {
        for name in [
            "Q1-after",
            "Q1-after-80x25",
            "Q2-after-80x25",
            "Q3-after-80x25",
            "Q4-after-80x25",
            "Q5-after-80x25",
            "R1-after-80x25",
            "R3-after-80x25",
            "R5-after-80x25",
        ] {
            let screen = captured(name);
            assert_eq!(read_form(&screen), Err(Detail::NoForm), "{name}");
            assert!(
                parse_review(&screen).is_none() && !is_question_form(&screen),
                "{name}"
            );
        }
        for version in ["2.1.339", "2.1.345"] {
            let raw =
                std::fs::read_to_string(format!("{LIVE}/claude-permission-{version}-80x25.ans"))
                    .unwrap();
            let screen: String = raw
                .lines()
                .map(crate::core::backend::strip_ansi)
                .collect::<Vec<_>>()
                .join("\n");
            let p = prompt(&screen, Harness::Claude);
            assert_eq!(p.title, "Do you want to proceed?", "{version}");
            assert_eq!(p.choices.len(), 4, "{version}");
            assert_eq!(p.selected, 1, "{version}");
            assert!(!is_question_form(&screen), "{version}");
            assert_eq!(read_form(&screen), Err(Detail::NoForm), "{version}");
        }
    }

    // A form whose footer holds a hint fleet doesn't know (as 2.1.345's lower-case ones were) is
    // a question form fleet cannot read: never a permission prompt titled with its question, and
    // never a screen without a prompt, which `send` and `close` would type into. The list sits
    // under an `Ask` row.
    #[test]
    fn q_a_form_with_an_unknown_hint_is_a_question_form_fleet_cannot_read() {
        for (name, hint) in [
            ("R1-initial-80x25", "enter to select"),
            ("R3-q2-80x25", "space to toggle"),
            ("R5-initial-80x25", "space to toggle"),
            ("Q1-initial-80x25", "Enter to select"),
        ] {
            let screen = captured(name);
            assert!(screen.contains(hint), "{name}");
            let unknown = screen.replace(hint, "enter to pick");
            assert_eq!(
                read_form(&unknown),
                Err(Detail::LayoutUnsupported),
                "{name}"
            );
            assert!(is_question_form(&unknown), "{name}");
            assert_eq!(
                permission_prompt(&unknown, Harness::Claude),
                PromptRead::None,
                "{name}"
            );
            for styled in [false, true] {
                assert_eq!(
                    crate::core::input::read(&unknown, Harness::Claude, styled),
                    crate::core::input::InputRead::Prompt,
                    "{name}"
                );
            }
        }
        // A typed answer wrapped over several lines, past what a live list's footer may hold:
        // still the form.
        let long = captured("R5-other-80x25")
            .replace(
                "❯ 5. [ ] Type something else",
                "❯ 5. [ ] one two three\n       four five six\n       seven eight\n       nine ten",
            )
            .replace("enter to confirm · ctrl+g to edit in Vim", "enter to pick");
        assert_eq!(read_form(&long), Err(Detail::LayoutUnsupported));
        assert!(is_question_form(&long));
        assert_eq!(
            crate::core::input::read(&long, Harness::Claude, false),
            crate::core::input::InputRead::Prompt
        );
        // An `Ask  ` line under a rule that isn't drawn from the left edge (inside a permission
        // prompt's command, say) is no `Ask` row; nor is a block with no numbered row.
        let rule = "─".repeat(40);
        let lines = [rule.as_str(), "Ask  A   B", "1. Yes", "esc to cancel"];
        let indented = format!("  {rule}");
        let drawn = [
            indented.as_str(),
            "  Ask  A   B",
            "  1. Yes",
            "  esc to cancel",
        ];
        assert!(!ends_in_ask_block(&lines, &drawn));
        let drawn = [rule.as_str(), "  Ask  A   B", "  1. Yes", "  esc to cancel"];
        assert!(ends_in_ask_block(&lines, &drawn));
        assert!(!ends_in_ask_block(
            &[rule.as_str(), "Ask  A   B", "esc to cancel"],
            &[rule.as_str(), "  Ask  A   B", "  esc to cancel"],
        ));
    }

    // An answered form taller than the pane leaves its top rule and `Ask` row in the scrollback;
    // a confirmation dialog drawn under it later (its `▔` top from the left edge, no rule of its
    // own) is still read as itself.
    #[test]
    fn q_an_old_form_top_in_the_scrollback_hides_no_later_dialog() {
        let confirm: String = std::fs::read_to_string(format!("{LIVE}/claude-effort-confirm.txt"))
            .unwrap()
            .lines()
            .map(crate::core::backend::strip_ansi)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let form = captured("R1-initial-80x25");
        let top = form.find("────────").unwrap();
        let old = format!("{}{confirm}", &form[top..]);
        let PromptRead::Prompt(p) = permission_prompt(&old, Harness::Claude) else {
            panic!("{:?}", permission_prompt(&old, Harness::Claude));
        };
        assert_eq!(p.title, "Change effort level?");
        assert_eq!(
            permission_prompt(&confirm, Harness::Claude),
            PromptRead::Prompt(p)
        );
        assert!(!is_question_form(&old));
        assert_eq!(read_form(&old), Err(Detail::NoForm));
    }

    // The `Ask` row is read against the question's headers: a header holding two blanks or
    // ending in ` ✔` reads as itself, and the row split another way is not these headers'.
    #[test]
    fn q_the_ask_row_is_read_against_the_headers() {
        let row = "Ask  A  B   C   Submit";
        assert_eq!(ask_marks(row, &["A  B", "C"]), Some(vec![false, false]));
        assert_eq!(ask_marks(row, &["A", "B", "C"]), None);
        let row = "Ask  Path ✔   Bring   Submit";
        assert_eq!(
            ask_marks(row, &["Path ✔", "Bring"]),
            Some(vec![false, false])
        );
        assert_eq!(ask_marks(row, &["Path", "Bring"]), Some(vec![true, false]));
        assert_eq!(
            ask_marks("Ask  Path ✔ ✔   Bring ✔   Submit", &["Path ✔", "Bring"]),
            Some(vec![true, true])
        );
        assert_eq!(ask_marks("Ask · Door", &["Door"]), Some(vec![false]));
        assert_eq!(ask_marks("Ask · Door", &["Window"]), None);
        assert_eq!(ask_marks("Ask · Door", &["Door", "Window"]), None);
        // On a recorded form whose first header holds two blanks.
        let screen =
            captured("Q1-initial-80x25").replace("Ask  #1 seed view   ", "Ask  #1 seed  view   ");
        let f = read_form(&screen).unwrap();
        let mut qs = asked("Q1");
        assert_eq!(f.check(&qs).map_err(|(d, _)| d), Err(Detail::Tabs));
        qs[0].header = "#1 seed  view".into();
        assert_eq!(f.ready(&qs), Ok(()));
    }

    /// A screen without its "Chat about this" row and the rule over it.
    fn without_chat(screen: &str) -> String {
        let lines: Vec<&str> = screen.lines().collect();
        let chat = lines
            .iter()
            .position(|l| l.contains("Chat about this"))
            .unwrap();
        lines
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != chat && *i + 1 != chat)
            .map(|(_, l)| *l)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    }

    // Rows a form does not have are never read as it: under an `Ask` row an option more, an
    // input box's draft between its rules under the rows; an older form without its "Chat
    // about this", or with an input box under it. Typed text wrapped under its row stays the
    // answer's whatever it reads — "Submit", a rule — and the row count holds.
    #[test]
    fn q_a_form_with_other_rows_or_a_box_under_them_is_not_matched() {
        let why = |screen: &str, set: &str| {
            read_form(screen).and_then(|f| f.check(&asked(set)).map(|_| ()).map_err(|(d, _)| d))
        };
        let typed = |screen: &str| {
            let form = read_form(screen).unwrap();
            form.rows
                .iter()
                .rev()
                .find(|r| r.n.is_some())
                .unwrap()
                .typed()
        };
        for word in ["Submit", "Next", &"─".repeat(20)] {
            let wrapped = captured("Q3-q1-typed-80x25")
                .replace("       is too tired by then", &format!("       {word}"));
            assert_eq!(why(&wrapped, "Q3"), Ok(()), "{word}");
            assert!(
                typed(&wrapped).ends_with(&format!("nobody {word}")),
                "{word}"
            );
            assert!(is_question_form(&wrapped), "{word}");
        }
        let more = captured("Q4-initial-80x25").replace(
            "    4. Type something else",
            "    4. Type something else\n    5. Type something else",
        );
        assert_eq!(why(&more, "Q4"), Err(Detail::Options));
        let rule = "─".repeat(80);
        let boxed = captured("Q5-submit-row-80x25")
            .replace("  ❯    Submit", &format!("{rule}\n❯ Submit\n{rule}"));
        assert_eq!(read_form(&boxed), Err(Detail::NoForm));
        assert!(!is_question_form(&boxed));
        let old_boxed = captured("P1-q1").replacen(
            "Enter to select",
            &format!("{rule}\n> draft\n{rule}\nEnter to select"),
            1,
        );
        assert_eq!(read_form(&old_boxed), Err(Detail::NoForm));
        for (name, set) in [("P1-q1", "P1"), ("M1-initial", "M1")] {
            assert!(why(&captured(name), set).is_ok(), "{name}");
            assert_eq!(
                why(&without_chat(&captured(name)), set),
                Err(Detail::Options),
                "{name}"
            );
        }
    }

    // Claude Code's bypass-permissions warning ends in `Enter to confirm · Esc to cancel` too,
    // with no `Ask` row: not a question form, so the permission reader still reads it.
    #[test]
    fn q_the_bypass_permissions_warning_is_no_question_form() {
        let bypass = "WARNING: Claude Code running in Bypass Permissions mode\n\n\
                      ❯ 1. No, exit\n  2. Yes, I accept\n\nEnter to confirm · Esc to cancel\n";
        // The same in lower case, as 2.1.345 draws its form's and trust dialog's hints (this
        // warning was not recorded on 2.1.345): still no question form's footer.
        let lower = bypass.replace("Enter to confirm · Esc", "enter to confirm · esc");
        for bypass in [bypass, lower.as_str()] {
            let (lines, visible_from) = screen_lines(bypass);
            assert!(hint_footer(&lines, visible_from).is_some(), "{bypass}");
            assert_eq!(ask_form_footer(&lines, visible_from), None, "{bypass}");
            assert!(!is_question_form(bypass), "{bypass}");
            assert_eq!(read_form(bypass), Err(Detail::NoForm), "{bypass}");
        }
    }

    // The review counts only with "Submit answers" and "Cancel" on the visible screen, and its
    // top is the rule from the left edge: a wrapped answer reading like a rule is indented.
    #[test]
    fn q_the_2_1_339_review_is_read_on_the_visible_screen_from_its_top_rule() {
        let screen = captured("Q3-review-80x25");
        let at = screen.find("  ↑/↓ to navigate").unwrap();
        let scrolled = format!("{}{VISIBLE_MARK}\n{}", &screen[..at], &screen[at..]);
        assert!(parse_review(&scrolled).is_none());
        let ruled = screen.replace("          is too tired by then", "          ────────");
        assert_eq!(
            parse_review(&ruled).unwrap().items[0].1,
            "the hill path, then back by the lake if the weather holds and nobody ────────"
        );
    }
}
