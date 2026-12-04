//! Newline-delimited reading with a per-line size limit.

use tokio::io::{AsyncBufRead, AsyncBufReadExt};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Line {
    /// A complete line, without the trailing `\n`.
    Complete(Vec<u8>),
    /// End of stream before any byte of a new line.
    Eof,
}

/// Errors while reading a line from herdr.
#[derive(Debug, thiserror::Error)]
pub enum LineError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// The line exceeded the size limit (bytes).
    #[error("line longer than {0} bytes")]
    TooLong(usize),
    /// The stream ended in the middle of a line.
    #[error("stream ended in the middle of a line")]
    Truncated,
}

/// Reads one `\n`-terminated line of at most `max` bytes (excluding the newline).
pub(crate) async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max: usize,
) -> Result<Line, LineError> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(Line::Eof)
            } else {
                Err(LineError::Truncated)
            };
        }
        match available.iter().position(|&b| b == b'\n') {
            Some(newline) => {
                if line.len() + newline > max {
                    return Err(LineError::TooLong(max));
                }
                line.extend_from_slice(&available[..newline]);
                reader.consume(newline + 1);
                return Ok(Line::Complete(line));
            }
            None => {
                let n = available.len();
                if line.len() + n > max {
                    return Err(LineError::TooLong(max));
                }
                line.extend_from_slice(available);
                reader.consume(n);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn splits_lines_and_reports_eof() {
        let mut r = BufReader::with_capacity(4, &b"ab\ncdefgh\n"[..]);
        assert_eq!(
            read_line(&mut r, 16).await.unwrap(),
            Line::Complete(b"ab".to_vec())
        );
        assert_eq!(
            read_line(&mut r, 16).await.unwrap(),
            Line::Complete(b"cdefgh".to_vec())
        );
        assert_eq!(read_line(&mut r, 16).await.unwrap(), Line::Eof);
    }

    #[tokio::test]
    async fn enforces_limit_and_detects_truncation() {
        let mut r = BufReader::new(&b"abcdef\n"[..]);
        assert!(matches!(
            read_line(&mut r, 3).await,
            Err(LineError::TooLong(3))
        ));
        let mut r = BufReader::new(&b"abc"[..]);
        assert!(matches!(
            read_line(&mut r, 16).await,
            Err(LineError::Truncated)
        ));
    }

    #[tokio::test]
    async fn line_of_max_bytes_is_complete_and_one_more_is_too_long() {
        let max = 8;
        let mut exact = vec![b'a'; max];
        exact.push(b'\n');
        let mut r = BufReader::new(&exact[..]);
        assert_eq!(
            read_line(&mut r, max).await.unwrap(),
            Line::Complete(vec![b'a'; max])
        );

        let mut over = vec![b'a'; max + 1];
        over.push(b'\n');
        let mut r = BufReader::new(&over[..]);
        assert!(matches!(
            read_line(&mut r, max).await,
            Err(LineError::TooLong(n)) if n == max
        ));
    }

    #[tokio::test]
    async fn empty_line_is_complete_then_eof() {
        let mut r = BufReader::new(&b"\n"[..]);
        assert_eq!(
            read_line(&mut r, 16).await.unwrap(),
            Line::Complete(Vec::new())
        );
        assert_eq!(read_line(&mut r, 16).await.unwrap(), Line::Eof);
    }

    #[tokio::test]
    async fn chunked_line_of_max_bytes_is_complete() {
        let max = 8;
        let mut body = vec![b'b'; max];
        body.push(b'\n');
        let mut r = BufReader::with_capacity(4, &body[..]);
        assert_eq!(
            read_line(&mut r, max).await.unwrap(),
            Line::Complete(vec![b'b'; max])
        );
    }
}
