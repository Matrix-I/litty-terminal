//! The naga front half of `custom-shader`, shared by both backends: parse and
//! validate the GLSL that `postfx` wraps around a user shader, naming errors
//! by their line in the user's file.

use naga::front::glsl;
use naga::valid::{Capabilities, ModuleInfo, ValidationFlags, Validator};
use naga::{Module, ShaderStage, Span};
use std::ops::Range;

/// `user` is the range of lines of `src` (1-based) that come from the user's
/// file; errors elsewhere are in the wrapper.
pub(crate) fn parse(src: &str, stage: ShaderStage, user: Range<u32>) -> Result<(Module, ModuleInfo), String> {
    let at = |span: Span| {
        if !span.is_defined() {
            return String::new();
        }
        let line = span.location(src).line_number;
        if user.contains(&line) {
            format!("line {}: ", line - user.start + 1)
        } else {
            "in the code litty adds: ".to_string()
        }
    };
    let module = glsl::Frontend::default().parse(&glsl::Options::from(stage), src).map_err(|e| {
        e.errors.iter().map(|e| format!("{}{}", at(e.meta), e.kind)).collect::<Vec<_>>().join("; ")
    })?;
    // Push constants (`layout(push_constant)`) are naga's "immediates".
    let info = Validator::new(ValidationFlags::all(), Capabilities::IMMEDIATES).validate(&module).map_err(|e| {
        // The first span is the whole function and the top message only says
        // that it is invalid: the last span and the causes name the mistake.
        let span = e.spans().last().map_or_else(Span::default, |(span, _)| *span);
        let mut message = e.as_inner().to_string();
        let mut cause = std::error::Error::source(e.as_inner());
        while let Some(c) = cause {
            message = format!("{message}: {c}");
            cause = c.source();
        }
        format!("{}{}", at(span), without_handles(&message))
    })?;
    Ok((module, info))
}

/// `message` without naga's arena handles (`[24]`, `Some([19])`), which mean
/// nothing to the author of the shader.
fn without_handles(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some((at, open, close)) =
        [(" [", "]"), (" Some([", "])")].into_iter().filter_map(|(open, close)| Some((rest.find(open)?, open, close))).min()
    {
        let (before, after) = (&rest[..at], &rest[at + open.len()..]);
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        match after[digits..].strip_prefix(close).filter(|_| digits > 0) {
            Some(tail) => {
                out.push_str(before.strip_suffix(" of").or_else(|| before.strip_suffix(" in")).unwrap_or(before));
                rest = tail;
            }
            None => {
                out.push_str(&rest[..at + open.len()]);
                rest = after;
            }
        }
    }
    out + rest
}

/// 1-based lines of `src` that hold the user's shader: between `postfx`'s
/// markers (each on a line of its own), else all of them.
pub(crate) fn user_lines(src: &str) -> Range<u32> {
    use crate::render::postfx::{USER_END, USER_START};
    let line_of = |at: usize| src[..at].matches('\n').count() as u32 + 1;
    match (src.find(USER_START), src.find(USER_END)) {
        (Some(start), Some(end)) => line_of(start) + 1..line_of(end),
        (Some(start), None) => line_of(start) + 1..u32::MAX,
        _ => 1..u32::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nagas_handles_are_left_out_of_messages() {
        for (from, to) in [
            ("Function [0] 'mainImage' is invalid: Expression [30] is invalid", "Function 'mainImage' is invalid: Expression is invalid"),
            ("The type of [24] doesn't match the type stored in [22]", "The type doesn't match the type stored"),
            (
                "The `return` expression Some([19]) does not match the declared return type Some([1])",
                "The `return` expression does not match the declared return type",
            ),
            ("Expected [ or [x] here, float[3]", "Expected [ or [x] here, float[3]"),
            ("Value Some([2]) then [3] kept: a [b] Some([c])", "Value then kept: a [b] Some([c])"),
        ] {
            assert_eq!(without_handles(from), to);
        }
    }

    #[test]
    fn user_lines_are_between_the_markers() {
        use crate::render::postfx::{USER_END, USER_START};
        assert_eq!(user_lines("no marker"), 1..u32::MAX);
        assert_eq!(user_lines(&format!("a\nb\n{USER_START}\nuser\nmore\n{USER_END}\nmain")), 4..6);
    }
}
