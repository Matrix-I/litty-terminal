//! Bridges grid AI requests to the async `ai` module and back.

use super::state::State;
use super::terminal_io::write_pty;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::ai;
use crate::{next_id, Waker};

use parking_lot::Mutex;

use crate::terminal::grid::Grid;
use crate::paste::history_insert_payload;
use crate::tab::Pane;

/// Feed trusted, locally generated UI bytes without ever writing to the PTY under lock.
pub(super) fn ai_display(grid: &Arc<Mutex<Grid>>, bytes: &str) {
    grid.lock().feed_local(bytes);
}

/// Asks the shell for a new prompt below the text Litty drew: with SIGWINCH
/// where its script asks for that, else with the private key chord.
fn request_prompt_repaint(pane: &Pane) {
    // Read on its own line: the guard must not be held by `write_pty`.
    let on_winch = pane.grid.lock().ai.repaint_on_winch;
    if on_winch {
        pane.pty.resignal_winch();
    } else {
        write_pty(pane, b"\x1b[24;8~");
    }
}

/// Makes room at the shell's new prompt for what Litty draws there, and notes
/// by how many rows the answer has to be padded.
fn clear_for_answer(grid: &Arc<Mutex<Grid>>, ai: &mut ai::PaneState) {
    if let Some(query) = ai.display_query.take() {
        // A shell that repaints on SIGWINCH moves up over its prompt's upper
        // rows and clears from there, so that many rows must follow the answer.
        // The chord shells need none. Read before anything moves the cursor.
        ai.prompt_rows = {
            let g = grid.lock();
            if g.ai.repaint_on_winch { g.prompt_rows_above_cursor().min(8) } else { 0 }
        };
        ai_display(grid, &format!("\r\x1b[2K{}\r\n", ai::markdown::clean(&query)));
    } else {
        // The typed line is already above this prompt: drop the whole
        // (possibly multi-line) prompt so the status takes its place.
        let rows = grid.lock().prompt_rows_above_cursor().min(8);
        ai.prompt_rows = rows;
        let up = if rows > 0 { format!("\x1b[{rows}A") } else { String::new() };
        ai_display(grid, &format!("{up}\r\x1b[J"));
    }
}

/// Draws the answer and asks the shell for its prompt below it.
fn show_answer(pane: &Pane, ai: &ai::PaneState, mut text: String) {
    text.push_str(&"\r\n".repeat(ai.prompt_rows));
    ai_display(&pane.grid, &text);
    request_prompt_repaint(pane);
}

pub(super) fn handle_ai_requests(s: &mut State, waker: &Waker) {
    // Iteration does not allocate on ordinary PTY wakeups or idle frames.
    for tab in &mut s.tabs {
        for pane in &mut tab.panes {
            let Some(ai) = s.ai.get_mut(&pane.id) else {
                continue;
            };
            let (request, actual, ready, epoch, exit, alt) = {
                let mut g = pane.grid.lock();
                (
                    g.ai.request.take(),
                    g.ai.command.take(),
                    g.prompt_ready(),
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
                let mut g = pane.grid.lock();
                g.ai.armed = false;
                g.ai.track = false;
                continue;
            }
            if let Some(actual) = actual {
                ai.executed = Some(actual.clone());
                if let Some(session) = &mut ai.session {
                    session.record_execution(&actual);
                }
                ai.awaiting =
                    ai.suggestion.take().is_some_and(|(_, pending)| pending) || ai.awaiting;
            }
            if let Some(q) = request {
                if ai
                    .authorized
                    .as_ref()
                    .is_some_and(|expected| expected.trim() == q.trim())
                {
                    ai.submitted = ai.authorized.take();
                    ai.waiting_since = Some(std::time::Instant::now());
                } else {
                    ai.authorized = None;
                    ai.busy = false;
                    ai.queue.clear();
                }
            }
            if let Some(repaint) = ai.repaint_epoch {
                if ready && epoch != repaint && !alt {
                    ai.repaint_epoch = None;
                    ai.prompt_epoch = epoch;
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
                continue;
            }
            if ai.awaiting && !ai.busy && ready && epoch != ai.prompt_epoch && !alt {
                let output = pane.grid.lock().extract_scrollback_lines(200);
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
            if ai.busy && ready && !alt && ai.authorized.is_none() && ai.submitted.is_none() {
                if let Some(outcome) = &mut ai.result {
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
                    show_answer(pane, ai, text);
                } else if !ai.status.is_empty() {
                    ai_display(
                        &pane.grid,
                        &format!("\r\x1b[2K{}{}\x1b[0m", ai::markdown::BASE, ai.status),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::pty::Pty;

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
        let pane = Pane::new(1, Arc::new(Mutex::new(Grid::new(80, 24))), pty);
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
    fn the_answer_is_padded_by_the_prompt_rows_only_for_a_winch_repaint() {
        for (on_winch, rows) in [(true, 1), (false, 0)] {
            let grid = Arc::new(Mutex::new(Grid::new(40, 8)));
            grid.lock().feed_local("\x1b]133;A\x07TOP\r\nP> \x1b]133;B\x07");
            grid.lock().ai.repaint_on_winch = on_winch;
            let mut ai = ai::PaneState::default();
            ai.display_query = Some("yo q".into());
            clear_for_answer(&grid, &mut ai);
            assert_eq!(ai.prompt_rows, rows, "repaint on winch: {on_winch}");
            assert_eq!(screen(&grid.lock()), ["TOP", "yo q"]);
        }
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

    fn installed(name: &str) -> Option<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(name)).find(|path| {
            std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    }

    /// Runs a direct `yo` request against nushell with Litty's integration and
    /// returns the screen once nushell has repainted its prompt below `answer`;
    /// `None` without nushell.
    fn screen_after_answer_in_nu(prompt: &str, answer: &[&str]) -> Option<Vec<String>> {
        let Some(nu) = installed("nu") else {
            eprintln!("nu: skipped (not installed)");
            return None;
        };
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
            ("TERM", "xterm-256color"),
        ];
        let nu = nu.to_str().expect("utf-8 path to nu");
        let pty = Pty::spawn_program(nu, &["nu"], &env, (60, 24), (8, 16)).expect("spawn nu");
        let pane = Pane::new(1, Arc::new(Mutex::new(Grid::new(60, 24))), pty);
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
        let shows = |g: &Grid, above: &[String]| g.prompt_ready() && screen(g) == [above, &drawn].concat();
        wait_for("first prompt", &|g| shows(g, &[]));
        pane.pty.write(b"yo question").expect("type the request");
        wait_for("echo", &|g| screen(g).iter().any(|row| row.ends_with("> yo question")));
        // As the Enter interception does for a direct shell.
        pane.pty.write(b"\x05\x15\r").expect("submit an empty line");
        wait_for("new prompt", &|g| shows(g, &drawn));

        let mut ai = ai::PaneState::default();
        ai.display_query = Some("yo question".into());
        clear_for_answer(&pane.grid, &mut ai);
        let epoch = pane.grid.lock().prompt_epoch;
        let lines: String = answer.iter().map(|line| format!("{line}\r\n")).collect();
        show_answer(&pane, &ai, format!("\r\x1b[2K{lines}"));
        wait_for("repainted prompt", &|g| g.prompt_ready() && g.prompt_epoch != epoch);
        let shown = screen(&pane.grid.lock());
        drop(pane);
        let _ = std::fs::remove_dir_all(&home);
        Some(shown)
    }

    #[test]
    fn nushell_repaints_a_one_row_prompt_right_below_the_answer() {
        if let Some(shown) = screen_after_answer_in_nu("P", &["ANSWER1"]) {
            assert_eq!(shown, ["P>", "yo question", "ANSWER1", "P>"]);
        }
        if let Some(shown) = screen_after_answer_in_nu("P", &["ANSWER1", "ANSWER2", "ANSWER3"]) {
            assert_eq!(shown, ["P>", "yo question", "ANSWER1", "ANSWER2", "ANSWER3", "P>"]);
        }
    }

    #[test]
    fn nushell_repaints_a_two_row_prompt_right_below_the_answer() {
        if let Some(shown) = screen_after_answer_in_nu("TOP\\nP", &["ANSWER1"]) {
            assert_eq!(shown, ["TOP", "P>", "TOP", "yo question", "ANSWER1", "TOP", "P>"]);
        }
        if let Some(shown) = screen_after_answer_in_nu("TOP\\nP", &["ANSWER1", "ANSWER2", "ANSWER3"]) {
            assert_eq!(shown, ["TOP", "P>", "TOP", "yo question", "ANSWER1", "ANSWER2", "ANSWER3", "TOP", "P>"]);
        }
    }
}
