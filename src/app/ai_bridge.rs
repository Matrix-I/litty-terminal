//! Bridges grid AI requests to the async `ai` module and back.

use super::keyboard::litty_drops_line;
use super::state::State;
use super::terminal_io::write_pty;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::ai;
use crate::{next_id, Waker};

use parking_lot::Mutex;

use crate::terminal::grid::Grid;
use crate::paste::history_insert_payload;
use crate::tab::Pane;

/// How long Litty waits for the shell to redraw its prompt. A local shell takes
/// milliseconds; this leaves room for a slow prompt or a remote one.
const REPAINT_WAIT: Duration = Duration::from_secs(2);

/// How long the shell has to report a question that Litty left it to take. Its
/// Enter binding does that at once, before any prompt hook runs.
pub(super) const REPORT_WAIT: Duration = Duration::from_secs(2);

/// Feed trusted, locally generated UI bytes without ever writing to the PTY under lock.
pub(super) fn ai_display(grid: &Arc<Mutex<Grid>>, bytes: &str) {
    grid.lock().feed_local(bytes);
}

/// Asks the shell for a new prompt below the text Litty drew: with SIGWINCH
/// where its script asks for that, else with the private key chord.
fn request_prompt_repaint(pane: &Pane) {
    // The guard must not be held by `write_pty`.
    let on_winch = {
        let mut g = pane.grid.lock();
        g.ai.repaint_asked = true;
        g.ai.repaint_on_winch
    };
    if on_winch {
        pane.pty.resignal_winch();
    } else {
        write_pty(pane, b"\x1b[24;8~");
    }
}

/// Rows of the current prompt that a repaint on SIGWINCH moves up over. The
/// shell takes back all of them, so only the screen bounds the number.
fn rows_taken_back(grid: &Grid) -> usize {
    grid.prompt_rows_above_cursor().min(grid.rows)
}

/// Makes room at the shell's new prompt for what Litty draws there, and notes
/// by how many rows the answer has to be padded.
fn clear_for_answer(grid: &Arc<Mutex<Grid>>, ai: &mut ai::PaneState) {
    // The typed line is already above this prompt: drop the whole (possibly
    // multi-line) prompt so the status takes its place. Litty moves up eight
    // rows at most. A shell that repaints on SIGWINCH moves up over its
    // prompt's upper rows and clears from there, so that many rows must follow
    // the answer; it takes all of them.
    let (above, padding) = {
        let g = grid.lock();
        let above = g.prompt_rows_above_cursor().min(8);
        (above, if g.ai.repaint_on_winch { rows_taken_back(&g) } else { above })
    };
    ai.prompt_rows = padding;
    let up = if above > 0 { format!("\x1b[{above}A") } else { String::new() };
    ai_display(grid, &format!("{up}\r\x1b[J"));
}

/// Draws the answer and asks the shell for its prompt below it.
fn show_answer(pane: &Pane, ai: &ai::PaneState, mut text: String) {
    // A shell that repaints on SIGWINCH also does so for a resize during the
    // request, and the prompt may have another height since. The cursor is on
    // its input row until the answer is drawn.
    let rows = {
        let g = pane.grid.lock();
        if g.ai.repaint_on_winch && g.prompt_epoch != ai.prompt_epoch { rows_taken_back(&g) } else { ai.prompt_rows }
    };
    text.push_str(&"\r\n".repeat(rows));
    ai_display(&pane.grid, &text);
    request_prompt_repaint(pane);
}

/// Where queued input has to end behind a suggestion, and whether more than an
/// Enter is left out; `None` if all of it can be sent.
///
/// No line is entered there: the user has not seen the command that it would
/// run. So only text and whole bracketed pastes are sent. Of any other key it is
/// not known what the shell does at it, and the queue ends there. At an Enter the
/// text in front is left out too: it was not meant as a part of that command.
fn end_behind_suggestion(queue: &[u8]) -> Option<(usize, bool)> {
    let text = std::str::from_utf8(queue).unwrap_or_else(|error| {
        std::str::from_utf8(&queue[..error.valid_up_to()]).unwrap_or_default()
    });
    let mut at = 0;
    while at < queue.len() {
        let rest = &queue[at..];
        if let Some(pasted) = rest.strip_prefix(PASTE_START)
            && let Some(end) = pasted.windows(PASTE_END.len()).position(|bytes| bytes == PASTE_END)
        {
            at += PASTE_START.len() + end + PASTE_END.len();
        } else if let Some(typed) = text.get(at..).and_then(|text| text.chars().next()).filter(|typed| !typed.is_control()) {
            at += typed.len_utf8();
        } else {
            let enter = enter_len(rest).or((rest[0] == CTRL_O).then_some(1));
            return Some(enter.map_or((at, true), |len| (0, queue.len() > len)));
        }
    }
    None
}

/// An Enter in queued input that must not reach the shell: the line it ends is,
/// or could be, a `yo` line that the shell would run. Returns how much of the
/// queue may be sent, and whether more than that Enter is left out.
///
/// Only printable text tells what is on the line. After any other key, a paste
/// for one, a shell whose lines Litty drops is not sent the Enter either.
fn entered_yo_line(queue: &[u8], trigger: &str, shell_direct: bool) -> Option<(usize, bool)> {
    let (mut line, mut at) = (0, 0);
    while at < queue.len() {
        let rest = &queue[at..];
        if let Some(pasted) = rest.strip_prefix(PASTE_START) {
            // A newline in a bracketed paste does not enter the line.
            let end = pasted.windows(PASTE_END.len()).position(|bytes| bytes == PASTE_END);
            at = end.map_or(queue.len(), |end| at + PASTE_START.len() + end + PASTE_END.len());
            continue;
        }
        let Some(len) = enter_len(rest) else {
            at += 1;
            continue;
        };
        let typed = std::str::from_utf8(&queue[line..at]).ok().filter(|typed| !typed.contains(char::is_control));
        let held = match typed {
            // The shell's binding takes a `\r`; another Enter may get past it.
            Some(typed) => ai::query(typed, trigger)
                .is_some_and(|query| litty_drops_line(shell_direct, typed, query) || &rest[..len] != b"\r"),
            None => shell_direct,
        };
        if held {
            return Some((at, at + len < queue.len()));
        }
        at += len;
        line = at;
    }
    None
}

/// Where the first line that `bytes` can enter at a shell's prompt ends: behind
/// an Enter in any encoding, a line break of a paste, or Ctrl+O. In a bracketed
/// paste a line break does not enter, but which shell reads it is not known here.
pub(super) fn first_line_end(bytes: &[u8]) -> Option<usize> {
    (0..bytes.len()).find_map(|at| {
        if bytes[at] == CTRL_O { Some(at + 1) } else { enter_len(&bytes[at..]).map(|len| at + len) }
    })
}

/// Enters a line in zsh and Bash.
const CTRL_O: u8 = 0x0f;

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// The length of the Enter or numpad Enter that `bytes` start with, however it
/// is encoded and whatever the modifiers.
fn enter_len(bytes: &[u8]) -> Option<usize> {
    match bytes {
        [b'\r' | b'\n', ..] => Some(1),
        // With Alt, and the keypad in application mode.
        [0x1b, b'\r' | b'\n', ..] => Some(2),
        [0x1b, b'O', b'M', ..] => Some(3),
        [0x1b, b'[', rest @ ..] => {
            let end = rest.iter().position(|b| !matches!(b, b'0'..=b'9' | b';' | b':'))?;
            let mut fields = std::str::from_utf8(&rest[..end]).ok()?.split(';');
            let key = fields.next()?.split(':').next()?;
            let enter = match rest[end] {
                // Kitty: `13` or `57414`, then modifiers and the event, 3 being a release.
                b'u' => matches!(key, "13" | "57414") && fields.next().is_none_or(|m| !m.ends_with(":3")),
                // modifyOtherKeys: `27;modifiers;13`.
                b'~' => key == "27" && fields.nth(1) == Some("13"),
                _ => false,
            };
            enter.then_some(end + 3)
        }
        _ => None,
    }
}

/// Takes the Enter off a queued `yo` line that the shell would run, so that the
/// line waits at the prompt for the user's own, or cuts what stands behind a
/// suggestion. What was queued behind that is dropped, and the return value tells
/// whether anything but an Enter was.
fn hold_back_yo_line(pane: &Pane, ai: &mut ai::PaneState, trigger: &str) -> bool {
    let (available, direct, bracketed) = {
        let g = pane.grid.lock();
        (g.ai.available, g.ai.direct, g.modes.bracketed_paste)
    };
    let Some(outcome) = &ai.result else { return false };
    let suggestion = outcome.command.as_ref().map_or("", |(command, _)| command.as_str());
    // A paste made while the mode seemed to be on: its marks would be keys.
    let unknown_paste = (!bracketed && !ai.overflow)
        .then(|| ai.queue.windows(PASTE_START.len()).position(|bytes| bytes == PASTE_START))
        .flatten();
    if let Some(at) = unknown_paste {
        ai.queue.truncate(at);
    }
    let dropped_paste = unknown_paste.is_some();
    // Without shell integration no Enter is intercepted.
    if suggestion.is_empty() && (!available || trigger.is_empty()) || ai.overflow {
        return dropped_paste;
    }
    let end = if suggestion.is_empty() { entered_yo_line(&ai.queue, trigger, direct) } else { end_behind_suggestion(&ai.queue) };
    let Some((keep, dropped)) = end else { return dropped_paste };
    ai.queue.truncate(keep);
    dropped || dropped_paste
}

/// Ends the wait for the prompt that repaints below the answer: what the
/// answer suggests and what was typed meanwhile go to the shell. A prompt that
/// has not come when the wait is over is not waited for any longer, and only
/// the suggestion goes to the shell then.
fn finish_repaint_wait(pane: &Pane, ai: &mut ai::PaneState, trigger: &str, ready: bool, epoch: u64, alt: bool, now: Instant) {
    let Some(repaint) = ai.repaint_epoch else { return };
    let answered = ready && epoch != repaint && !alt;
    if !answered {
        if ai.wait_until.is_none_or(|until| now < until) {
            return;
        }
        let mut g = pane.grid.lock();
        // A prompt that arrived since `epoch` was read is the next call's.
        if g.prompt_epoch != epoch {
            return;
        }
        g.forget_prompt_input();
    }
    // A shell that did not take the chord may have read it as keys that change
    // what follows (vi command mode, text on the line), and no prefix undoes
    // that in every keymap. The queue can hold an Enter, so it is dropped: a
    // wrong command is worse than typing again.
    if !answered && !ai.queue.is_empty() {
        ai.queue.clear();
        if !alt {
            ai_display(&pane.grid, "\r\x1b[2KQueued input was discarded: the shell did not redraw its prompt.\r\n");
        }
    }
    ai.repaint_epoch = None;
    ai.wait_until = None;
    ai.prompt_epoch = epoch;
    if answered && hold_back_yo_line(pane, ai, trigger) {
        // Tell above the prompt, as an answer is drawn: text on the input row
        // would be unknown to the shell. The queue is written after the redraw.
        clear_for_answer(&pane.grid, ai);
        ai.repaint_epoch = Some(epoch);
        ai.wait_until = Some(now + REPAINT_WAIT);
        let notice = "\r\x1b[2KQueued input was discarded: press Enter to run or ask what is on the prompt.\r\n";
        show_answer(pane, ai, notice.into());
        return;
    }
    if let Some(outcome) = ai.result.take() {
        ai.session = Some(outcome.session);
        let mut bytes = Vec::new();
        if !ai.cancel.load(std::sync::atomic::Ordering::Acquire)
            && let Some((command, pending)) = outcome.command
        {
            let bracketed = pane.grid.lock().modes.bracketed_paste;
            let command: String = command
                .chars()
                .filter(|c| !c.is_control() || *c == '\n')
                .collect();
            bytes = history_insert_payload(&command, false, bracketed);
            ai.suggestion = Some((command, pending));
            pane.grid.lock().ai.track = true;
        }
        if !ai.overflow {
            bytes.append(&mut ai.queue);
        } else {
            ai.queue.clear();
        }
        ai.overflow = false;
        ai.busy = false;
        ai.status.clear();
        // Only OSC 133 C confirms execution, including a queued Enter.
        if !bytes.is_empty() {
            write_pty(pane, &bytes);
        }
    }
}

/// Draws the answer at the shell's prompt, or the status while there is none.
/// The shell takes its prompt back to redraw it, after a resize for one; the
/// answer is held for that, but not beyond the bound or a cancel.
fn draw_answer_or_status(pane: &Pane, ai: &mut ai::PaneState, ready: bool, epoch: u64, now: Instant) {
    if let Some(outcome) = &mut ai.result {
        if !ready
            && !ai.cancel.load(std::sync::atomic::Ordering::Acquire)
            && ai.wait_until.is_none_or(|until| now < until)
        {
            ai.wait_until.get_or_insert(now + REPAINT_WAIT);
            return;
        }
        if outcome
            .command
            .as_ref()
            .is_some_and(|(command, _)| command.contains(['\n', '\r']))
            && !pane.grid.lock().modes.bracketed_paste
        {
            outcome.command = None;
            outcome.text.push_str("\nMultiline suggestion requires bracketed paste; command was not inserted.");
            ai.queue.clear();
        }
        let rendered = if outcome.literal {
            ai::markdown::clean(&outcome.text)
        } else {
            ai::markdown::render(&outcome.text)
        };
        let mut text = format!("\r\x1b[2K{}\r\n", rendered.replace('\n', "\r\n"));
        if ai.overflow {
            text.push_str("Queued input exceeded 64 KiB and was discarded.\r\n");
        }
        ai.repaint_epoch = Some(epoch);
        ai.wait_until = Some(now + REPAINT_WAIT);
        show_answer(pane, ai, text);
    } else if ready && !ai.status.is_empty() {
        ai_display(
            &pane.grid,
            &format!("\r\x1b[2K{}{}\x1b[0m", ai::markdown::BASE, ai.status),
        );
    }
}

/// Starts the request for a question that the shell reports and Litty could not
/// read at the Enter, as a theme had drawn its prompt anew without the marks. The
/// shell has marked the line since, so the prompt to wait for is behind `epoch`.
fn begin_reported_question(ai: &mut ai::PaneState, question: String, epoch: u64, trigger: &str, now: Instant) {
    ai.submitted(&format!("{trigger} {question}"), trigger);
    ai.awaiting = false;
    ai.authorized = None;
    ai.submitted = Some(question);
    ai.generation = next_id();
    ai.cancel = Arc::new(AtomicBool::new(false));
    ai.busy = true;
    ai.prompt_epoch = epoch;
    ai.waiting_since = Some(now);
    ai.wait_until = None;
}

/// Takes the question the shell reports for the line the user entered, or ends
/// the request when none comes: a key binding or a menu took the Enter for
/// something else, say. A report without a request is late and dropped.
fn await_report(pane: &Pane, ai: &mut ai::PaneState, report: Option<String>, ready: bool, epoch: u64, now: Instant) {
    if ai.authorized.is_none() {
        return;
    }
    if let Some(question) = report {
        // The shell knows what was typed. The screen can show more: the rest of
        // an older line that it proposes behind the cursor.
        ai.authorized = None;
        ai.submitted = Some(question);
        ai.waiting_since = Some(now);
        ai.wait_until = None;
        return;
    }
    if ai.wait_until.is_none_or(|until| now < until) {
        return;
    }
    {
        let mut g = pane.grid.lock();
        // One that arrived since the caller looked is the next call's.
        if g.ai.request.is_some() {
            return;
        }
        g.ai.armed = false;
    }
    ai.authorized = None;
    ai.wait_until = None;
    let notice = "No answer: the shell did not pass the question on. Press Enter on it again to ask.";
    if ready && epoch != ai.prompt_epoch {
        // Told at the new prompt as an answer is, and then the queue is sent.
        ai.prompt_epoch = epoch;
        clear_for_answer(&pane.grid, ai);
        ai.result = Some(ai::Outcome {
            session: ai.session.take().unwrap_or_default(),
            command: None,
            text: notice.into(),
            error: true,
            literal: true,
        });
        return;
    }
    // The line may still be there, or a program runs: what was typed for the
    // next prompt goes to neither.
    let dropped = if ai.queue.is_empty() && !ai.overflow { "" } else { " What was typed meanwhile was discarded." };
    let text = format!("\r\n{notice}{dropped}\r\n");
    ai.queue.clear();
    ai.overflow = false;
    ai.busy = false;
    ai.status.clear();
    if ready {
        ai.prompt_rows = pane.grid.lock().prompt_rows_above_cursor().min(8);
        show_answer(pane, ai, text);
    } else {
        ai_display(&pane.grid, &text);
    }
}

/// Ends the waits for a shell's report or redraw that are over, and returns when the
/// next one is, if any pane waits.
pub(super) fn end_overdue_waits(s: &mut State, waker: &Waker, now: Instant) -> Option<Instant> {
    let next = |s: &State| {
        let panes = s.tabs.iter().flat_map(|tab| &tab.panes);
        panes.filter_map(|pane| s.ai.get(&pane.id)?.deadline()).min()
    };
    if next(s).is_some_and(|until| until <= now) {
        handle_ai_requests(s, waker);
        s.window.request_redraw();
    }
    next(s)
}

pub(super) fn handle_ai_requests(s: &mut State, waker: &Waker) {
    // Iteration does not allocate on ordinary PTY wakeups or idle frames.
    for tab in &mut s.tabs {
        for pane in &mut tab.panes {
            let (entered, late, dropped) = {
                let mut g = pane.grid.lock();
                (g.ai.entered.take(), g.ai.late_question.take(), std::mem::take(&mut g.ai.unread_line_dropped))
            };
            // As an empty line does at the Enter where Litty can read it.
            if dropped && let Some(ai) = s.ai.get_mut(&pane.id).filter(|ai| !ai.busy && ai.suggestion.is_some()) {
                ai.submitted("", s.config.ai.trigger());
            }
            if let Some(command) = entered {
                s.history_search.add_session_command(&command);
            }
            if let Some((question, epoch)) = late {
                let ai = s.ai.entry(pane.id).or_default();
                if !ai.busy {
                    let trigger = s.config.ai.trigger();
                    s.history_search.add_session_command(&format!("{trigger} {}", question.trim()));
                    begin_reported_question(ai, question, epoch, trigger, Instant::now());
                }
            }
            let Some(ai) = s.ai.get_mut(&pane.id) else {
                continue;
            };
            let (request, request_epoch, actual, ready, epoch, exit, alt) = {
                let mut g = pane.grid.lock();
                (
                    g.ai.request.take(),
                    g.ai.request_epoch.take(),
                    g.ai.command.take(),
                    g.shell_prompt_ready(),
                    g.prompt_epoch,
                    g.last_exit,
                    g.alt_active,
                )
            };
            if alt && ai.busy {
                ai.cancel_request();
                ai.busy = false;
                ai.authorized = None;
                ai.submitted = None;
                ai.result = None;
                ai.repaint_epoch = None;
                ai.wait_until = None;
                let mut g = pane.grid.lock();
                g.ai.armed = false;
                g.ai.track = false;
                continue;
            }
            if let Some(mut actual) = actual {
                // The grid had no input mark to read the line from: take it to
                // be the suggested one.
                if actual.is_empty()
                    && let Some((command, _)) = &ai.suggestion
                {
                    actual.clone_from(command);
                }
                ai.executed = Some(actual.clone());
                if let Some(session) = &mut ai.session {
                    session.record_execution(&actual);
                }
                ai.awaiting =
                    ai.suggestion.take().is_some_and(|(_, pending)| pending) || ai.awaiting;
            }
            if let Some(question) = request.as_ref().filter(|_| ai.authorized.is_some() && ai.wait_until.is_some()) {
                // One that Litty took itself is in the history already.
                s.history_search.add_session_command(&format!("{} {question}", s.config.ai.trigger()));
            }
            // The shell can have marked the line anew after the Enter was read.
            if let Some(reported) = request_epoch.filter(|_| ai.authorized.is_some()) {
                ai.prompt_epoch = reported;
            }
            await_report(pane, ai, request, ready, epoch, Instant::now());
            if ai.repaint_epoch.is_some() {
                finish_repaint_wait(pane, ai, s.config.ai.trigger(), ready, epoch, alt, Instant::now());
                continue;
            }
            if ai.awaiting && !ai.busy && ready && epoch != ai.prompt_epoch && !alt {
                let output = pane.grid.lock().extract_since_question(200);
                let actual = ai.executed.take().unwrap_or_default();
                ai.submitted = Some(ai::continuation_query(&actual, exit, &output));
                ai.waiting_since = Some(std::time::Instant::now());
                ai.awaiting = false;
                ai.busy = true;
                ai.generation = next_id();
                ai.cancel = Arc::new(AtomicBool::new(false));
            }
            if ai.busy
                && ready
                && epoch != ai.prompt_epoch
                && !alt
                && let Some(query) = ai.submitted.take()
            {
                ai.prompt_epoch = epoch;
                let session = ai.session.take().unwrap_or_default();
                let cwd = pane.cwd().unwrap_or_default();
                let shell = crate::terminal::pty::running_shell().unwrap_or_else(|| "unknown".into());
                ai::spawn(ai::Task {
                    pane_id: pane.id,
                    generation: ai.generation,
                    settings: s.config.ai.clone(),
                    session,
                    query,
                    context: (shell, cwd),
                    grid: pane.grid.clone(),
                    cancel: ai.cancel.clone(),
                    proxy: waker.proxy.clone(),
                });
                clear_for_answer(&pane.grid, ai);
                ai.status = "Thinking...".into();
            }
            if ai.busy && !alt && ai.authorized.is_none() && ai.submitted.is_none() {
                draw_answer_or_status(pane, ai, ready, epoch, Instant::now());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::pty::Pty;

    #[test]
    fn a_secret_in_a_column_reached_by_a_tab_is_redacted() {
        let mut g = Grid::new(60, 4);
        let token = format!("ghp_{}", "a1B2".repeat(9));
        g.feed_local(&format!("token\t{token}\r\nkey\x1b[20GAKIAIOSFODNN7EXAMPLE\r\n"));
        let sent = crate::ai::redact::redact(&g.extract_scrollback_lines(2)).0.into_owned();
        assert!(!sent.contains(&token) && !sent.contains("AKIAIOSFODNN7EXAMPLE"), "{sent}");
    }

    /// The reader thread takes the lock once per read, so the AI's text can come
    /// between any two bytes of what a program writes.
    #[test]
    fn ai_text_does_not_break_into_a_sequence_of_the_pty() {
        let grid = Arc::new(Mutex::new(Grid::new(40, 4)));
        let (mut parser, mut reply) = (vte::Parser::new(), Vec::new());
        crate::terminal::pty::feed_read(&grid, &mut parser, b"\x1b]2;build do", &mut reply);
        ai_display(&grid, "\r\x1b[2KThinking...\x1b[0m");
        crate::terminal::pty::feed_read(&grid, &mut parser, b"ne\x07", &mut reply);
        let g = grid.lock();
        assert_eq!(g.title, "build done");
        let shown: String = g.display_row(0).iter().filter_map(|c| char::from_u32(c.codepoint)).collect();
        assert_eq!(shown.trim_end_matches('\0'), "Thinking...");
    }

    /// The grid of a pane whose shell marks its prompts with `t0k`.
    fn shell_grid(cols: usize, rows: usize) -> Arc<Mutex<Grid>> {
        let mut grid = Grid::new(cols, rows);
        grid.ai.set_token("t0k");
        Arc::new(Mutex::new(grid))
    }

    /// Runs a repaint request against a program on a real PTY and returns what
    /// it saw: whether SIGWINCH reached it, and the bytes it read, in hex.
    fn repaint_request_as_seen(on_winch: bool) -> (bool, String) {
        // The program reads one line, which the test sends after the request,
        // so a signal or bytes from the request are there by the time it ends.
        // A trap that is due runs before the command that prints the end mark;
        // it writes to the terminal even while the read is being captured.
        let script = "trap 'printf %s%s WIN CHED >/dev/tty' WINCH; stty raw -echo; printf %s%s REA DY; \
                      got=$(head -n 1 | od -An -tx1 | tr -d ' \\n'); printf 'GOT:%s' \"$got\"; printf %s%s :E ND";
        let pty = Pty::spawn_program("/bin/sh", &["sh", "-c", script], &[], (80, 24), (8, 16)).expect("spawn sh");
        let pane = Pane::new(1, shell_grid(80, 24), pty);
        let row = |g: &Grid| g.display_row(0).iter().filter_map(|c| char::from_u32(c.codepoint)).collect::<String>();
        let (tx, rx) = std::sync::mpsc::channel();
        let shown = pane.grid.clone();
        pane.pty.spawn_reader(pane.grid.clone(), move || { let _ = tx.send(row(&shown.lock())); }, |_| {})
            .expect("spawn reader");
        let wait_for = |mark: &str| {
            // Bounds a stalled child; the marks decide the outcome.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                let text = rx.recv_timeout(left).unwrap_or_else(|_| panic!("no {mark} from the program"));
                if text.contains(mark) {
                    return text;
                }
            }
        };
        wait_for("READY");
        pane.grid.lock().ai.repaint_on_winch = on_winch;
        request_prompt_repaint(&pane);
        pane.pty.write(b"Z\n").expect("write to pty");
        let text = wait_for(":END");
        let read = text.split("GOT:").nth(1).and_then(|rest| rest.split(":END").next()).expect("bytes read");
        (text.contains("WINCHED"), read.to_owned())
    }

    #[test]
    fn a_shell_that_repaints_on_winch_gets_the_signal_and_no_bytes() {
        // `5a0a` is the test's own "Z\n".
        assert_eq!(repaint_request_as_seen(true), (true, "5a0a".to_owned()));
    }

    #[test]
    fn a_shell_without_winch_repaint_gets_the_chord_and_no_signal() {
        // ESC [ 24 ; 8 ~ before the test's own "Z\n".
        assert_eq!(repaint_request_as_seen(false), (false, "1b5b32343b387e5a0a".to_owned()));
    }

    #[test]
    fn the_status_takes_the_place_of_the_new_prompt() {
        for on_winch in [true, false] {
            let grid = shell_grid(40, 8);
            grid.lock().feed_local("\x1b]133;A\x07TOP\r\nP> \x1b]778;t0k;prompt\x07\x1b]133;B\x07");
            grid.lock().ai.repaint_on_winch = on_winch;
            let mut ai = ai::PaneState::default();
            clear_for_answer(&grid, &mut ai);
            assert_eq!(ai.prompt_rows, 1, "repaint on winch: {on_winch}");
            assert_eq!(screen(&grid.lock()), Vec::<String>::new());
        }
    }

    /// A prompt of `rows` rows, with the marks of Litty's integration.
    fn tall_prompt(rows: usize) -> String {
        format!("\x1b]133;A\x07{}P> \x1b]778;t0k;prompt\x07\x1b]133;B\x07", "TOP\r\n".repeat(rows - 1))
    }

    #[test]
    fn a_winch_repaint_is_padded_by_more_than_eight_rows() {
        // Litty's own erase stops at eight rows, a shell's repaint does not.
        for (on_winch, rows) in [(true, 9), (false, 8)] {
            let grid = shell_grid(40, 24);
            grid.lock().feed_local(&tall_prompt(10));
            grid.lock().ai.repaint_on_winch = on_winch;
            let mut ai = ai::PaneState::default();
            clear_for_answer(&grid, &mut ai);
            assert_eq!(ai.prompt_rows, rows, "winch: {on_winch}");
        }
    }

    fn cursor_row(grid: &Grid) -> usize {
        grid.cursor_cell_in_view().expect("the cursor in view").1
    }

    /// The rows left below a one-row answer when the prompt is redrawn as
    /// `during` rows between the request (`before` rows) and the answer.
    fn padding_after_redraw(on_winch: bool, before: usize, during: Option<usize>) -> usize {
        // Only the grid is read here; `cat` stands in for the shell.
        let pty = Pty::spawn_program("/bin/cat", &["cat"], &[], (40, 40), (8, 16)).expect("spawn cat");
        let pane = Pane::new(1, shell_grid(40, 40), pty);
        pane.grid.lock().feed_local(&tall_prompt(before));
        pane.grid.lock().ai.repaint_on_winch = on_winch;
        let mut ai = ai::PaneState::default();
        ai.prompt_epoch = pane.grid.lock().prompt_epoch;
        clear_for_answer(&pane.grid, &mut ai);
        if let Some(rows) = during {
            pane.grid.lock().feed_local(&format!("\r\n{}", tall_prompt(rows)));
        }
        let status_row = cursor_row(&pane.grid.lock());
        show_answer(&pane, &ai, "\r\x1b[2KANSWER\r\n".into());
        cursor_row(&pane.grid.lock()) - status_row - 1
    }

    #[test]
    fn the_answer_is_padded_for_the_prompt_the_shell_redrew_during_the_request() {
        assert_eq!(padding_after_redraw(true, 1, Some(2)), 1, "grown");
        assert_eq!(padding_after_redraw(true, 1, Some(10)), 9, "grown past eight rows");
        assert_eq!(padding_after_redraw(true, 3, Some(1)), 0, "shrunk");
        assert_eq!(padding_after_redraw(true, 3, None), 2, "not redrawn");
        assert_eq!(padding_after_redraw(false, 1, Some(2)), 0, "chord shell");
    }

    /// A pane whose program reports, in hex, what it reads up to a line feed.
    struct Listener {
        pane: Pane,
        rows: std::sync::mpsc::Receiver<String>,
    }

    impl Listener {
        fn new() -> Self {
            let script = "stty raw -echo; printf %s%s REA DY; got=$(head -n 1 | od -An -tx1 | tr -d ' \\n'); \
                          printf 'GOT:%s' \"$got\"; printf %s%s :E ND";
            let pty = Pty::spawn_program("/bin/sh", &["sh", "-c", script], &[], (200, 24), (8, 16)).expect("spawn sh");
            let pane = Pane::new(1, shell_grid(200, 24), pty);
            let (tx, rows) = std::sync::mpsc::channel();
            let shown = pane.grid.clone();
            pane.pty.spawn_reader(pane.grid.clone(), move || { let _ = tx.send(screen(&shown.lock()).concat()); }, |_| {})
                .expect("spawn reader");
            let listener = Self { pane, rows };
            listener.wait_for("READY");
            listener
        }

        fn wait_for(&self, mark: &str) -> String {
            // Bounds a stalled child; the marks decide the outcome.
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let text = self.rows.recv_timeout(left).unwrap_or_else(|_| panic!("no {mark} from the program"));
                if text.contains(mark) {
                    return text;
                }
            }
        }

        /// Everything the program was sent, closed by the test's own `Z`.
        fn heard(&self) -> Vec<u8> {
            self.pane.pty.write(b"Z\n").expect("write to pty");
            let text = self.wait_for(":END");
            let hex = text.split("GOT:").nth(1).and_then(|rest| rest.split(":END").next()).expect("bytes read");
            (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex")).collect()
        }
    }

    const CHORD: &[u8] = b"\x1b[24;8~";

    /// A request whose answer has arrived, at a one-row prompt.
    fn answered(pane: &Pane, on_winch: bool) -> ai::PaneState {
        pane.grid.lock().feed_local(&format!("\r\n{}", tall_prompt(1)));
        pane.grid.lock().ai.repaint_on_winch = on_winch;
        let outcome = ai::Outcome {
            session: ai::Session::default(),
            command: Some(("echo hi".into(), false)),
            text: "ANSWER".into(),
            error: false,
            literal: false,
        };
        let mut ai = ai::PaneState::default();
        ai.busy = true;
        ai.prompt_epoch = pane.grid.lock().prompt_epoch;
        ai.result = Some(outcome);
        ai
    }

    /// What the request loop does with a pane whose answer has arrived.
    fn advance(pane: &Pane, ai: &mut ai::PaneState, now: Instant) {
        let (ready, epoch, alt) = {
            let g = pane.grid.lock();
            (g.shell_prompt_ready(), g.prompt_epoch, g.alt_active)
        };
        if ai.repaint_epoch.is_some() {
            finish_repaint_wait(pane, ai, "yo", ready, epoch, alt, now);
        } else if ai.busy {
            draw_answer_or_status(pane, ai, ready, epoch, now);
        }
    }

    fn answer_shown(pane: &Pane) -> bool {
        screen(&pane.grid.lock()).iter().any(|row| row == "ANSWER" || row == "Cancelled")
    }

    #[test]
    fn the_wait_for_a_repaint_that_never_comes_ends_after_its_bound() {
        let shell = Listener::new();
        let mut ai = answered(&shell.pane, false);
        let start = Instant::now();
        assert_eq!(ai.deadline(), None, "no timer without a wait");
        advance(&shell.pane, &mut ai, start);
        assert_eq!(ai.deadline(), Some(start + REPAINT_WAIT));
        ai.enqueue(b"ls\r");
        advance(&shell.pane, &mut ai, start + REPAINT_WAIT - Duration::from_millis(1));
        assert!(ai.busy, "within the bound");
        advance(&shell.pane, &mut ai, start + REPAINT_WAIT);
        assert!(!ai.busy, "at the bound");
        assert_eq!(ai.deadline(), None);
        assert!(!shell.pane.grid.lock().prompt_ready(), "the old mark is not an input line");
        // The prompt comes after all.
        shell.pane.grid.lock().feed_local(&format!("\r\n{}", tall_prompt(1)));
        advance(&shell.pane, &mut ai, start + REPAINT_WAIT * 2);
        assert!(shell.pane.grid.lock().prompt_ready());
        // The suggestion replaces the line (Ctrl+E, Ctrl+U). The queue does not
        // follow: a chord the shell did not take could turn it into another
        // command.
        assert_eq!(shell.heard(), [CHORD, b"\x05\x15echo hi", b"Z\n"].concat());
    }

    fn notice_shown(pane: &Pane) -> bool {
        screen(&pane.grid.lock()).iter().any(|row| row.starts_with("Queued input was discarded"))
    }

    #[test]
    fn a_notice_tells_that_the_queue_was_dropped_after_the_bound() {
        for queued in [false, true] {
            let shell = Listener::new();
            let mut ai = answered(&shell.pane, false);
            let start = Instant::now();
            advance(&shell.pane, &mut ai, start);
            if queued {
                ai.enqueue(b"ls\r");
            }
            advance(&shell.pane, &mut ai, start + REPAINT_WAIT);
            assert_eq!(notice_shown(&shell.pane), queued);
        }
    }

    #[test]
    fn the_queue_follows_the_suggestion_when_the_prompt_comes() {
        let shell = Listener::new();
        let mut ai = answered(&shell.pane, false);
        let start = Instant::now();
        advance(&shell.pane, &mut ai, start);
        ai.enqueue(b" -l");
        shell.pane.grid.lock().feed_local(&format!("\r\n{}", tall_prompt(1)));
        advance(&shell.pane, &mut ai, start);
        assert!(!ai.busy && !notice_shown(&shell.pane));
        assert_eq!(shell.heard(), [CHORD, b"\x05\x15echo hi", b" -l", b"Z\n"].concat());
    }

    /// The reader thread can feed the prompt between the request loop's look at
    /// the grid and the end of the wait.
    #[test]
    fn a_prompt_that_arrives_as_the_bound_passes_is_kept() {
        let shell = Listener::new();
        let mut ai = answered(&shell.pane, false);
        let start = Instant::now();
        advance(&shell.pane, &mut ai, start);
        ai.enqueue(b" -l");
        let seen = shell.pane.grid.lock().prompt_epoch;
        shell.pane.grid.lock().feed_local(&format!("\r\n{}", tall_prompt(1)));
        finish_repaint_wait(&shell.pane, &mut ai, "yo", false, seen, false, start + REPAINT_WAIT);
        assert!(shell.pane.grid.lock().prompt_ready(), "the new prompt's mark was dropped");
        advance(&shell.pane, &mut ai, start + REPAINT_WAIT);
        assert_eq!(shell.heard(), [CHORD, b"\x05\x15echo hi", b" -l", b"Z\n"].concat());
    }

    #[test]
    fn cancel_ends_the_wait_for_a_repaint_at_once() {
        let shell = Listener::new();
        let mut ai = answered(&shell.pane, false);
        advance(&shell.pane, &mut ai, Instant::now());
        ai.enqueue(b"typed before cancel\r");
        ai.cancel_request();
        advance(&shell.pane, &mut ai, Instant::now());
        assert!(!ai.busy);
        // As after a cancel while thinking: no command, no queued input.
        assert_eq!(shell.heard(), [CHORD, b"Z\n"].concat());
    }

    #[test]
    fn an_answer_held_for_a_redraw_is_drawn_after_its_bound() {
        let shell = Listener::new();
        let mut ai = answered(&shell.pane, true);
        // The pane is resized and the shell does not redraw.
        shell.pane.grid.lock().resize(100, 24);
        let start = Instant::now();
        advance(&shell.pane, &mut ai, start);
        advance(&shell.pane, &mut ai, start + REPAINT_WAIT - Duration::from_millis(1));
        assert!(!answer_shown(&shell.pane), "within the bound");
        advance(&shell.pane, &mut ai, start + REPAINT_WAIT);
        assert!(answer_shown(&shell.pane), "at the bound");
        // The redraw asked for after the answer has a bound of its own.
        advance(&shell.pane, &mut ai, start + REPAINT_WAIT * 2 - Duration::from_millis(1));
        assert!(ai.busy);
        advance(&shell.pane, &mut ai, start + REPAINT_WAIT * 2);
        assert!(!ai.busy);
    }

    #[test]
    fn cancel_does_not_hold_the_answer_for_a_redraw() {
        let shell = Listener::new();
        let mut ai = answered(&shell.pane, true);
        shell.pane.grid.lock().resize(100, 24);
        ai.cancel_request();
        advance(&shell.pane, &mut ai, Instant::now());
        assert!(answer_shown(&shell.pane));
    }

    /// A `yo` line entered at a prompt whose shell takes such lines itself.
    fn asked(pane: &Pane, start: Instant) -> ai::PaneState {
        pane.grid.lock().feed_local(&format!("{MEDIATED}\r\n{}yo why", tall_prompt(1)));
        let decision = super::super::keyboard::inspect_enter(&mut pane.grid.lock(), true, "yo");
        let mut ai = ai::PaneState::default();
        ai.busy = true;
        ai.prompt_epoch = decision.epoch;
        ai.authorized = decision.intercept.map(|i| i.query);
        ai.wait_until = Some(start + REPORT_WAIT);
        ai
    }

    /// What the request loop does while the shell has not reported.
    fn look(pane: &Pane, ai: &mut ai::PaneState, now: Instant) {
        let (report, ready, epoch) = {
            let mut g = pane.grid.lock();
            (g.ai.request.take(), g.shell_prompt_ready(), g.prompt_epoch)
        };
        await_report(pane, ai, report, ready, epoch, now);
    }

    fn told_of_no_answer(pane: &Pane) -> bool {
        screen(&pane.grid.lock()).iter().any(|row| row.starts_with("No answer: "))
    }

    #[test]
    fn a_question_the_shell_never_reports_ends_with_a_notice_at_the_next_prompt() {
        let shell = Listener::new();
        let start = Instant::now();
        let mut ai = asked(&shell.pane, start);
        ai.enqueue(b"ls\r");
        // The shell ran the line and is back.
        shell.pane.grid.lock().feed_local(&format!("\r\n\x1b]133;C\x07yo: not found\r\n{}", tall_prompt(1)));
        look(&shell.pane, &mut ai, start + REPORT_WAIT - Duration::from_millis(1));
        assert!(ai.authorized.is_some() && ai.deadline().is_some(), "within the bound");
        look(&shell.pane, &mut ai, start + REPORT_WAIT);
        advance(&shell.pane, &mut ai, start + REPORT_WAIT);
        assert!(told_of_no_answer(&shell.pane));
        shell.pane.grid.lock().feed_local(&format!("\r\n{}", tall_prompt(1)));
        advance(&shell.pane, &mut ai, start + REPORT_WAIT);
        assert!(!ai.busy && ai.session.is_some());
        // The keys held meanwhile are not lost.
        assert_eq!(shell.heard(), [CHORD, b"ls\r", b"Z\n"].concat());
    }

    #[test]
    fn a_question_that_stays_on_the_prompt_or_starts_a_program_holds_no_keys() {
        for (after, repaints) in [("", true), ("\r\n\x1b]133;C\x07working", false), ("\r\n\x1b]133;C\x07\x1b]133;B\x07", false)] {
            let shell = Listener::new();
            let start = Instant::now();
            let mut ai = asked(&shell.pane, start);
            ai.enqueue(b"ls\r");
            shell.pane.grid.lock().feed_local(after);
            look(&shell.pane, &mut ai, start + REPORT_WAIT);
            assert!(!ai.busy && ai.queue.is_empty() && told_of_no_answer(&shell.pane), "{after:?}");
            // A report that comes too late asks nothing.
            shell.pane.grid.lock().feed_local("\x1b]778;t0k;yo;d2h5\x07");
            look(&shell.pane, &mut ai, start + REPORT_WAIT);
            assert!(!ai.busy && ai.submitted.is_none(), "{after:?}");
            let expected = if repaints { [CHORD, b"Z\n"].concat() } else { b"Z\n".to_vec() };
            assert_eq!(shell.heard(), expected, "{after:?}");
        }
    }

    /// Shells show the rest of an older line behind the cursor.
    #[test]
    fn the_shells_report_is_the_question_also_when_the_screen_shows_more() {
        let shell = Listener::new();
        let start = Instant::now();
        let mut ai = asked(&shell.pane, start);
        ai.authorized = Some("why not".into());
        shell.pane.grid.lock().feed_local("\x1b]778;t0k;yo;d2h5\x07");
        look(&shell.pane, &mut ai, start);
        assert_eq!((ai.submitted.as_deref(), ai.busy, ai.deadline()), (Some("why"), true, None));
        shell.heard();
    }

    /// The screen's rows without trailing blanks.
    fn screen(grid: &Grid) -> Vec<String> {
        let mut rows: Vec<String> = (0..grid.rows)
            .map(|row| {
                let cells = grid.display_row(row).iter();
                let text: String = cells.map(|c| char::from_u32(c.codepoint).filter(|&c| c != '\0').unwrap_or(' ')).collect();
                text.trim_end().to_owned()
            })
            .collect();
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        rows
    }

    fn owned(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|&row| row.to_owned()).collect()
    }

    fn installed(name: &str) -> Option<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(name)).find(|path| {
            std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    }

    /// `installed` for a shell a test cannot run without.
    fn find_shell(name: &str) -> Option<std::path::PathBuf> {
        crate::require_shells::or_skip(name, installed(name))
    }

    /// nushell 0.101 does not move up over a row its prompt soft-wrapped into,
    /// so the row padded for it stays blank.
    fn keeps_wrapped_rows() -> bool {
        let version = installed("nu").and_then(|nu| std::process::Command::new(nu).arg("--version").output().ok());
        version.is_some_and(|out| out.stdout.starts_with(b"0.101."))
    }

    /// Runs a direct `yo` request against nushell with Litty's integration and
    /// returns the screen once nushell has repainted its prompt below `answer`;
    /// `None` without nushell.
    fn screen_after_answer_in_nu(prompt: &str, answer: &[&str], before: &[u16], during: &[u16]) -> Option<(Vec<String>, Vec<String>)> {
        let nu = find_shell("nu")?;
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let home = std::env::temp_dir().join(format!("litty-ai-nu-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let autoload = home.join("data/nushell/vendor/autoload");
        let config = home.join("config/nushell");
        std::fs::create_dir_all(&autoload).expect("create autoload dir");
        std::fs::create_dir_all(&config).expect("create config dir");
        std::fs::write(autoload.join("litty.nu"), include_str!("../shell/litty.nu")).expect("write litty.nu");
        std::fs::write(config.join("env.nu"), "").expect("write env.nu");
        let settings = format!(
            "$env.config.show_banner = false\n$env.PROMPT_COMMAND = {{|| \"{prompt}\" }}\n\
             $env.PROMPT_INDICATOR = \"> \"\n$env.PROMPT_COMMAND_RIGHT = {{|| \"\" }}\n"
        );
        std::fs::write(config.join("config.nu"), settings).expect("write config.nu");

        let dir = |name: &str| home.join(name).to_str().expect("utf-8 temp dir").to_owned();
        let (data, configs, cache, own) = (dir("data"), dir("config"), dir("cache"), dir(""));
        let env = [
            ("HOME", own.as_str()),
            ("XDG_CONFIG_HOME", configs.as_str()),
            ("XDG_DATA_HOME", data.as_str()),
            ("XDG_DATA_DIRS", data.as_str()),
            ("XDG_CACHE_HOME", cache.as_str()),
            ("TERM", "xterm-256color"), ("LITTY_PANE_TOKEN", "t0k"),
        ];
        let nu = nu.to_str().expect("utf-8 path to nu");
        let pty = Pty::spawn_program(nu, &["nu"], &env, (60, 24), (8, 16)).expect("spawn nu");
        let pane = Pane::new(1, shell_grid(60, 24), pty);
        let (tx, rx) = std::sync::mpsc::channel();
        pane.pty.spawn_reader(pane.grid.clone(), move || { let _ = tx.send(()); }, |_| {}).expect("spawn reader");
        let wait_for = |what: &str, done: &dyn Fn(&Grid) -> bool| {
            // Bounds a stalled shell; the grid decides the outcome.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !done(&pane.grid.lock()) {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if rx.recv_timeout(left).is_err() {
                    panic!("no {what}; screen: {:#?}", screen(&pane.grid.lock()));
                }
            }
        };

        // The prompt as it shows on an empty line.
        let drawn: Vec<String> = format!("{}> ", prompt.replace("\\n", "\n")).split('\n').map(|l| l.trim_end().to_owned()).collect();
        let shows = |g: &Grid, above: &[String]| g.shell_prompt_ready() && screen(g) == [above, &drawn].concat();
        wait_for("first prompt", &|g| shows(g, &[]));
        pane.pty.write(b"yo question").expect("type the request");
        wait_for("echo", &|g| screen(g).iter().any(|row| row.ends_with("> yo question")));
        // As the Enter interception does for a direct shell.
        pane.pty.write(ai::abort_keys::abort_line(false)).expect("throw the line away");
        let mut typed = drawn.clone();
        if let Some(input) = typed.last_mut() {
            input.push_str(" yo question");
        }
        wait_for("new prompt", &|g| shows(g, &typed));

        let mut ai = ai::PaneState::default();
        // Resizes the pane and waits for the redraw; nushell clears from the
        // row it remembers, so each width is reached before the next one.
        let resize = |cols: u16| {
            let epoch = pane.grid.lock().prompt_epoch;
            pane.grid.lock().resize(cols.into(), 24);
            pane.pty.resize(cols, 24, 8, 16);
            wait_for("redraw after the resize", &|g| g.shell_prompt_ready() && g.prompt_epoch != epoch);
        };
        before.iter().for_each(|&cols| resize(cols));
        ai.prompt_epoch = pane.grid.lock().prompt_epoch;
        clear_for_answer(&pane.grid, &mut ai);
        let status = format!("\r\x1b[2K{}Thinking...\x1b[0m", ai::markdown::BASE);
        ai_display(&pane.grid, &status);
        during.iter().for_each(|&cols| resize(cols));
        ai_display(&pane.grid, &status);
        let thinking = screen(&pane.grid.lock());
        let epoch = pane.grid.lock().prompt_epoch;
        let lines: String = answer.iter().map(|line| format!("{line}\r\n")).collect();
        show_answer(&pane, &ai, format!("\r\x1b[2K{lines}"));
        wait_for("repainted prompt", &|g| g.shell_prompt_ready() && g.prompt_epoch != epoch);
        let shown = screen(&pane.grid.lock());
        drop(pane);
        let _ = std::fs::remove_dir_all(&home);
        Some((thinking, shown))
    }

    #[test]
    fn nushell_repaints_a_one_row_prompt_right_below_the_answer() {
        if let Some((_, shown)) = screen_after_answer_in_nu("P", &["ANSWER1"], &[], &[]) {
            assert_eq!(shown, ["P> yo question", "ANSWER1", "P>"]);
        }
        if let Some((_, shown)) = screen_after_answer_in_nu("P", &["ANSWER1", "ANSWER2", "ANSWER3"], &[], &[]) {
            assert_eq!(shown, ["P> yo question", "ANSWER1", "ANSWER2", "ANSWER3", "P>"]);
        }
    }

    #[test]
    fn nushell_repaints_a_two_row_prompt_right_below_the_answer() {
        if let Some((_, shown)) = screen_after_answer_in_nu("TOP\\nP", &["ANSWER1"], &[], &[]) {
            assert_eq!(shown, ["TOP", "P> yo question", "ANSWER1", "TOP", "P>"]);
        }
        if let Some((_, shown)) = screen_after_answer_in_nu("TOP\\nP", &["ANSWER1", "ANSWER2", "ANSWER3"], &[], &[]) {
            assert_eq!(shown, ["TOP", "P> yo question", "ANSWER1", "ANSWER2", "ANSWER3", "TOP", "P>"]);
        }
    }

    #[test]
    fn nushell_repaints_below_the_answer_after_the_pane_is_narrowed() {
        // 42 columns: one row at 60, two at 30.
        let path = "/home/someone/projects/litty-terminal/srcs";
        assert_eq!(path.len(), 42);
        for answer in [&["ANSWER1"][..], &["ANSWER1", "ANSWER2", "ANSWER3"]] {
            if let Some((thinking, shown)) = screen_after_answer_in_nu(path, answer, &[], &[30]) {
                // The answer takes the status row; nushell's own redraw of the
                // prompt above it differs between versions and stays as it is.
                let above = &thinking[..thinking.len() - 1];
                let wrapped = ["/home/someone/projects/litty-t", "erminal/srcs>"];
                let gap: &[&str] = if keeps_wrapped_rows() { &[""] } else { &[] };
                assert_eq!(shown, [above, &owned(answer), &owned(gap), &owned(&wrapped)].concat());
            }
        }
    }

    #[test]
    fn nushell_leaves_no_gap_after_the_pane_is_widened() {
        let path = "/home/someone/projects/litty-terminal/srcs";
        // Two rows of prompt when the request starts, one when it is answered.
        if let Some((thinking, shown)) = screen_after_answer_in_nu(path, &["ANSWER1"], &[30], &[60]) {
            let above = &thinking[..thinking.len() - 1];
            assert_eq!(shown, [above, &owned(&["ANSWER1", &format!("{path}>")])].concat(), "{thinking:?}");
        }
    }

    #[test]
    fn nushell_keeps_the_answer_below_a_tall_prompt_that_litty_cleared() {
        // A quoted or continued request: Litty moves up eight rows at most.
        let top = ["TOP"; 9];
        let prompt = [&top[..], &["P"]].concat().join("\\n");
        if let Some((_, shown)) = screen_after_answer_in_nu(&prompt, &["ANSWER1"], &[], &[]) {
            let drawn = [&top[..], &["P>"]].concat();
            let typed = [&top[..], &["P> yo question"]].concat();
            assert_eq!(shown, [&typed[..], &["TOP", "ANSWER1"], &drawn].concat());
        }
    }

    /// Lets the request loop run, with the shell redrawing its prompt each time
    /// it is asked to, until the queue is written. Returns the bytes sent and
    /// whether the screen told of discarded input.
    fn sent_after_answer(init: &str, trigger: &str, suggestion: Option<&str>, queue: &[u8]) -> (Vec<u8>, bool) {
        let shell = Listener::new();
        let mut ai = answered(&shell.pane, false);
        shell.pane.grid.lock().feed_local(init);
        if has_marks(queue) {
            shell.pane.grid.lock().feed_local("\x1b[?2004h");
        }
        if let Some(outcome) = &mut ai.result {
            outcome.command = suggestion.map(|command| (command.into(), false));
        }
        ai.enqueue(queue);
        let start = Instant::now();
        advance(&shell.pane, &mut ai, start);
        let mut told = false;
        for _ in 0..3 {
            if !ai.busy {
                break;
            }
            shell.pane.grid.lock().feed_local(&format!("\r\n{}", tall_prompt(1)));
            let (ready, epoch) = {
                let g = shell.pane.grid.lock();
                (g.shell_prompt_ready(), g.prompt_epoch)
            };
            finish_repaint_wait(&shell.pane, &mut ai, trigger, ready, epoch, false, start);
            told |= screen(&shell.pane.grid.lock()).iter().any(|row| row.starts_with("Queued input was discarded"));
        }
        assert!(!ai.busy, "the pane hangs: {queue:?}");
        let mut heard = shell.heard();
        assert!(heard.ends_with(b"Z\n"), "the test's own end mark");
        heard.truncate(heard.len() - 2);
        (heard, told)
    }

    /// A paste has marks only where the shell has bracketed paste on.
    fn has_marks(queue: &[u8]) -> bool {
        queue.windows(PASTE_START.len()).any(|bytes| bytes == PASTE_START)
    }

    /// `command` as Litty puts it on the prompt of a shell that was sent `queue`.
    fn inserted(command: &str, queue: &[u8]) -> Vec<u8> {
        history_insert_payload(command, false, has_marks(queue))
    }

    /// The marks of a paste are keys to a shell that does not have the mode on.
    #[test]
    fn a_queued_paste_with_marks_is_not_sent_where_the_mode_is_off() {
        for (suggestion, expected) in [(None, &b"pwd "[..]), (Some("ls"), b"\x05\x15lspwd ")] {
            let off = format!("{DIRECT}\x1b[?2004l");
            let shell = Listener::new();
            let mut ai = answered(&shell.pane, false);
            shell.pane.grid.lock().feed_local(&off);
            ai.result.as_mut().expect("an answer").command = suggestion.map(|command| (command.into(), false));
            ai.enqueue(b"pwd \x1b[200~a\rb\x1b[201~\r");
            assert!(hold_back_yo_line(&shell.pane, &mut ai, "yo"), "told");
            assert!(!hold_back_yo_line(&shell.pane, &mut ai, "yo"));
            let mut sent = suggestion.map_or_else(Vec::new, |command| inserted(command, b""));
            sent.extend_from_slice(&ai.queue);
            assert_eq!(sent, expected);
        }
    }

    const DIRECT: &str = "\x1b]778;t0k;init;direct\x07";
    const MEDIATED: &str = "\x1b]778;t0k;init\x07";

    #[test]
    fn a_queued_yo_line_that_the_shell_would_run_is_not_entered() {
        // (the shell's report, queued, sent after it, told of discarded input)
        let cases: &[(&str, &[u8], &[u8], bool)] = &[
            (DIRECT, b"yo b\r", b"yo b", false),
            (DIRECT, b"ls\ryo b\rpwd\r", b"ls\ryo b", true),
            (MEDIATED, b" yo b\r", b" yo b", false),
            // Lines that cannot be read from the bytes.
            (DIRECT, b"yi\x7fo b\r", b"yi\x7fo b", false),
            (DIRECT, b"\x1b[200~yo b\x1b[201~\r", b"\x1b[200~yo b\x1b[201~", false),
            (DIRECT, b"\x1b[200~ls\ryo b\x1b[201~\rpwd\r", b"\x1b[200~ls\ryo b\x1b[201~", true),
            (MEDIATED, b"yi\x7fo b\r", b"yi\x7fo b\r", false),
            // Every Enter.
            (DIRECT, b"yo b\n", b"yo b", false),
            (DIRECT, b"yo b\x1b\r", b"yo b", false),
            (DIRECT, b"yo b\x1b[13u", b"yo b", false),
            (DIRECT, b"yo b\x1b[13;2u", b"yo b", false),
            (DIRECT, b"yo b\x1b[57414;5u", b"yo b", false),
            (DIRECT, b"yo b\x1b[27;5;13~", b"yo b", false),
            (DIRECT, b"yo b\x1bOM", b"yo b", false),
            // Bash 5 binds its hook to `\r` alone.
            (MEDIATED, b"yo b\n", b"yo b", false),
            // Lines that are not Litty's.
            (DIRECT, b"ls\r", b"ls\r", false),
            (DIRECT, b"yosemite\recho yo\r", b"yosemite\recho yo\r", false),
            (MEDIATED, b"yo b\rpwd\r", b"yo b\rpwd\r", false),
            // No shell integration: nothing would intercept the user's Enter.
            ("", b"yo b\r", b"yo b\r", false),
        ];
        for &(init, queue, expected, told) in cases {
            let (sent, notice) = sent_after_answer(init, "yo", None, queue);
            let chords = if told { 2 } else { 1 };
            assert_eq!(sent, [&CHORD.repeat(chords), expected].concat(), "{init:?} {:?}", String::from_utf8_lossy(queue));
            assert_eq!(notice, told, "{:?}", String::from_utf8_lossy(queue));
        }
    }

    #[test]
    fn a_queued_query_too_long_for_the_shells_report_is_not_entered() {
        for (length, held) in [(4096, false), (4097, true)] {
            let queue = format!("yo {}\r", "x".repeat(length));
            let sent = (queue.len() - 1, false);
            assert_eq!(entered_yo_line(queue.as_bytes(), "yo", false), held.then_some(sent), "{length}");
        }
    }

    #[test]
    fn a_queued_line_is_read_with_the_trigger_and_the_suggestion_before_it() {
        assert_eq!(sent_after_answer(DIRECT, "ai", None, b"ai b\r").0, [CHORD, b"ai b"].concat());
        assert_eq!(sent_after_answer(DIRECT, "ai", None, b"yo b\r").0, [CHORD, b"yo b\r"].concat());
        assert_eq!(sent_after_answer(DIRECT, "", None, b"yo\x7f\r").0, [CHORD, b"yo\x7f\r"].concat());
    }

    /// The user has not seen the command that an Enter queued earlier would run.
    #[test]
    fn a_queued_enter_does_not_run_the_suggestion() {
        for init in [DIRECT, MEDIATED, ""] {
            for trigger in ["yo", ""] {
                for enter in [&b"\r"[..], b"\n", b"\x1b\r", b"\x1b[13u", b"\x1b[27;5;13~", b"\x1bOM", b"\x0f"] {
                    let shown = String::from_utf8_lossy(enter);
                    let (sent, told) = sent_after_answer(init, trigger, Some("echo hi"), enter);
                    assert_eq!(sent, [CHORD, b"\x05\x15echo hi"].concat(), "{init:?} {shown:?}");
                    assert!(!told, "{init:?} {shown:?}");
                }
            }
        }
        // Text of a line of its own is no part of the command either.
        for queue in [&b"ls\r"[..], b"\r\r", b"\rpwd\r", b"\x1b[200~a\rb\x1b[201~\r", b"\x1b[A\r"] {
            let (sent, told) = sent_after_answer(MEDIATED, "yo", Some("echo hi"), queue);
            let shown = String::from_utf8_lossy(queue);
            assert_eq!(sent, [CHORD, CHORD, &inserted("echo hi", queue)].concat(), "{shown:?}");
            assert!(told, "{shown:?}");
        }
        // Of other keys Litty cannot tell what the shell does at them: the text in
        // front of the first one is added, and no more.
        for key in [&b"\x1b[106;5u"[..], b"\x1b[27;5;106~", b"\x1ba", b"\x1bA", b"\x1b[A", b"\x7f", b"\t", b"\x18\x05", b"\x9b", b"\x1b[200~x"] {
            for behind in [&b""[..], b"rm -rf x\r"] {
                let (sent, told) = sent_after_answer(MEDIATED, "yo", Some("ls"), &[b" -h \xc3\xa9", key, behind].concat());
                let shown = String::from_utf8_lossy(key);
                assert_eq!(sent, [CHORD, CHORD, &inserted("ls", key), b" -h \xc3\xa9"].concat(), "{shown:?}");
                assert!(told, "{shown:?}");
            }
        }
        // Without an Enter it is added, for the user to see; a paste enters nothing.
        for queue in [&b" -h"[..], b"\x1b[200~a\rb\x1b[201~"] {
            let sent = sent_after_answer(MEDIATED, "yo", Some("ls"), queue).0;
            assert_eq!(sent, [CHORD, &inserted("ls", queue), queue].concat());
        }
    }

    #[test]
    fn a_queued_yo_line_is_not_glued_to_the_suggestion() {
        for init in [DIRECT, MEDIATED] {
            for queue in [&b"yo why\r"[..], b"yo why\rpwd\r"] {
                let (sent, told) = sent_after_answer(init, "yo", Some("ls -la"), queue);
                let shown = String::from_utf8_lossy(queue);
                assert_eq!(sent, [CHORD, CHORD, b"\x05\x15ls -la"].concat(), "{init:?} {shown:?}");
                assert!(told, "{init:?} {shown:?}");
            }
        }
        let (sent, told) = sent_after_answer(DIRECT, "yo", Some("ls"), b"\ryo b\rpwd\r");
        assert_eq!(sent, [CHORD, CHORD, b"\x05\x15ls"].concat());
        assert!(told);
    }

    /// The same against the real shells that Litty drops the line for: the
    /// queued line is on the prompt, not run, and the user's Enter takes it.
    fn queued_yo_line_is_not_run(shell: &str, program: &str, args: &[&str], home: &std::path::Path, env: &[(&str, &str)]) {
        let pty = Pty::spawn_program(program, args, env, (200, 24), (8, 16)).expect("spawn the shell");
        let pane = Pane::new(1, shell_grid(200, 24), pty);
        let (tx, rx) = std::sync::mpsc::channel();
        pane.pty.spawn_reader(pane.grid.clone(), move || { let _ = tx.send(()); }, |_| {}).expect("spawn reader");
        let wait_for = |what: &str, done: &dyn Fn(&Grid) -> bool| {
            // Bounds a stalled shell; the grid and the files decide.
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done(&pane.grid.lock()) {
                assert!(Instant::now() < deadline, "{shell}: no {what}; screen: {:#?}", screen(&pane.grid.lock()));
                let _ = rx.recv_timeout(Duration::from_millis(20));
            }
        };
        wait_for("first prompt", &|g| g.ai.available && g.shell_prompt_ready());
        assert!(pane.grid.lock().ai.direct, "{shell}");

        let (ran, done) = (home.join("RAN"), home.join("DONE"));
        let line = format!("yo b; touch {}", ran.display());
        for behind in ["", "pwd\r"] {
            let mut ai = ai::PaneState::default();
            ai.busy = true;
            ai.result = Some(ai::Outcome { session: ai::Session::default(), command: None, text: "ANSWER".into(), error: false, literal: false });
            ai.enqueue(format!("{line}\r{behind}").as_bytes());
            ai.prompt_epoch = pane.grid.lock().prompt_epoch;
            clear_for_answer(&pane.grid, &mut ai);
            let epoch = ai.prompt_epoch;
            draw_answer_or_status(&pane, &mut ai, true, epoch, Instant::now());
            while ai.busy {
                let asked = ai.repaint_epoch.expect("a wait for the repaint");
                wait_for("repainted prompt", &|g| g.shell_prompt_ready() && g.prompt_epoch != asked);
                let epoch = pane.grid.lock().prompt_epoch;
                finish_repaint_wait(&pane, &mut ai, "yo", true, epoch, false, Instant::now());
            }
            wait_for("the queued line", &|g| screen(g).iter().any(|row| row.ends_with(&line)));
            // Until the shell is quiet: a line that was entered has run then, and
            // the abort key below cannot interrupt it.
            while rx.recv_timeout(Duration::from_millis(500)).is_ok() {}
            assert!(!ran.exists(), "{shell}: the queued line ran (behind: {behind:?})");
            // As the user's Enter does.
            let decision = super::super::keyboard::inspect_enter(&mut pane.grid.lock(), false, "yo");
            let epoch = pane.grid.lock().prompt_epoch;
            pane.pty.write(ai::abort_keys::abort_line(false)).expect("throw the line away");
            wait_for("new prompt", &|g| g.shell_prompt_ready() && g.prompt_epoch != epoch);
            // Whatever the shell was sent before has run by now.
            pane.pty.write(format!("touch {}\r", done.display()).as_bytes()).expect("type a command");
            wait_for("the next command", &|_| done.exists());
            assert!(!ran.exists(), "{shell}: the queued line ran (behind: {behind:?})");
            let intercept = decision.intercept.unwrap_or_else(|| panic!("{shell}: not intercepted: {:?}", decision.input));
            assert_eq!(intercept.query, line["yo ".len()..], "{shell}");
            assert!(intercept.direct, "{shell}");
            std::fs::remove_file(&done).expect("remove marker");
            wait_for("its prompt", &|g| g.shell_prompt_ready() && screen(g).last().is_some_and(|row| row.ends_with('>')));
        }
    }

    fn temp_home(name: &str) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!("litty-ai-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("create home");
        home
    }

    #[test]
    fn a_queued_yo_line_is_not_run_by_bash_3() {
        let Some(bash) = find_shell("bash") else { return };
        let version = std::process::Command::new(&bash).arg("--version").output().ok();
        if !version.is_some_and(|out| String::from_utf8_lossy(&out.stdout).contains("version 3.")) {
            eprintln!("bash 3: skipped (not installed)");
            return;
        }
        let home = temp_home("bash3");
        std::fs::write(home.join("litty.bash"), include_str!("../shell/litty.bash")).expect("write litty.bash");
        std::fs::write(home.join("rc"), "PS1='P> '\nsource \"$HOME/litty.bash\"\n").expect("write rc");
        let (own, rc) = (home.to_str().expect("utf-8").to_owned(), home.join("rc").to_str().expect("utf-8").to_owned());
        let args = ["bash", "--noprofile", "--rcfile", rc.as_str(), "-i"];
        queued_yo_line_is_not_run("bash 3", bash.to_str().expect("utf-8"), &args, &home, &[("HOME", &own), ("TERM", "xterm-256color"), ("LITTY_PANE_TOKEN", "t0k")]);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// zsh, Bash or fish at its prompt in a 40-column pane, with Litty's integration
    /// loaded after the lines `rc` of the startup file.
    struct RealShell {
        name: &'static str,
        pane: Pane,
        output: std::sync::mpsc::Receiver<()>,
        home: std::path::PathBuf,
    }

    impl RealShell {
        /// `None` when the shell is not installed.
        fn start(name: &'static str, rc: &str) -> Option<Self> {
            let program = find_shell(name)?;
            static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let home = temp_home(&format!("real-{name}-{unique}"));
            let own = home.to_str().expect("utf-8").to_owned();
            let (file, script, args) = match name {
                "zsh" => (".zshrc", include_str!("../shell/litty-integration.zsh"), vec!["zsh", "-i"]),
                "fish" => (".config/fish/config.fish", include_str!("../shell/litty-integration.fish"), vec!["fish", "-i"]),
                _ => ("rc", include_str!("../shell/litty.bash"), vec!["bash", "--noprofile", "--rcfile", "rc", "-i"]),
            };
            std::fs::write(home.join("script"), script).expect("write the script");
            std::fs::create_dir_all(home.join(file).parent().expect("a directory")).expect("create the config directory");
            let prompt = match name {
                "fish" => "function fish_prompt; echo -n 'P> '; end",
                // The host's prompt hooks can be an array, which tests set as a string.
                "bash" => "unset PROMPT_COMMAND PS0\nPS1='P> '",
                _ => "PS1='P> '",
            };
            std::fs::write(home.join(file), format!("{prompt}\n{rc}\nsource \"$HOME/script\"\n")).expect("write the startup file");
            let rc_path = home.join("rc").to_str().expect("utf-8").to_owned();
            let args: Vec<&str> = args.into_iter().map(|arg| if arg == "rc" { rc_path.as_str() } else { arg }).collect();
            // Inherited ones would lead fish to the host's files.
            let (config, data) = (format!("{own}/.config"), format!("{own}/.local/share"));
            let (cache, state) = (format!("{own}/.cache"), format!("{own}/.local/state"));
            let env = [
                ("HOME", own.as_str()), ("ZDOTDIR", own.as_str()), ("TERM", "xterm-256color"), ("LITTY_PANE_TOKEN", "t0k"),
                ("XDG_CONFIG_HOME", config.as_str()), ("XDG_DATA_HOME", data.as_str()),
                ("XDG_CACHE_HOME", cache.as_str()), ("XDG_STATE_HOME", state.as_str()),
                // Ubuntu's /etc/zsh/zshrc runs `compinit` unless this is set, and
                // that asks a question where a completion directory is writable
                // by others, as on CI's runners: no prompt comes.
                ("skip_global_compinit", "1"),
            ];
            let pty = Pty::spawn_program(program.to_str().expect("utf-8"), &args, &env, (40, 24), (8, 16)).expect("spawn the shell");
            let pane = Pane::new(1, shell_grid(40, 24), pty);
            let (tx, output) = std::sync::mpsc::channel();
            pane.pty.spawn_reader(pane.grid.clone(), move || { let _ = tx.send(()); }, |_| {}).expect("spawn reader");
            let shell = Self { name, pane, output, home };
            shell.wait_for("first prompt", |g| g.shell_prompt_ready());
            shell.quiet();
            Some(shell)
        }

        /// Bounds a stalled shell; the grid decides.
        fn wait_for(&self, what: &str, done: impl Fn(&Grid) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done(&self.pane.grid.lock()) {
                assert!(Instant::now() < deadline, "{}: no {what}; screen: {:#?}", self.name, screen(&self.pane.grid.lock()));
                let _ = self.output.recv_timeout(Duration::from_millis(20));
            }
        }

        /// The shell has drawn what was typed before the next key comes.
        fn quiet(&self) {
            while self.output.recv_timeout(Duration::from_millis(200)).is_ok() {}
        }

        /// Types `keys` as Litty sends them, and lets the shell draw.
        fn send(&self, keys: &[u8]) {
            write_pty(&self.pane, keys);
            self.quiet();
        }

        /// Runs `command` up to the next prompt.
        fn run(&self, command: &str) {
            self.send(command.as_bytes());
            let epoch = self.pane.grid.lock().prompt_epoch;
            write_pty(&self.pane, b"\r");
            self.wait_for("next prompt", |g| g.prompt_ready() && g.prompt_epoch != epoch);
            self.quiet();
        }

        fn at_its_prompt(&self) -> bool {
            self.pane.grid.lock().shell_prompt_ready()
        }
    }

    impl Drop for RealShell {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    /// Types `typed` and Enter at the prompt of a real shell; returns what the
    /// history gets once the shell has started the command.
    fn entered_in(name: &'static str, rc: &str, typed: &[&[u8]]) -> Option<Option<String>> {
        let shell = RealShell::start(name, rc)?;
        for keys in typed {
            shell.send(keys);
        }
        let epoch = {
            let mut g = shell.pane.grid.lock();
            g.note_entered_line();
            g.prompt_epoch
        };
        write_pty(&shell.pane, b"\r");
        shell.wait_for("next prompt", |g| g.shell_prompt_ready() && g.prompt_epoch != epoch && g.ai.entered_line.is_none());
        let entered = shell.pane.grid.lock().ai.entered.take();
        Some(entered)
    }

    /// A widget that shortens the prompt of an entered line has drawn the row
    /// anew by the time the command starts.
    #[test]
    fn the_history_gets_no_part_of_a_line_whose_prompt_was_shortened() {
        let rc = "setopt prompt_subst\nprecmd() { PS1='a long prompt> ' }\n\
                  zle-line-finish() { PS1='> '; zle reset-prompt }\nzle -N zle-line-finish";
        for line in ["true a && true rm -rf old", "true true true true true"] {
            let Some(entered) = entered_in("zsh", rc, &[line.as_bytes()]) else { return };
            assert!(entered.as_deref().is_none_or(|entered| entered == line), "{entered:?}");
        }
    }

    /// The shell's own marks do not hide its prompt, and an entered question
    /// comes from the shell with one new prompt after it.
    #[test]
    fn a_question_is_taken_at_the_prompts_of_real_shells() {
        for name in ["zsh", "bash", "fish"] {
            let Some(shell) = RealShell::start(name, "") else { continue };
            shell.run("true");
            shell.send(b"yo why; echo RAN");
            let decision = super::super::keyboard::inspect_enter(&mut shell.pane.grid.lock(), false, "yo");
            let intercept = decision.intercept.unwrap_or_else(|| panic!("{name}: not taken: {:?}", decision.input));
            assert_eq!(intercept.query, "why; echo RAN", "{name}");
            // Bash before 4 leaves the line to Litty, which throws it away.
            shell.send(if intercept.direct { ai::abort_keys::abort_line(false) } else { b"\r" });
            shell.wait_for("the next prompt", |g| g.shell_prompt_ready() && g.prompt_epoch != decision.epoch);
            let mut g = shell.pane.grid.lock();
            assert_eq!(g.ai.request.take().as_deref().map(str::trim), Some("why; echo RAN"), "{name}");
            // Bash from 4 on first draws the prompt of the abandoned line anew.
            let marks = if name == "bash" && !intercept.direct { 2 } else { 1 };
            assert_eq!(g.prompt_epoch, decision.epoch + marks, "{name}: {:#?}", screen(&g));
        }
    }

    /// Themes that rebuild the prompt behind Litty's hook at each prompt, as
    /// powerlevel10k does: plain, with two rows and a right prompt, with a short
    /// prompt drawn over an entered line, and with one that changes at idle.
    /// The last one's hook is behind Litty's at the first prompt only.
    const LATE_THEMES: [(&str, &str); 5] = [
        ("plain", "theme() { PROMPT='P> ' }"),
        ("tall", "theme() { PROMPT=$'top\\nP> '; RPROMPT='right' }"),
        ("transient", "theme() { PROMPT=$'top\\nP> '; RPROMPT='right' }\n\
          finish() { RPROMPT= PROMPT='> ' redraw }\nredraw() { zle .reset-prompt; zle -R }\n\
          zle -N zle-line-finish finish"),
        ("async", "theme() { PROMPT='wait P> '; exec {fd}</dev/null; zle -F $fd ready }\n\
          ready() { zle -F $1; exec {1}<&-; PROMPT='P> '; zle .reset-prompt; zle -R }"),
        ("hooked later", "theme() { PROMPT='P> ' }\nadd-zsh-hook precmd theme"),
    ];

    /// The startup file for one of them, which Litty's script comes before.
    fn late_theme(lines: &str) -> String {
        if lines.contains("add-zsh-hook") {
            return format!("source \"$HOME/script\"\n{lines}\n");
        }
        format!(
            "source \"$HOME/script\"\n{lines}\nlate() {{ theme; precmd_functions=(${{precmd_functions:#late}} late) }}\n\
             precmd_functions+=(late)\n"
        )
    }

    #[test]
    fn a_question_is_taken_behind_a_theme_that_rebuilds_the_prompt() {
        for (theme, lines, first) in LATE_THEMES.into_iter().flat_map(|(theme, lines)| [(theme, lines, true), (theme, lines, false)]) {
            let Some(shell) = RealShell::start("zsh", &late_theme(lines)) else { return };
            if !first {
                shell.run("echo KEPT");
            }
            shell.send(b"yo why; echo RAN");
            let before = screen(&shell.pane.grid.lock());
            let decision = super::super::keyboard::inspect_enter(&mut shell.pane.grid.lock(), false, "yo");
            let intercept = decision.intercept.unwrap_or_else(|| panic!("{theme}: not taken: {:?} {before:#?}", decision.input));
            assert_eq!(intercept.query, "why; echo RAN", "{theme}");
            shell.send(b"\r");
            shell.wait_for("the next prompt", |g| g.shell_prompt_ready() && g.prompt_epoch != decision.epoch);
            let mut g = shell.pane.grid.lock();
            assert_eq!(g.ai.request.take().as_deref().map(str::trim), Some("why; echo RAN"), "{theme}");
            assert_eq!(g.prompt_epoch, decision.epoch + 1, "{theme}");
            // All that was there, and one new prompt right below.
            let after = screen(&g);
            assert_eq!(after[..before.len()], before[..], "{theme}");
            let tall = if lines.contains("top") { 2 } else { 1 };
            assert_eq!(after.len(), before.len() + tall, "{theme}: {after:#?}");
            assert_eq!(g.prompt_rows_above_cursor(), tall - 1, "{theme}: {after:#?}");
        }
    }

    /// A theme whose handler draws the prompt anew when the test writes to `status`,
    /// as for a Git status that comes late.
    const LATE_STATUS: &str = "theme() { PROMPT='wait P> ' }\nmkfifo $HOME/status\nexec {status_fd}<>$HOME/status\n\
        zle -F $status_fd ready\nready() { local got; read -r got <&$1; PROMPT='P> '; zle .reset-prompt; zle -R }\n";

    impl RealShell {
        /// The theme draws its prompt without marks behind the typed `line`.
        fn draw_over(&self, line: &str) {
            std::fs::write(self.home.join("status"), "\n").expect("send the status");
            self.wait_for("the theme's prompt", |g| screen(g).last().is_some_and(|row| row == format!("P> {line}").trim_end()));
            self.quiet();
        }

        /// Presses Enter as the app does at a line that Litty cannot read, and
        /// waits for the next prompt.
        fn enter_unread(&self, what: &str) {
            {
                let mut g = self.pane.grid.lock();
                assert!(g.shell_prompt_ready() && g.input_mark_stale(), "{what}: {:#?}", screen(&g));
                let decision = super::super::keyboard::inspect_enter(&mut g, false, "yo");
                assert_eq!((decision.input.as_str(), decision.intercept), ("", None), "{what}");
                g.note_entered_line();
            }
            write_pty(&self.pane, b"\r");
            // The entered line gets marks of its own, one more if a widget shortens
            // its prompt. The next one comes behind the report or the command.
            self.wait_for("the next prompt", |g| {
                let over = g.ai.late_question.as_ref().map_or(g.ai.entered_line.is_none(), |(_, epoch)| g.prompt_epoch != *epoch);
                g.shell_prompt_ready() && over
            });
            self.quiet();
        }

        /// The entered line `typed` was taken for what it is: a question once, or
        /// a command for the history. There is one new prompt of `rows` rows, and
        /// `before`, what was on the screen, is still there.
        fn assert_taken(&self, what: &str, typed: &str, before: &[String], rows: usize) {
            let mut g = self.pane.grid.lock();
            let late = g.ai.late_question.take();
            assert_eq!(late.as_ref().map(|(question, _)| question.trim()), typed.strip_prefix("yo "), "{what}");
            // The answer starts at the prompt behind that one.
            assert!(late.as_ref().is_none_or(|(_, epoch)| g.prompt_epoch == epoch + 1), "{what} {typed}: {late:?}, now {}: {:#?}", g.prompt_epoch, screen(&g));
            assert_eq!(g.ai.entered.take().as_deref(), (!typed.starts_with("yo ")).then_some(typed), "{what}");
            assert!(g.ai.request.is_none() && !g.ai.armed, "{what}");
            let after = screen(&g);
            assert_eq!(after[..before.len()], before[..], "{what}");
            assert_eq!(after.len(), before.len() + rows, "{what}: {after:#?}");
        }
    }

    /// The prompt lost its marks behind the last key. The theme's hook runs behind
    /// Litty's or in front of it, in Emacs or vi mode.
    #[test]
    fn a_line_is_taken_that_a_late_status_drew_the_prompt_of_anew() {
        let early = format!("autoload -Uz add-zsh-hook\n{LATE_STATUS}add-zsh-hook precmd theme\n");
        for (what, rc) in [("behind", late_theme(LATE_STATUS)), ("in front", early), ("vi", late_theme(LATE_STATUS) + "bindkey -v\n")] {
            let Some(shell) = RealShell::start("zsh", &rc) else { return };
            for typed in ["yo why; echo RAN", "true a  b", "yo again"] {
                shell.send(typed.as_bytes());
                if what == "vi" {
                    // The command mode's Enter.
                    shell.send(b"\x1b");
                }
                shell.draw_over(typed);
                let before = screen(&shell.pane.grid.lock());
                shell.enter_unread(what);
                shell.assert_taken(what, typed, &before, 1);
            }
            // The answer's prompt lost them as well.
            shell.draw_over("");
            shell.answer(Some("echo hi"), |_| vec![]);
            let g = shell.pane.grid.lock();
            assert_eq!((g.full_prompt_input().as_str(), g.input_mark_stale()), ("echo hi", false), "{what}: {:#?}", screen(&g));
            assert_eq!(screen(&g).iter().filter(|row| row.starts_with("ANSWER")).count(), 1, "{what}");
        }
    }

    /// The same where the handler runs right behind Litty's look at the prompt.
    #[test]
    fn a_line_typed_ahead_is_taken_that_the_theme_drew_the_prompt_of_anew() {
        let theme = LATE_THEMES.iter().find(|(name, _)| *name == "async").expect("the theme").1;
        for typed in ["yo why", "true a"] {
            let Some(shell) = RealShell::start("zsh", &late_theme(theme)) else { return };
            shell.run("mkfifo $HOME/go");
            shell.send(b"read held <$HOME/go\r");
            shell.send(typed.as_bytes());
            std::fs::write(shell.home.join("go"), "\n").expect("release the command");
            shell.wait_for("the theme's prompt", |g| {
                g.input_mark_stale() && screen(g).last().is_some_and(|row| *row == format!("P> {typed}"))
            });
            let before = screen(&shell.pane.grid.lock());
            shell.enter_unread(typed);
            shell.assert_taken(typed, typed, &before, 1);
        }
    }

    /// The entered line is drawn behind a shorter prompt: the history gets the
    /// line, or nothing.
    #[test]
    fn a_line_is_taken_that_a_transient_prompt_is_drawn_for() {
        let finish = "finish() { PROMPT='> ' redraw }\nredraw() { zle .reset-prompt; zle -R }\nzle -N zle-line-finish finish\n";
        let Some(shell) = RealShell::start("zsh", &(late_theme(LATE_STATUS) + finish)) else { return };
        for typed in ["true rm -rf old", "yo why", "true a"] {
            shell.send(typed.as_bytes());
            shell.draw_over(typed);
            shell.enter_unread(typed);
            let mut g = shell.pane.grid.lock();
            assert_eq!(g.ai.late_question.take().as_ref().map(|(question, _)| question.trim()), typed.strip_prefix("yo "));
            assert_eq!(g.ai.entered.take().as_deref(), (!typed.starts_with("yo ")).then_some(typed));
        }
    }

    /// Such an Enter takes no question from the lines of an open quote or heredoc,
    /// nor from the value that `vared` edits.
    #[test]
    fn what_continues_an_unread_line_is_no_question() {
        let Some(shell) = RealShell::start("zsh", &late_theme(LATE_STATUS)) else { return };
        let enter = || {
            let mut g = shell.pane.grid.lock();
            super::super::keyboard::inspect_enter(&mut g, false, "yo");
            g.note_entered_line();
            drop(g);
            shell.send(b"\r");
        };
        for (first, last) in [("print 'a", "b'"), ("cat <<E", "E")] {
            shell.send(first.as_bytes());
            shell.draw_over(first);
            assert!(shell.pane.grid.lock().input_mark_stale());
            enter();
            shell.send(b"yo why");
            std::fs::write(shell.home.join("status"), "\n").expect("send the status");
            shell.quiet();
            enter();
            shell.send(last.as_bytes());
            let epoch = shell.pane.grid.lock().prompt_epoch;
            enter();
            shell.wait_for("the next prompt", |g| g.shell_prompt_ready() && g.prompt_epoch != epoch);
            shell.quiet();
            let mut g = shell.pane.grid.lock();
            assert!(g.ai.late_question.is_none() && g.ai.request.is_none(), "{first}: {:#?}", screen(&g));
            assert_eq!(g.ai.entered.take(), None, "{first}");
        }
        shell.send(b"vared -c value\r");
        shell.send(b"yo why");
        std::fs::write(shell.home.join("status"), "\n").expect("send the status");
        shell.quiet();
        let epoch = shell.pane.grid.lock().prompt_epoch;
        enter();
        shell.wait_for("the next prompt", |g| g.shell_prompt_ready() && g.prompt_epoch != epoch);
        let g = shell.pane.grid.lock();
        assert!(g.ai.late_question.is_none() && g.ai.request.is_none(), "vared: {:#?}", screen(&g));
    }

    /// A theme that keeps the marks at the prompt draws the entered line anew
    /// without them. The line was read at the Enter, so the mark of that time is
    /// good for all that is asked of it when the command starts. From the second
    /// line on the script marks the shortened prompt, so the command is whole.
    #[test]
    fn a_line_read_at_the_enter_stays_read_when_its_prompt_is_shortened() {
        let finish = "zle-line-finish() { PS1='> '; zle .reset-prompt }\nzle -N zle-line-finish\n";
        let edit = "zle-line-init() { [[ $CONTEXT == start ]] || return 0; zle .recursive-edit; local ret=$?; PS1='> '; zle .reset-prompt\n\
            if (( ret )); then zle .send-break; else zle .accept-line; fi }\nzle -N zle-line-init\n";
        for (widget, lines) in [("line-finish", finish), ("line-init", edit)] {
            for (prompt, history, command) in [("$ ", Some("true a"), "true a"), ("$$$ ", None, "ue a"), ("top\\n$ ", None, "")] {
                let rc = format!("source \"$HOME/script\"\nprecmd() {{ PS1=$'{prompt}' }}\n{lines}");
                let Some(shell) = RealShell::start("zsh", &rc) else { return };
                for round in 0..2 {
                    shell.send(b"true a");
                    let epoch = {
                        let mut g = shell.pane.grid.lock();
                        assert_eq!(g.full_prompt_input(), "true a", "{widget} {prompt:?} {round}");
                        g.ai.track = true;
                        g.note_entered_line();
                        g.prompt_epoch
                    };
                    write_pty(&shell.pane, b"\r");
                    shell.wait_for("the next prompt", |g| g.shell_prompt_ready() && g.prompt_epoch != epoch && g.ai.entered_line.is_none());
                    shell.quiet();
                    let mut g = shell.pane.grid.lock();
                    let got = (g.ai.entered.take(), g.ai.command.take());
                    let expected = if round == 0 { (history, command) } else { (Some("true a"), "true a") };
                    assert_eq!((got.0.as_deref(), got.1.as_deref()), (expected.0, Some(expected.1)), "{widget} {prompt:?} {round}: {:#?}", screen(&g));
                }
            }
        }
    }

    /// Keys typed while a command runs do not hide the prompts after the next one.
    #[test]
    fn a_question_is_taken_after_keys_typed_ahead_behind_such_a_theme() {
        for (theme, lines) in LATE_THEMES {
            let Some(shell) = RealShell::start("zsh", &late_theme(lines)) else { return };
            shell.run("mkfifo $HOME/go");
            shell.send(b"read held <$HOME/go\r");
            shell.send(b"ec");
            std::fs::write(shell.home.join("go"), "\n").expect("release the command");
            if theme == "async" {
                // It draws its prompt over the marks, which come back at the next key.
                shell.wait_for("the prompt with the keys", |g| g.shell_prompt_ready() && screen(g).last().is_some_and(|row| row.ends_with("P> ec")));
            } else {
                shell.wait_for("the prompt with the keys", |g| g.shell_prompt_ready() && g.full_prompt_input() == "ec");
            }
            shell.quiet();
            shell.run("ho hi");
            for _ in 0..2 {
                shell.wait_for("a prompt", |g| g.shell_prompt_ready());
                shell.send(b"yo why");
                let decision = super::super::keyboard::inspect_enter(&mut shell.pane.grid.lock(), false, "yo");
                assert_eq!(decision.intercept.map(|i| i.query).as_deref(), Some("why"), "{theme}: {:?}", decision.input);
                shell.send(b"\r");
                shell.wait_for("the next prompt", |g| g.shell_prompt_ready() && g.prompt_epoch == decision.epoch + 1);
                assert_eq!(shell.pane.grid.lock().ai.request.take().as_deref().map(str::trim), Some("why"), "{theme}");
            }
        }
    }

    #[test]
    fn the_history_gets_what_was_entered_behind_a_theme_that_rebuilds_the_prompt() {
        for (theme, lines) in LATE_THEMES {
            for typed in [&["true a  b"][..], &["true a", "b"], &["true one two three four five && true six seven"]] {
                let keys: Vec<&[u8]> = typed.iter().map(|part| part.as_bytes()).collect();
                let Some(entered) = entered_in("zsh", &late_theme(lines), &keys) else { return };
                assert_eq!(entered, Some(typed.concat()), "{theme}");
            }
        }
    }

    /// The same with a prompt that ends in the last of the 40 columns.
    #[test]
    fn a_question_is_taken_behind_a_prompt_that_fills_the_row() {
        for name in ["zsh", "bash", "fish"] {
            let prompt = format!("{}$", "p".repeat(39));
            let rc = if name == "fish" { format!("function fish_prompt; echo -n '{prompt}'; end") } else { format!("PS1='{prompt}'") };
            let Some(shell) = RealShell::start(name, &rc) else { continue };
            assert!(screen(&shell.pane.grid.lock()).contains(&prompt), "{name}");
            shell.send(b"yo why");
            let decision = super::super::keyboard::inspect_enter(&mut shell.pane.grid.lock(), false, "yo");
            let intercept = decision.intercept.unwrap_or_else(|| panic!("{name}: not taken: {:?}", decision.input));
            assert_eq!(intercept.query, "why", "{name}");
            shell.send(if intercept.direct { ai::abort_keys::abort_line(false) } else { b"\r" });
            shell.wait_for("the next prompt", |g| g.shell_prompt_ready() && g.prompt_epoch != decision.epoch);
            let asked = shell.pane.grid.lock().ai.request.take();
            assert_eq!(asked.as_deref().map(str::trim), Some("why"), "{name}");
        }
    }

    /// The integration adds nothing to the user's `psvar`, which prompts test
    /// for being empty.
    #[test]
    fn a_zsh_prompt_with_psvar_looks_as_without_litty() {
        let Some(shell) = RealShell::start("zsh", "PS1='%(1v.X(%1v).)P> '") else { return };
        let row = screen(&shell.pane.grid.lock()).last().cloned();
        assert_eq!(row.as_deref(), Some("P>"));
    }

    /// A widget that sets the user's prompt variables, and an option that
    /// changes how arrays are read, leave the prompt the shell's own.
    #[test]
    fn a_zsh_prompt_drawn_anew_is_still_the_shells() {
        let Some(shell) = RealShell::start("zsh", "w() { psvar=(a b); zle reset-prompt }\nzle -N w\nbindkey '^G' w") else { return };
        shell.send(b"yo a\x07");
        let redrawn = shell.at_its_prompt();
        let shell = RealShell::start("zsh", "").expect("zsh");
        shell.run("setopt ksh_arrays");
        assert_eq!((redrawn, shell.at_its_prompt()), (true, true), "(redrawn, ksh_arrays)");
    }

    /// What a command prints is not read as input at the prompt, whatever the
    /// command is and whatever the user did to the hooks.
    #[test]
    fn a_line_entered_in_bash_ends_the_prompt() {
        for change in ["", "PROMPT_COMMAND=\"$PROMPT_COMMAND; true\"", "trap - DEBUG", "trap 'true' DEBUG", "unset PROMPT_COMMAND"] {
            let Some(shell) = RealShell::start("bash", "") else { return };
            if !change.is_empty() {
                shell.run(change);
            }
            for enter in [b"\r", b"\n"] {
                shell.send(b"(echo WAITING; read x)");
                write_pty(&shell.pane, enter);
                shell.wait_for("output", |g| screen(g).last().is_some_and(|row| row == "WAITING"));
                shell.quiet();
                assert!(!shell.at_its_prompt(), "{change:?} {enter:?}");
                shell.run("");
            }
            // At most the first prompt after the change is without the assistant.
            assert!(shell.at_its_prompt() || change.starts_with("unset"), "{change:?}");
        }
    }

    /// The same for lines that were typed while another command still ran.
    #[test]
    fn a_line_typed_ahead_in_bash_ends_the_prompt() {
        let Some(shell) = RealShell::start("bash", "") else { return };
        // A listing of completions is no entered line.
        shell.send(b"echo $HO\t\t");
        assert!(shell.at_its_prompt());
        shell.send(b"\x15");
        let go = shell.home.join("GO");
        shell.send(b"while ! test -e GO; do sleep 0.05; done");
        // A short relative name keeps the line on one row.
        shell.send(b"\x01cd; \x05\r");
        write_pty(&shell.pane, b"true\r(echo WAITING; read x)\r");
        std::fs::write(go, "").expect("let the shell go on");
        shell.wait_for("output", |g| screen(g).last().is_some_and(|row| row == "WAITING"));
        shell.quiet();
        assert!(!shell.at_its_prompt());
        shell.run("");
        assert!(shell.at_its_prompt());
    }

    /// Several lines sent at once, and one right after another.
    #[test]
    fn each_of_several_lines_ends_its_prompt_in_bash() {
        let waiting = "(echo WAITING; read x)\r";
        for writes in [vec![format!("true\r{waiting}")], vec![format!("true\rtrue\r{waiting}")], vec!["true\r".into(), waiting.into()]] {
            let Some(shell) = RealShell::start("bash", "") else { return };
            for keys in &writes {
                write_pty(&shell.pane, keys.as_bytes());
            }
            shell.wait_for("output", |g| screen(g).last().is_some_and(|row| row == "WAITING"));
            shell.quiet();
            assert!(!shell.at_its_prompt(), "{writes:?}");
            shell.run("");
            assert!(shell.at_its_prompt(), "{writes:?}");
        }
    }

    impl RealShell {
        /// Asks as an Enter on a `yo` line does, and lets the request loop draw an
        /// answer with `suggestion`. `queue` is typed while the request runs.
        /// Fails if the shell does not redraw its prompt each time.
        fn ask(&self, suggestion: Option<&str>, queue: impl FnOnce(&Grid) -> Vec<u8>) {
            self.send(b"yo why");
            let decision = super::super::keyboard::inspect_enter(&mut self.pane.grid.lock(), false, "yo");
            let direct = decision.intercept.expect("a question").direct;
            write_pty(&self.pane, if direct { ai::abort_keys::abort_line(false) } else { b"\r" });
            self.wait_for("prompt for the answer", |g| g.shell_prompt_ready() && g.prompt_epoch != decision.epoch);
            self.quiet();
            self.answer(suggestion, queue);
        }

        /// Draws an answer at the prompt behind a question.
        fn answer(&self, suggestion: Option<&str>, queue: impl FnOnce(&Grid) -> Vec<u8>) {
            let mut ai = ai::PaneState::default();
            ai.busy = true;
            let command = suggestion.map(|command| (command.into(), false));
            ai.result = Some(ai::Outcome { session: ai::Session::default(), command, text: "ANSWER".into(), error: false, literal: false });
            ai.enqueue(&queue(&self.pane.grid.lock()));
            ai.prompt_epoch = self.pane.grid.lock().prompt_epoch;
            clear_for_answer(&self.pane.grid, &mut ai);
            let epoch = ai.prompt_epoch;
            draw_answer_or_status(&self.pane, &mut ai, true, epoch, Instant::now());
            while ai.busy {
                let asked = ai.repaint_epoch.expect("a wait for the repaint");
                self.wait_for("repainted prompt", |g| g.shell_prompt_ready() && g.prompt_epoch != asked);
                let epoch = self.pane.grid.lock().prompt_epoch;
                finish_repaint_wait(&self.pane, &mut ai, "yo", true, epoch, false, Instant::now());
            }
            self.quiet();
        }
    }

    /// A program has read a line before: each question is answered at once, and
    /// what was typed meanwhile is on the prompt.
    #[test]
    fn questions_are_answered_after_a_command_that_read_a_line() {
        let Some(shell) = RealShell::start("bash", "") else { return };
        shell.send(b"read x\r");
        shell.send(b"answer\r");
        for round in 0..3 {
            shell.ask(None, |_| b"echo kept".to_vec());
            let g = shell.pane.grid.lock();
            assert_eq!(screen(&g).last().map(String::as_str), Some("P> echo kept"), "{round}: {:#?}", screen(&g));
            drop(g);
            shell.send(b"\x15");
        }
    }

    /// The version of the installed Bash, such as 302 for 3.2.
    fn bash_version() -> Option<u32> {
        let out = std::process::Command::new(find_shell("bash")?).args(["-c", "echo $(( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] ))"]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }

    /// Bracketed paste is on at a prompt only if Readline turned it on, whatever
    /// a program left behind.
    #[test]
    fn bracketed_paste_is_as_bash_has_it() {
        let Some(version) = bash_version() else { return };
        for (rc, on) in [("", version >= 501), ("bind 'set enable-bracketed-paste on' 2>/dev/null", version >= 404), ("bind 'set enable-bracketed-paste off' 2>/dev/null", false)] {
            let shell = RealShell::start("bash", rc).expect("bash");
            shell.run("printf '\\033[?2004h'");
            assert_eq!(shell.pane.grid.lock().modes.bracketed_paste, on, "{rc:?} in {version}");
            shell.run("printf '\\033[?2004l'");
            assert_eq!(shell.pane.grid.lock().modes.bracketed_paste, on, "{rc:?} in {version}");
        }
    }

    /// Lines of a suggestion, and of a paste that waited behind it, are run by
    /// the user's Enter only.
    #[test]
    fn several_lines_put_on_a_bash_prompt_are_not_run() {
        for marks in [false, true] {
            for suggestion in [Some("touch A\ntouch B\ntouch C"), Some("ls"), None] {
                let Some(shell) = RealShell::start("bash", "") else { return };
                shell.run("cd");
                shell.run("printf '\\033[?2004h'");
                // Also a paste made before the mode was known to be off. Without a
                // suggestion an unmarked paste is typed input, which runs.
                let paste = |g: &Grid| match suggestion {
                    None if !marks && !g.modes.bracketed_paste => Vec::new(),
                    _ => crate::paste::paste_payload("touch D\ntouch E\ntouch F", marks || g.modes.bracketed_paste),
                };
                shell.ask(suggestion, paste);
                let made: Vec<_> = "ABCDEF".chars().filter(|name| shell.home.join(name.to_string()).exists()).collect();
                assert!(made.is_empty(), "{suggestion:?} {marks}: ran {made:?}: {:#?}", screen(&shell.pane.grid.lock()));
            }
        }
    }

    #[test]
    fn every_way_to_enter_a_line_is_known() {
        for bytes in [&b"\r"[..], b"\n", b"\x0f", b"ls\r", b"\x1b\r", b"\x1bOM", b"\x1b[13u", b"\x1b[27;5;13~", b"\x05\x15a\nb"] {
            assert!(first_line_end(bytes).is_some(), "{:?}", String::from_utf8_lossy(bytes));
        }
        for (bytes, end) in [(&b"ls\r"[..], 3), (b"ls\x1b[13;2u", 9), (b"ls\rpwd\r", 3), (b"\x0f\r", 1)] {
            assert_eq!(first_line_end(bytes), Some(end), "{:?}", String::from_utf8_lossy(bytes));
        }
        for bytes in [&b""[..], b"ls", CHORD, b"\x1b[24;7~", b"\x03", b"\t", b"\x1b[A", b"\x1b[13;1:3u", b"\x1b[200~ls\x1b[201~"] {
            assert!(first_line_end(bytes).is_none(), "{:?}", String::from_utf8_lossy(bytes));
        }
    }

    #[test]
    fn the_history_gets_what_was_entered_in_real_shells() {
        let long = "true one two three four five && true six seven";
        for (shell, rc) in [("zsh", ""), ("zsh", "RPROMPT='12:34:56'"), ("zsh", "RPROMPT='on main'; ZLE_RPROMPT_INDENT=0"), ("bash", "")] {
            for (typed, expected) in [
                (vec![&b"true a  b"[..]], "true a  b"),
                (vec![long.as_bytes(), b"\x1b[D\x1b[D\x1b[D"], long),
                // Long enough to push a right prompt out, then short again.
                (vec![b"true aaaaaaaaaaaaaaaaaaaaaaaaaa", b"\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f"], "true aa"),
            ] {
                let Some(entered) = entered_in(shell, rc, &typed) else { continue };
                // Rather none than a wrong one, where blanks were drawn over the rest.
                let undecided = !rc.is_empty() && expected == "true aa" && entered.is_none();
                assert!(undecided || entered.as_deref() == Some(expected), "{shell} {rc:?}: {entered:?}, not {expected:?}");
            }
            // The first line waits for a second one.
            let entered = entered_in(shell, rc, &[b"true 'a\r", b"b'"]);
            assert!(entered.is_none_or(|e| e.is_none()), "{shell} {rc:?}");
        }
    }

    /// Writes a nushell home with Litty's integration and `settings`, and returns
    /// its environment.
    fn nushell_home(home: &std::path::Path, settings: &str) -> Vec<(&'static str, String)> {
        let _ = std::fs::remove_dir_all(home);
        let autoload = home.join("data/nushell/vendor/autoload");
        let config = home.join("config/nushell");
        std::fs::create_dir_all(&autoload).expect("create autoload dir");
        std::fs::create_dir_all(&config).expect("create config dir");
        std::fs::write(autoload.join("litty.nu"), include_str!("../shell/litty.nu")).expect("write litty.nu");
        std::fs::write(config.join("env.nu"), "").expect("write env.nu");
        std::fs::write(config.join("config.nu"), format!("$env.config.show_banner = false\n$env.PROMPT_COMMAND_RIGHT = {{|| \"\" }}\n{settings}")).expect("write config.nu");
        let dir = |name: &str| home.join(name).to_str().expect("utf-8 temp dir").to_owned();
        vec![
            ("HOME", dir("")),
            ("XDG_CONFIG_HOME", dir("config")),
            ("XDG_DATA_HOME", dir("data")),
            ("XDG_DATA_DIRS", dir("data")),
            ("XDG_CACHE_HOME", dir("cache")),
            ("TERM", "xterm-256color".into()),
            ("LITTY_PANE_TOKEN", "t0k".into()),
        ]
    }

    #[derive(Clone, Copy, Default, PartialEq, Debug)]
    enum Before { #[default] Typing, ViNormal, Resize, Answer, OpenQuote }

    /// Types a `yo` line at nushell's prompt and presses Enter as Litty does:
    /// the line is taken over with the exact query and never run.
    #[test]
    fn a_typed_yo_line_is_intercepted_by_nushell_with_any_prompt_indicator() {
        let Some(nu) = find_shell("nu") else { return };
        let nu = nu.to_str().expect("utf-8 path to nu");
        let vi = "$env.config.edit_mode = 'vi'\n";
        let long = "w".repeat(90);
        let cases: &[(&str, String, &str, Before)] = &[
            ("default", String::new(), "", Before::Typing),
            ("empty", "$env.PROMPT_INDICATOR = \"\"".into(), "", Before::Typing),
            ("coloured", "$env.PROMPT_INDICATOR = $\"(ansi red)❯ (ansi reset)\"".into(), "", Before::Typing),
            ("closure", "$env.PROMPT_INDICATOR = {|| \"=> \" }".into(), "", Before::Typing),
            ("vi insert", vi.into(), "", Before::Typing),
            ("vi normal", vi.into(), "", Before::ViNormal),
            ("own vi indicators", format!("{vi}$env.PROMPT_INDICATOR_VI_INSERT = \"I}} \"\n$env.PROMPT_INDICATOR_VI_NORMAL = {{|| \"NORMAL}} \" }}"), "", Before::ViNormal),
            ("two rows", "$env.PROMPT_COMMAND = {|| \"TOP\\nP\" }".into(), "", Before::Typing),
            ("wrapped", String::new(), &long, Before::Typing),
            ("resized", String::new(), "", Before::Resize),
            ("after an answer", String::new(), "", Before::Answer),
            ("after an open quote", String::new(), "", Before::OpenQuote),
            ("own hook", "$env.config.hooks.pre_prompt = {|| $env.OWN = 'kept' }".into(), "", Before::Typing),
        ];
        let mut failed = Vec::new();
        for (name, settings, tail, before) in cases {
            let home = temp_home("nu-indicator");
            let settings = format!("$env.PROMPT_COMMAND = {{|| \"P\" }}\n{settings}\n");
            let env = nushell_home(&home, &settings);
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let pty = Pty::spawn_program(nu, &["nu"], &env, (60, 24), (8, 16)).expect("spawn nu");
            let pane = Pane::new(1, shell_grid(60, 24), pty);
            let (tx, rx) = std::sync::mpsc::channel();
            pane.pty.spawn_reader(pane.grid.clone(), move || { let _ = tx.send(()); }, |_| {}).expect("spawn reader");
            let wait_for = |what: &str, done: &dyn Fn(&Grid) -> bool| {
                // Bounds a stalled shell; the grid and the files decide.
                let deadline = Instant::now() + Duration::from_secs(20);
                while !done(&pane.grid.lock()) {
                    assert!(Instant::now() < deadline, "{name}: no {what}; screen: {:#?}", screen(&pane.grid.lock()));
                    let _ = rx.recv_timeout(Duration::from_millis(20));
                }
            };
            let quiet = || while rx.recv_timeout(Duration::from_millis(300)).is_ok() {};
            let write = |bytes: &[u8]| pane.pty.write(bytes).expect("write to nu");
            wait_for("first prompt", &|g| g.ai.available && g.shell_prompt_ready());
            quiet();
            // A short relative name keeps the line on one row.
            let epoch = pane.grid.lock().prompt_epoch;
            write(b"cd ~\r");
            wait_for("prompt at home", &|g| g.shell_prompt_ready() && g.prompt_epoch != epoch && g.last_exit.is_some());
            quiet();
            if *before == Before::OpenQuote {
                let epoch = pane.grid.lock().prompt_epoch;
                write(b"print 'first\r");
                quiet();
                write(b"yo why");
                quiet();
                let continued = super::super::keyboard::inspect_enter(&mut pane.grid.lock(), false, "yo");
                if continued.intercept.is_some() {
                    failed.push(format!("{name}: a continued line was taken: {:?}", continued.input));
                }
                write(b"\x03");
                wait_for("the next prompt", &|g| g.shell_prompt_ready() && g.prompt_epoch != epoch);
                quiet();
            }
            if *before == Before::Resize {
                let epoch = pane.grid.lock().prompt_epoch;
                pane.grid.lock().resize(50, 24);
                pane.pty.resize(50, 24, 8, 16);
                wait_for("redraw", &|g| g.shell_prompt_ready() && g.prompt_epoch != epoch);
            }
            if *before == Before::Answer {
                let mut ai = ai::PaneState::default();
                clear_for_answer(&pane.grid, &mut ai);
                let epoch = pane.grid.lock().prompt_epoch;
                show_answer(&pane, &ai, "\r\x1b[2KANSWER\r\n".into());
                wait_for("repainted prompt", &|g| g.shell_prompt_ready() && g.prompt_epoch != epoch);
                quiet();
            }
            let line = format!("yo why; touch RAN{}{tail}", if tail.is_empty() { "" } else { " " });
            write(line.as_bytes());
            quiet();
            if *before == Before::ViNormal {
                write(b"\x1b");
                quiet();
            }
            let decision = super::super::keyboard::inspect_enter(&mut pane.grid.lock(), false, "yo");
            let query = decision.intercept.map(|i| i.query);
            let epoch = pane.grid.lock().prompt_epoch;
            write(if query.is_some() { ai::abort_keys::abort_line(false) } else { b"\r" });
            wait_for("the next prompt", &|g| g.shell_prompt_ready() && g.prompt_epoch != epoch);
            quiet();
            let ran = home.join("RAN").exists();
            if ran || query.as_deref() != Some(&line["yo ".len()..]) {
                failed.push(format!("{name}: read {:?}, query {query:?}, ran {ran}", decision.input));
            }
            drop(pane);
            let _ = std::fs::remove_dir_all(&home);
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    #[test]
    fn a_queued_yo_line_is_not_run_by_nushell() {
        let Some(nu) = find_shell("nu") else { return };
        let home = temp_home("nu-queue");
        let env = nushell_home(&home, "$env.PROMPT_COMMAND = {|| \"P\" }\n$env.PROMPT_INDICATOR = \"> \"\n");
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        queued_yo_line_is_not_run("nushell", nu.to_str().expect("utf-8"), &["nu"], &home, &env);
        let _ = std::fs::remove_dir_all(&home);
    }
}
