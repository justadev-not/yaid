//! Bounded console input and literal argument parsing.
use super::{ARGS, LINE};
use yaid_common::syscall::{self, Errno, Result};
// Read a single bounded line, discard the remainder of an oversized line.
pub fn read_line(out: &mut [u8]) -> Result<Option<usize>> {
    let mut n = 0;
    let mut overflow = false;
    loop {
        let mut b = [0u8; 1];
        match syscall::read_raw(0, &mut b) {
            Ok(0) if n == 0 && !overflow => return Ok(None),
            Ok(0) => break,
            Ok(_) if b[0] == b'\n' => break,
            Ok(_) if b[0] == b'\r' => {}
            Ok(_) => {
                if n < out.len() {
                    out[n] = b[0];
                    n += 1;
                } else {
                    overflow = true;
                }
            }
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }
    if overflow {
        Err(Errno::E2BIG)
    } else {
        Ok(Some(n))
    }
}
// Tokenize into a second bounded NUL-terminated buffer. Quotes are literal
// grouping, with backslash escaping the next byte. No hidden shell behavior.
pub fn tokenize(
    input: &[u8],
    out: &mut [u8; LINE + 1],
    ranges: &mut [(usize, usize); ARGS],
) -> Result<usize> {
    let mut i = 0;
    let mut n = 0;
    let mut argc = 0;
    while i < input.len() {
        while i < input.len() && input[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == input.len() {
            break;
        }
        if argc == ARGS {
            return Err(Errno::E2BIG);
        }
        let start = n;
        let mut quote = 0u8;
        while i < input.len() {
            let mut b = input[i];
            if quote == 0 && b.is_ascii_whitespace() {
                break;
            }
            i += 1;
            if b == 0 {
                return Err(Errno::EINVAL);
            }
            if b == b'\\' && quote != b'\'' {
                b = *input.get(i).ok_or(Errno::EINVAL)?;
                i += 1;
                if quote == b'"' {
                    b = match b {
                        b'n' => b'\n',
                        b't' => b'\t',
                        other => other,
                    };
                }
            } else if b == quote {
                quote = 0;
                continue;
            } else if quote == 0 && matches!(b, b'\'' | b'"') {
                quote = b;
                continue;
            }
            if b == 0 || n >= LINE {
                return Err(Errno::EINVAL);
            }
            out[n] = b;
            n += 1;
        }
        if quote != 0 || n > LINE {
            return Err(Errno::EINVAL);
        }
        out[n] = 0;
        n += 1;
        ranges[argc] = (start, n);
        argc += 1;
    }
    Ok(argc)
}
