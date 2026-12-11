# Question-with-previews captures

`claude-question-preview-*` are **real captures of Claude Code 2.1.312's `AskUserQuestion`
form**, recorded on 2026-10-28 in tmux panes on macOS (200x50 unless the name says 80x24), with
Claude Code asked to call the tool with an exact input.

- `*.ans`: `tmux capture-pane -p -e` of the visible screen (SGR included). `fleet answer`
  captures without `-e`; the tests strip the SGR.
- `*.cursor`: the terminal's cursor at the same moment, `cursor_x,cursor_y flag`. Fleet doesn't
  read it.
- `*-input.json`: the tool call's `input`, copied from the session's transcript.
- Nothing private: every line above a form's top rule (the rule over its tab bar) is blank,
  keeping the screen's row count; on an `after` screen (no form) every line holding a path, a
  user or host name, a hook message or a plugin name is blank. `*.cursor` files are as
  recorded.

| capture | screen |
|---|---|
| `A-initial` | one question, three options, all with previews: the preview layout, untouched |
| `A-down1` … `A-down4` | after 1 to 4 Down: options 2 and 3, then "Chat about this" (`❯` on it, and still on option 3) |
| `A-notes-open`, `A-notes-typed` | after `n` (the notes field open), after typing "my note here" |
| `A-notes-enter`, `A-after` | after Enter in the notes field (it submits the one-question form), after the answer |
| `B-initial-80x24`, `B-down1-80x24`, `B-after-esc` | A's input at 80x24: the box cut (`✂ … lines hidden`), option 3 under it; after Esc |
| `C-initial`, `C-q2`, `C-review`, `C-after` | two questions, the first with previews, the second plain; the review (no gutter) |
| `D-initial`, `D-down1` | only option 1 has a preview; on option 2 the box says "No preview available" |
| `E-initial`, `E-down1` | multi-select with previews: drawn plainly |
| `F-initial` | option 1's preview 45 lines: the box cut at 200x50 |
| `G-*` | A's input after Tab/Right, then Down to "Chat about this" |
| `N1-*` | four questions of the live form's shape (neutral text): question 1 with previews and a wrapped label, 2 to 4 plain; each question, the review (` │ ● …` items) and `N1-after`; `N1-transcript.jsonl` is the session's transcript (its working directory renamed) |
| `P1-q1`, `P1-q2`, `P1-q2-down1`, `P1-review` | two questions, 1 plain, 2 with previews: question 2 after an answered tab (`☒ Fruit  ☐ Layout`), the cursor on option 2, the review |
| `P2-q1`, `P2-q2`, `P2-review` | the same shape at 80x24: the several-question footer wraps (`… · Tab to switch questions · ` / `Esc to cancel`) |
| `P3-initial`, `P3-notes-open`, `P3-notes-typed`, `P3-after-esc` | one question at 80x24: the footer wraps; the notes field open (`… · ctrl+g to edit in Vim · Esc` / `to cancel`), a note typed, after the first Esc (closes only the field, the note `a note` stays) |
| `H2-*`, `H3-*`, `H4-*` | plain questions of 60 to 230 characters: the `│ ` gutter over 80 |
| `M1-initial`, `M1-submit-row`, `M1-review`, `M1-after` | **2.1.332**: one multi-select question, untouched; options 1 and 2 ticked, the cursor on "Submit"; after Enter there, the review (not the answer); after "Submit answers" |
| `M2-review` | **2.1.332**: two questions, a multi-select one (options 1 and 3, "milk, cold" typed) and a single-select one: the review |
| `M3-review` | **2.1.332**: one multi-select question, every option and " padded " typed: the review |
| `Q1-initial`, `Q1-review`, `Q1-after` (200x50); `Q1-initial`, `-q2`, `-q2-down1`, `-q3`, `-review`, `-after` (80x25) | **2.1.339**: three plain questions of the live form's shape (neutral text, headers `#1 …`): each question, the cursor on option 2, the review (by header), after |
| `Q2-q1-80x25`, `Q2-q1-64x25`, `-q3`, `-q3-next`, `-q4`, `-review`, `-after` | **2.1.339**: four questions with 12-character headers, the third multi-select: the `Ask` row wrapped (`… Dessert pick` / ` Submit` at 80x25 once answered, two lines at 64x25), the multi-select untouched and on "Next" with options 1 and 3 ticked, the review |
| `Q3-q1`, `-q1-other`, `-q1-typed`, `-q2`, `-q2-other`, `-q2-typed`, `-q2-next`, `-review`, `-after` (80x25) | **2.1.339**: a single-select question with a wrapped description, then a multi-select one: text typed on "Type something else" (wrapped under its row; `a map, "folded"` beside a pick), the review with a wrapped answer |
| `Q4-initial`, `Q4-down1`, `Q4-after` (80x25) | **2.1.339**: one plain question: `Ask · Door`, no gutter |
| `Q5-initial`, `-space1`, `-enter3`, `-submit-row`, `-after` (80x25) | **2.1.339**: M1's input: Space and Enter both tick; "Submit" submits it with no review |

Inputs: `A`, `C`, `H2` to `H4`, `N1`, `P1` to `P3` from their recordings. B and G asked A's
input; D, E and F are derived from A's in the tests, as their prompts on screen show them. H2's recording asked
the first three questions of `H2-input.json` (its tab bar shows L60, L90, L120), not L190; the
tests drop the fourth. `H2-q4` is H2's review.

`M1` to `M3` were recorded on 2026-11-26 with Claude Code 2.1.332 (200x50), each asked the
input in its `-input.json`. What they show: a lone multi-select question's "Submit" row opens
the review screen, where "Submit answers" takes one more Enter. On the review and in the
transcript, a multi-select answer joins its parts with `, ` and writes a part holding a comma
or a double quote as a JSON string: `"Ham, cooked (Recommended)", Mushrooms`,
`"Water, still", "Juice \"fresh\"", "milk, cold"`, `Back\slash, "Both\\here, too", It's; fine`.
A single-select answer is its label as it is (`By the window, left`). The review has no "Ready
to submit your answers?" line.

`Q1` to `Q5` were recorded on 2026-12-08 with Claude Code 2.1.339 (80x25 unless the name says
200x50 or 64x25; `Q2-q1-64x25` is `Q2-q1-80x25`'s form after a resize), each asked the input in
its `-input.json` (Q5's is M1's). What they show:

- The head is an `Ask` row right under the form's top rule: `Ask · <header>` for a lone question,
  `Ask  <header>   <header>   Submit` for several, `✔` after an answered header (or one with a
  box ticked), the active tab in reverse video with a blank on each side (so two or more blanks
  between tabs in the plain text). A narrow pane wraps it whole tabs at a time, never inside a
  header (checked at every 4 columns from 80 down to 44). A blank line, then the question; a
  question that wraps carries the `│ ` gutter.
- No "Chat about this" row, and no rule over it. The rows are indented two cells: the options,
  "Type something else", and, multi-select, "Submit" / "Next" (unnumbered) under the last
  numbered row. Text typed on "Type something else" replaces its label and wraps under it,
  indented like a description.
- The footer holds only hints, `·` between them, ending "Esc to cancel": `↑/↓ to navigate ·
  ←/→ to switch · Enter to select · Esc to cancel`; on "Type something else" `… · Enter to
  submit · ctrl+g to edit in Vim · …`; multi-select `… · Space to toggle · …`; on "Submit" /
  "Next" `… · Enter to confirm · …`; at 64 columns `←/→ to switch · Enter to select · Esc to
  cancel`. A lone question leaves out `←/→ to switch`.
- The review lists `<header>:  <answer>`, the answers in one column two cells right of the
  longest header's colon; a long answer wraps onto that column. Multi-select answers join and
  quote their parts as 2.1.332's do. Then "Submit answers" and "Cancel", no "Review your
  answers" or "Ready to submit your answers?" line.
- A lone multi-select question's "Submit" row submits it: no review (as before 2.1.332).
- `AskUserQuestion` refuses an option's `preview` ("Only an option's label and description are
  shown here, not previews"): 2.1.339 draws no preview layout.

`claude-permission-2.1.339-80x25.ans` is a permission prompt of the same Claude Code (a `touch`
in a session started with `--permission-mode default`): its footer is `Tab to amend · ctrl+x r
to report unwanted prompt · Esc to cancel`, so it never reads as a question form. Edits: above
its frame's top rule blank, and the scratch folder's path in answer 2 replaced by a placeholder
path of the same length (`$HOME/Code/project/testdata/scratch/live-captures/fleet-capture`).

`R1`, `R3` and `R5` were recorded on 2026-12-11 with Claude Code 2.1.345 (80x25), asked Q1's,
Q3's and Q5's input. Stripped of SGR, each form matches its 2.1.339 one but for the footer:
every hint is lower case (`↑/↓ to navigate · ←/→ to switch · enter to select · esc to cancel`,
`enter to submit`, `enter to confirm`, `space to toggle`; `ctrl+g to edit in Vim` as before).
Some forms sit a row higher or lower on the screen than their Q counterpart (what was above them
differed), and answers differ where the recording picked others:

| capture | screen |
|---|---|
| `R1-initial`, `-q2`, `-q2-down1`, `-q3`, `-q3-other`, `-review`, `-after` | Q1's input: each question, the cursor on option 2, on "Type something else" (`enter to submit · ctrl+g to edit in Vim`), the review (`Accept as-is`, `Edit…`, `Accept as-is`), after |
| `R3-q1`, `-q1-other`, `-q1-typed`, `-q2`, `-q2-space1`, `-q2-next`, `-review`, `-after` | Q3's input: `a long way past the fields` typed, option 1 ticked with Space, the cursor on "Next" (`enter to confirm`), the review, after |
| `R5-initial`, `-enter2`, `-other`, `-submit-row`, `-after` | Q5's input: options 1 and 2 ticked, the cursor on "Type something else" and on "Submit", after (no review) |

`claude-permission-2.1.345-80x25.ans` is a permission prompt of 2.1.345 (`touch` in manual mode),
edited as the 2.1.339 one: its footer `tab to amend · ctrl+x r to report unwanted prompt · esc
to cancel`. After screens have the status line and the mode line under the input box blank;
`R5-after`'s input box shows Claude Code's suggested next prompt (`Now do Q6 the same way`),
which nobody typed.

Edits: only the blanking above. The first live form (a work question) and its first copy, H1,
are not here: N1 replaces them.

What they show: the box's left edge at column 34 at both sizes; option labels wrapped at four
spaces; the notes row at the box's column; "Chat about this" unnumbered under a solid rule; the
footer "Enter to select · ↑/↓ to navigate · n to add notes · [Tab to switch questions · ]Esc to
cancel" (`ctrl+g to edit in Vim` added while the notes field is open). At 80 columns the longer footers wrap
(P2, P3). A question longer than 80
characters carries a `│ ` gutter on every line, on the form and on the review (` │ ● …`,
` │   …`), whatever its options.
