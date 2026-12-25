//! The keys that throw away the line a shell is editing, without submitting it.
//! `tests/yo_shells.rs` compiles this file too and sends them to real shells.

/// `by_chord`: the shell's script asks for Litty's private chord, because its
/// own Ctrl+C opens no new prompt (fish).
pub fn abort_line(by_chord: bool) -> &'static [u8] {
    if by_chord { b"\x1b[24;7~" } else { b"\x03" }
}
