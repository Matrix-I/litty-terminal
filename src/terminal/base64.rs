//! Base64 decoding for what programs send: inline images and OSC payloads.

/// Standard base64. Padding is optional and `=` is skipped wherever it is, as
/// are spaces and line breaks; any other byte outside the alphabet rejects the
/// whole input. Bits left over after the last full byte are dropped.
pub(crate) fn decode(s: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for &b in s {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn decodes_with_or_without_padding_and_skips_white_space() {
        for (input, want) in [
            (&b""[..], &b""[..]),
            (b"aGVsbG8=", b"hello"),
            (b"aGVsbG8", b"hello"),
            (b"aGVs\r\nbG8 =", b"hello"),
            // `=` is not checked for its place or count.
            (b"=aG=Vs=bG8===", b"hello"),
            // A lone last character and nonzero left-over bits are dropped.
            (b"YWJjZ", b"abc"),
            (b"YR", b"a"),
            (b"+/+/", &[0xfb, 0xff, 0xbf]),
        ] {
            assert_eq!(decode(input).as_deref(), Some(want), "{}", input.escape_ascii());
        }
    }

    #[test]
    fn a_byte_outside_the_alphabet_rejects_the_whole_input() {
        for input in [&b"a$"[..], b"aGVs\tbG8", b"aGVsbG8\0", b"-_-_", b"aGVsbG8\xff"] {
            assert_eq!(decode(input), None, "{}", input.escape_ascii());
        }
    }
}
