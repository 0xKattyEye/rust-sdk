use std::{
    pin::Pin,
    sync::Arc,
    task::{Poll, ready},
    time::Duration,
};

use bytes::Bytes;
use futures::{Stream, StreamExt, stream::BoxStream};
use sse_stream::{Error as SseError, Sse};
use thiserror::Error;

use crate::model::ServerJsonRpcMessage;

pub type BoxedSseResponse = BoxStream<'static, Result<Sse, SseError>>;

/// Maximum raw size of one SSE event accepted from a remote server.
pub(crate) const DEFAULT_MAX_SSE_EVENT_SIZE: usize = 16 * 1024 * 1024;

#[derive(Debug, Error)]
enum BoundedSseStreamError {
    #[error(transparent)]
    Source(Box<dyn std::error::Error + Send + Sync>),
    #[error("SSE event exceeded the maximum size of {max_size} bytes")]
    EventTooLarge { max_size: usize },
}

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_CR: u64 = 0x0d0d_0d0d_0d0d_0d0d;
const SWAR_LF: u64 = 0x0a0a_0a0a_0a0a_0a0a;

#[inline(always)]
fn swar_cr_or_lf_mask(word: u64) -> u64 {
    let x = word ^ SWAR_CR;
    let y = word ^ SWAR_LF;
    ((x.wrapping_sub(SWAR_LO) & !x) | (y.wrapping_sub(SWAR_LO) & !y)) & SWAR_HI
}

/// Finds the byte offset of the first `\r` or `\n` in `bytes`, scanning 32 bytes
/// per iteration in safe Rust via 64-bit SWAR.
#[inline]
fn find_cr_or_lf(mut bytes: &[u8]) -> Option<usize> {
    let base = bytes;
    while bytes.len() >= 32 {
        let m0 = swar_cr_or_lf_mask(u64::from_le_bytes(
            bytes[0..8].try_into().expect("slice has >= 32 bytes"),
        ));
        let m1 = swar_cr_or_lf_mask(u64::from_le_bytes(
            bytes[8..16].try_into().expect("slice has >= 32 bytes"),
        ));
        let m2 = swar_cr_or_lf_mask(u64::from_le_bytes(
            bytes[16..24].try_into().expect("slice has >= 32 bytes"),
        ));
        let m3 = swar_cr_or_lf_mask(u64::from_le_bytes(
            bytes[24..32].try_into().expect("slice has >= 32 bytes"),
        ));
        if (m0 | m1 | m2 | m3) != 0 {
            let off = if m0 != 0 {
                (m0.trailing_zeros() >> 3) as usize
            } else if m1 != 0 {
                8 + (m1.trailing_zeros() >> 3) as usize
            } else if m2 != 0 {
                16 + (m2.trailing_zeros() >> 3) as usize
            } else {
                24 + (m3.trailing_zeros() >> 3) as usize
            };
            return Some(base.len() - bytes.len() + off);
        }
        bytes = &bytes[32..];
    }
    while bytes.len() >= 8 {
        let m = swar_cr_or_lf_mask(u64::from_le_bytes(
            bytes[..8].try_into().expect("slice has >= 8 bytes"),
        ));
        if m != 0 {
            return Some(base.len() - bytes.len() + (m.trailing_zeros() >> 3) as usize);
        }
        bytes = &bytes[8..];
    }
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\r' || b == b'\n' {
            return Some(base.len() - bytes.len() + i);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineMode {
    Prefix,
    DataValue,
    EventValue,
    IdValue,
    RetryValue,
    Comment,
    Ignored,
}

#[derive(Debug, Clone, Copy, Default)]
struct Utf8Carry {
    bytes: [u8; 4],
    len: u8,
}

#[inline(always)]
fn set_lossy_utf8(slot: &mut Option<String>, value: &[u8]) {
    match std::str::from_utf8(value) {
        Ok(s) => match slot {
            Some(existing) => {
                existing.clear();
                existing.push_str(s);
            }
            None => *slot = Some(String::from(s)),
        },
        Err(_) => {
            let lossy = String::from_utf8_lossy(value);
            match slot {
                Some(existing) => {
                    existing.clear();
                    existing.push_str(&lossy);
                }
                None => *slot = Some(lossy.into_owned()),
            }
        }
    }
}

#[inline(always)]
fn push_str_exact(buf: &mut String, s: &str) {
    if s.is_empty() {
        return;
    }
    if buf.is_empty() && buf.capacity() == 0 {
        *buf = String::from(s);
    } else {
        buf.push_str(s);
    }
}

#[inline(always)]
fn push_char_exact(buf: &mut String, ch: char) {
    if buf.is_empty() && buf.capacity() == 0 {
        let mut s = String::with_capacity(ch.len_utf8());
        s.push(ch);
        *buf = s;
    } else {
        buf.push(ch);
    }
}

/// Streams `bytes` into `buf` with WHATWG-compatible UTF-8 lossy replacement,
/// preserving 0..=3 trailing incomplete UTF-8 bytes in `carry` across chunks.
#[inline]
fn decode_utf8_streaming(buf: &mut String, carry: &mut Utf8Carry, mut bytes: &[u8]) {
    loop {
        if carry.len > 0 {
            let c_len = carry.len as usize;
            let mut tmp = [0u8; 4];
            tmp[..c_len].copy_from_slice(&carry.bytes[..c_len]);
            let take = (4 - c_len).min(bytes.len());
            tmp[c_len..c_len + take].copy_from_slice(&bytes[..take]);
            let filled = c_len + take;

            match std::str::from_utf8(&tmp[..filled]) {
                Ok(s) => {
                    push_str_exact(buf, s);
                    carry.len = 0;
                    bytes = &bytes[take..];
                    continue;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if let Some(err_len) = e.error_len() {
                        if valid > 0 {
                            // `tmp[..valid]` was the incomplete carry prefix; emit one
                            // replacement char and re-process from the start of `bytes`.
                            debug_assert_eq!(valid, c_len);
                            push_char_exact(buf, '\u{FFFD}');
                            carry.len = 0;
                            continue;
                        }
                        push_char_exact(buf, '\u{FFFD}');
                        if err_len >= c_len {
                            carry.len = 0;
                            bytes = &bytes[err_len - c_len..];
                        } else {
                            let rem = filled - err_len;
                            carry.bytes[..rem].copy_from_slice(&tmp[err_len..filled]);
                            carry.len = rem as u8;
                            bytes = &bytes[take..];
                        }
                        continue;
                    } else {
                        debug_assert_eq!(valid, 0);
                        carry.bytes[..filled].copy_from_slice(&tmp[..filled]);
                        carry.len = filled as u8;
                        return;
                    }
                }
            }
        }

        if bytes.is_empty() {
            return;
        }

        match std::str::from_utf8(bytes) {
            Ok(s) => {
                push_str_exact(buf, s);
                return;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                if valid > 0 {
                    let s = std::str::from_utf8(&bytes[..valid])
                        .expect("valid_up_to prefix is valid UTF-8");
                    push_str_exact(buf, s);
                }
                if let Some(err_len) = e.error_len() {
                    push_char_exact(buf, '\u{FFFD}');
                    bytes = &bytes[valid + err_len..];
                } else {
                    let rem = &bytes[valid..];
                    debug_assert!(rem.len() <= 3);
                    carry.bytes[..rem.len()].copy_from_slice(rem);
                    carry.len = rem.len() as u8;
                    return;
                }
            }
        }
    }
}

#[inline]
fn flush_utf8_carry(buf: &mut String, carry: &mut Utf8Carry) {
    if carry.len > 0 {
        push_char_exact(buf, '\u{FFFD}');
        carry.len = 0;
    }
}

#[derive(Debug)]
struct SseParser {
    max_size: usize,
    retained_size: usize,
    line_raw_len: usize,
    mode: LineMode,
    prefix: [u8; 6],
    prefix_len: u8,
    first_line: bool,
    previous_was_cr: bool,
    strip_leading_space: bool,
    id_tainted: bool,
    retry_acc: u64,
    retry_valid: bool,
    utf8_carry: Utf8Carry,
    has_fields: bool,
    has_data: bool,
    data_buf: String,
    event: Option<String>,
    event_buf: String,
    id: Option<String>,
    id_buf: String,
    retry: Option<u64>,
}

enum ParseOutcome {
    Event(Sse, usize),
    NeedMore(usize),
}

impl SseParser {
    fn new(max_size: usize) -> Self {
        Self {
            max_size,
            retained_size: 0,
            line_raw_len: 0,
            mode: LineMode::Prefix,
            prefix: [0u8; 6],
            prefix_len: 0,
            first_line: true,
            previous_was_cr: false,
            strip_leading_space: false,
            id_tainted: false,
            retry_acc: 0,
            retry_valid: false,
            utf8_carry: Utf8Carry::default(),
            has_fields: false,
            has_data: false,
            data_buf: String::new(),
            event: None,
            event_buf: String::new(),
            id: None,
            id_buf: String::new(),
            retry: None,
        }
    }

    #[inline]
    fn charge_bytes(&self, len: usize) -> Result<(), BoundedSseStreamError> {
        if self
            .retained_size
            .saturating_add(self.line_raw_len)
            .saturating_add(len)
            > self.max_size
        {
            return Err(BoundedSseStreamError::EventTooLarge {
                max_size: self.max_size,
            });
        }
        Ok(())
    }

    /// Classifies the accumulated `self.prefix[..self.prefix_len]` (when `!self.first_line`)
    /// once a colon is present or once it diverges from all known field prefixes.
    /// Returns `true` if `self.mode` changed out of `LineMode::Prefix`.
    #[inline]
    fn try_classify_prefix(&mut self) -> bool {
        let len = self.prefix_len as usize;
        let buf = &self.prefix[..len];

        if let Some(colon) = buf.iter().position(|&b| b == b':') {
            let name = &buf[..colon];
            self.mode = match name {
                b"" => LineMode::Comment,
                b"data" => {
                    self.has_fields = true;
                    if self.has_data {
                        self.data_buf.push('\n');
                    } else {
                        self.has_data = true;
                    }
                    self.strip_leading_space = true;
                    LineMode::DataValue
                }
                b"event" => {
                    self.has_fields = true;
                    self.event_buf.clear();
                    self.strip_leading_space = true;
                    LineMode::EventValue
                }
                b"id" => {
                    self.id_tainted = false;
                    self.id_buf.clear();
                    self.strip_leading_space = true;
                    LineMode::IdValue
                }
                b"retry" => {
                    self.retry_acc = 0;
                    self.retry_valid = true;
                    self.strip_leading_space = true;
                    LineMode::RetryValue
                }
                _ => LineMode::Ignored,
            };
            self.prefix_len = 0;
            return true;
        }

        let could_match_known = matches!(
            buf,
            [] | [b':']
                | [b'd']
                | [b'd', b'a']
                | [b'd', b'a', b't']
                | [b'd', b'a', b't', b'a']
                | [b'e']
                | [b'e', b'v']
                | [b'e', b'v', b'e']
                | [b'e', b'v', b'e', b'n']
                | [b'e', b'v', b'e', b'n', b't']
                | [b'i']
                | [b'i', b'd']
                | [b'r']
                | [b'r', b'e']
                | [b'r', b'e', b't']
                | [b'r', b'e', b't', b'r']
                | [b'r', b'e', b't', b'r', b'y']
        );
        if !could_match_known {
            self.mode = LineMode::Ignored;
            self.prefix_len = 0;
            return true;
        }
        false
    }

    #[inline]
    fn dispatch_event(&mut self) -> Option<Sse> {
        self.retained_size = 0;
        if !self.has_fields {
            return None;
        }
        self.has_fields = false;
        let data = if self.has_data {
            self.has_data = false;
            Some(std::mem::take(&mut self.data_buf))
        } else {
            None
        };
        Some(Sse {
            event: self.event.take(),
            data,
            id: self.id.take(),
            retry: self.retry.take(),
        })
    }

    /// Processes one more byte slice inside an already-classified non-Prefix line mode.
    #[inline]
    fn feed_mode_bytes(&mut self, mut bytes: &[u8]) -> Result<(), BoundedSseStreamError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.strip_leading_space {
            self.strip_leading_space = false;
            if bytes[0] == b' ' {
                self.charge_bytes(1)?;
                self.line_raw_len = self.line_raw_len.saturating_add(1);
                bytes = &bytes[1..];
                if bytes.is_empty() {
                    return Ok(());
                }
            }
        }

        self.charge_bytes(bytes.len())?;
        self.line_raw_len = self.line_raw_len.saturating_add(bytes.len());

        match self.mode {
            LineMode::DataValue => {
                decode_utf8_streaming(&mut self.data_buf, &mut self.utf8_carry, bytes);
            }
            LineMode::EventValue => {
                decode_utf8_streaming(&mut self.event_buf, &mut self.utf8_carry, bytes);
            }
            LineMode::IdValue => {
                if bytes.contains(&0) {
                    self.id_tainted = true;
                    self.utf8_carry.len = 0;
                    self.mode = LineMode::Ignored;
                } else {
                    decode_utf8_streaming(&mut self.id_buf, &mut self.utf8_carry, bytes);
                }
            }
            LineMode::RetryValue => {
                for &b in bytes {
                    if !b.is_ascii_digit() {
                        self.retry_valid = false;
                        self.mode = LineMode::Ignored;
                        break;
                    }
                    match self
                        .retry_acc
                        .checked_mul(10)
                        .and_then(|v| v.checked_add((b - b'0') as u64))
                    {
                        Some(v) => self.retry_acc = v,
                        None => {
                            self.retry_valid = false;
                            self.mode = LineMode::Ignored;
                            break;
                        }
                    }
                }
            }
            LineMode::Comment | LineMode::Ignored => {}
            LineMode::Prefix => unreachable!("feed_mode_bytes called in Prefix mode"),
        }
        Ok(())
    }

    /// Completes a complete line in `LineMode::Prefix` given `self.prefix[..p_len]`
    /// followed by `tail_before_nl`, where `self.first_line` has already been resolved
    /// (so `self.prefix` contains no BOM).
    #[inline]
    fn finish_prefix_line(
        &mut self,
        tail_before_nl: &[u8],
        total_raw_len: usize,
    ) -> Result<(), BoundedSseStreamError> {
        let p_len = self.prefix_len as usize;
        self.prefix_len = 0;

        // Fast path: no split prefix buffered from a previous chunk.
        if p_len == 0 {
            if tail_before_nl.is_empty() {
                return Ok(());
            }
            if tail_before_nl[0] == b':' {
                return Ok(());
            }
            self.retained_size = self
                .retained_size
                .saturating_add(total_raw_len)
                .saturating_add(1);
            if self.retained_size > self.max_size {
                return Err(BoundedSseStreamError::EventTooLarge {
                    max_size: self.max_size,
                });
            }
            let head_len = tail_before_nl.len().min(6);
            if let Some(colon) = tail_before_nl[..head_len].iter().position(|&b| b == b':') {
                let name = &tail_before_nl[..colon];
                let after_colon = &tail_before_nl[colon + 1..];
                let value = after_colon.strip_prefix(b" ").unwrap_or(after_colon);
                self.apply_field(name, value);
            } else {
                self.apply_bare_field(tail_before_nl);
            }
            return Ok(());
        }

        // Split-prefix path: combine `self.prefix[..p_len]` (at most 5 bytes of a known
        // field name) with enough bytes from `tail_before_nl` to locate `:` or line end.
        let mut head = [0u8; 6];
        head[..p_len].copy_from_slice(&self.prefix[..p_len]);
        let copy_tail = tail_before_nl.len().min(6 - p_len);
        head[p_len..p_len + copy_tail].copy_from_slice(&tail_before_nl[..copy_tail]);
        let combined = &head[..p_len + copy_tail];

        if combined.is_empty() {
            return Ok(());
        }
        if combined[0] == b':' {
            return Ok(());
        }

        self.retained_size = self
            .retained_size
            .saturating_add(total_raw_len)
            .saturating_add(1);
        if self.retained_size > self.max_size {
            return Err(BoundedSseStreamError::EventTooLarge {
                max_size: self.max_size,
            });
        }

        if let Some(colon) = combined.iter().position(|&b| b == b':') {
            let name = &combined[..colon];
            let after_colon = if colon + 1 > p_len {
                &tail_before_nl[colon + 1 - p_len..]
            } else {
                // Colon was already inside `self.prefix`, so value starts at `tail_before_nl[0..]`.
                tail_before_nl
            };
            let value = after_colon.strip_prefix(b" ").unwrap_or(after_colon);
            self.apply_field(name, value);
        } else {
            self.apply_bare_field(combined);
        }
        Ok(())
    }

    #[inline]
    fn apply_field(&mut self, name: &[u8], value: &[u8]) {
        match name {
            b"data" => {
                self.has_fields = true;
                if self.has_data {
                    self.data_buf.push('\n');
                } else {
                    self.has_data = true;
                }
                match std::str::from_utf8(value) {
                    Ok(s) => push_str_exact(&mut self.data_buf, s),
                    Err(_) => {
                        decode_utf8_streaming(&mut self.data_buf, &mut self.utf8_carry, value);
                        flush_utf8_carry(&mut self.data_buf, &mut self.utf8_carry);
                    }
                }
            }
            b"event" => {
                self.has_fields = true;
                set_lossy_utf8(&mut self.event, value);
            }
            b"id" if !value.contains(&0) => {
                set_lossy_utf8(&mut self.id, value);
            }
            b"retry" => {
                if let Some(ms) = parse_ascii_u64(value) {
                    self.retry = Some(ms);
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn apply_bare_field(&mut self, name: &[u8]) {
        match name {
            b"data" => {
                self.has_fields = true;
                if self.has_data {
                    self.data_buf.push('\n');
                } else {
                    self.has_data = true;
                }
            }
            b"event" => {
                self.has_fields = true;
                set_lossy_utf8(&mut self.event, b"");
            }
            b"id" => {
                self.has_fields = true;
                set_lossy_utf8(&mut self.id, b"");
            }
            _ => {}
        }
    }

    /// Completes the current line at a `\r` or `\n` terminator.
    #[inline]
    fn finish_line(&mut self, tail_before_nl: &[u8]) -> Result<Option<Sse>, BoundedSseStreamError> {
        self.charge_bytes(tail_before_nl.len())?;
        let total_raw_len = self.line_raw_len.saturating_add(tail_before_nl.len());
        self.line_raw_len = 0;

        if self.first_line {
            self.first_line = false;
            let p_len = self.prefix_len as usize;
            let total_line = p_len + tail_before_nl.len();
            if total_line <= 8 {
                let mut full = [0u8; 8];
                full[..p_len].copy_from_slice(&self.prefix[..p_len]);
                full[p_len..total_line].copy_from_slice(tail_before_nl);
                let line = &full[..total_line];
                let stripped = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
                self.prefix_len = 0;
                self.strip_leading_space = false;

                if stripped.is_empty() {
                    return Ok(self.dispatch_event());
                }
                if stripped.starts_with(b":") {
                    self.mode = LineMode::Prefix;
                    return Ok(None);
                }
                self.retained_size = self
                    .retained_size
                    .saturating_add(total_raw_len)
                    .saturating_add(1);
                if self.retained_size > self.max_size {
                    return Err(BoundedSseStreamError::EventTooLarge {
                        max_size: self.max_size,
                    });
                }
                if let Some(colon) = stripped.iter().position(|&b| b == b':') {
                    let name = &stripped[..colon];
                    let after_colon = &stripped[colon + 1..];
                    let value = after_colon.strip_prefix(b" ").unwrap_or(after_colon);
                    self.apply_field(name, value);
                } else {
                    self.apply_bare_field(stripped);
                }
                self.mode = LineMode::Prefix;
                return Ok(None);
            }

            // `total_line > 8` with `first_line == true` can only occur when `self.prefix`
            // holds the 3-byte BOM (stripped when `prefix_len == 3`, or split if somehow not).
            // Note: `self.prefix` never exceeds 6 bytes, so `p_len == 3` with BOM or `p_len <= 6`
            // without BOM.
            if p_len >= 3 && self.prefix[..3] == [0xef, 0xbb, 0xbf] {
                self.prefix.copy_within(3..p_len, 0);
                self.prefix_len = (p_len - 3) as u8;
            }
            self.strip_leading_space = false;
            let res = self.finish_prefix_line(tail_before_nl, total_raw_len);
            self.mode = LineMode::Prefix;
            return res.map(|()| None);
        }

        if self.mode == LineMode::Prefix {
            self.strip_leading_space = false;
            if self.prefix_len == 0 && tail_before_nl.is_empty() {
                return Ok(self.dispatch_event());
            }
            self.finish_prefix_line(tail_before_nl, total_raw_len)?;
            return Ok(None);
        }

        if !tail_before_nl.is_empty() {
            self.feed_mode_bytes(tail_before_nl)?;
        }

        let mode = self.mode;
        self.mode = LineMode::Prefix;
        self.strip_leading_space = false;

        if mode == LineMode::Comment {
            return Ok(None);
        }

        // Every non-empty, non-comment line charges total_raw_len + 1.
        self.retained_size = self
            .retained_size
            .saturating_add(total_raw_len)
            .saturating_add(1);
        if self.retained_size > self.max_size {
            return Err(BoundedSseStreamError::EventTooLarge {
                max_size: self.max_size,
            });
        }

        match mode {
            LineMode::DataValue => {
                flush_utf8_carry(&mut self.data_buf, &mut self.utf8_carry);
            }
            LineMode::EventValue => {
                flush_utf8_carry(&mut self.event_buf, &mut self.utf8_carry);
                self.event = Some(std::mem::take(&mut self.event_buf));
            }
            LineMode::IdValue => {
                if !self.id_tainted {
                    flush_utf8_carry(&mut self.id_buf, &mut self.utf8_carry);
                    self.id = Some(std::mem::take(&mut self.id_buf));
                }
            }
            LineMode::RetryValue => {
                if self.retry_valid {
                    self.retry = Some(self.retry_acc);
                }
            }
            LineMode::Prefix => unreachable!(),
            LineMode::Comment => unreachable!(),
            LineMode::Ignored => {}
        }
        Ok(None)
    }

    fn parse_next_event(&mut self, chunk: &[u8]) -> Result<ParseOutcome, BoundedSseStreamError> {
        let mut pos = 0usize;
        if self.previous_was_cr && !chunk.is_empty() {
            self.previous_was_cr = false;
            if chunk[0] == b'\n' {
                pos = 1;
            }
        }

        while pos < chunk.len() {
            if self.mode == LineMode::Prefix {
                // Handle BOM on the very first line before classifying prefixes.
                if self.first_line {
                    let p_len = self.prefix_len as usize;
                    if p_len < 3 {
                        let b = chunk[pos];
                        let bom = [0xef, 0xbb, 0xbf];
                        if b == bom[p_len] {
                            self.charge_bytes(1)?;
                            self.line_raw_len = self.line_raw_len.saturating_add(1);
                            self.prefix[p_len] = b;
                            self.prefix_len = (p_len + 1) as u8;
                            pos += 1;
                            if self.prefix_len == 3 {
                                // Full BOM consumed; strip it and continue with `first_line = false`.
                                self.first_line = false;
                                self.prefix_len = 0;
                            }
                            continue;
                        } else if b == b'\r' || b == b'\n' {
                            let terminated_by_cr = b == b'\r';
                            let ev = self.finish_line(&[])?;
                            pos += 1;
                            if terminated_by_cr {
                                if let Some(&next) = chunk.get(pos) {
                                    if next == b'\n' {
                                        pos += 1;
                                    }
                                } else {
                                    self.previous_was_cr = true;
                                }
                            }
                            if let Some(sse) = ev {
                                return Ok(ParseOutcome::Event(sse, pos));
                            }
                            continue;
                        } else {
                            // First line does not start with BOM; fall through to normal scanning.
                            self.first_line = false;
                        }
                    }
                }

                let rest = &chunk[pos..];
                let Some(nl_pos) = find_cr_or_lf(rest) else {
                    // No newline in remaining chunk: feed prefix up to classification,
                    // then stream the remainder directly into the active field mode.
                    self.feed_prefix_chunk(rest)?;
                    return Ok(ParseOutcome::NeedMore(chunk.len()));
                };

                let line_slice = &rest[..nl_pos];
                let delim = rest[nl_pos];
                let terminated_by_cr = delim == b'\r';

                // Fast path for complete single-chunk lines when `!self.first_line`:
                // avoid pushing into `self.prefix` only to immediately clear it.
                let ev = self.finish_line(line_slice)?;
                pos += nl_pos + 1;
                if terminated_by_cr {
                    if let Some(&next) = chunk.get(pos) {
                        if next == b'\n' {
                            pos += 1;
                        }
                    } else {
                        self.previous_was_cr = true;
                    }
                }
                if let Some(sse) = ev {
                    return Ok(ParseOutcome::Event(sse, pos));
                }
            } else {
                let rest = &chunk[pos..];
                let Some(nl_pos) = find_cr_or_lf(rest) else {
                    self.feed_mode_bytes(rest)?;
                    return Ok(ParseOutcome::NeedMore(chunk.len()));
                };
                let ev = self.finish_line(&rest[..nl_pos])?;
                let terminated_by_cr = rest[nl_pos] == b'\r';
                pos += nl_pos + 1;
                if terminated_by_cr {
                    if let Some(&next) = chunk.get(pos) {
                        if next == b'\n' {
                            pos += 1;
                        }
                    } else {
                        self.previous_was_cr = true;
                    }
                }
                if let Some(sse) = ev {
                    return Ok(ParseOutcome::Event(sse, pos));
                }
            }
        }

        Ok(ParseOutcome::NeedMore(pos))
    }

    #[inline]
    fn feed_prefix_chunk(&mut self, mut rest: &[u8]) -> Result<(), BoundedSseStreamError> {
        if !self.first_line && self.prefix_len == 0 {
            let head_len = rest.len().min(6);
            if let Some(colon) = rest[..head_len].iter().position(|&b| b == b':') {
                self.charge_bytes(colon + 1)?;
                let name = &rest[..colon];
                rest = &rest[colon + 1..];
                self.line_raw_len = self.line_raw_len.saturating_add(colon + 1);
                self.mode = match name {
                    b"" => LineMode::Comment,
                    b"data" => {
                        self.has_fields = true;
                        if self.has_data {
                            self.data_buf.push('\n');
                        } else {
                            self.has_data = true;
                        }
                        self.strip_leading_space = true;
                        LineMode::DataValue
                    }
                    b"event" => {
                        self.has_fields = true;
                        self.event_buf.clear();
                        self.strip_leading_space = true;
                        LineMode::EventValue
                    }
                    b"id" => {
                        self.id_tainted = false;
                        self.id_buf.clear();
                        self.strip_leading_space = true;
                        LineMode::IdValue
                    }
                    b"retry" => {
                        self.retry_acc = 0;
                        self.retry_valid = true;
                        self.strip_leading_space = true;
                        LineMode::RetryValue
                    }
                    _ => LineMode::Ignored,
                };
                return self.feed_mode_bytes(rest);
            }
        }

        self.charge_bytes(rest.len())?;
        self.line_raw_len = self.line_raw_len.saturating_add(rest.len());

        let mut p_len = self.prefix_len as usize;
        if p_len < self.prefix.len() {
            let take = (self.prefix.len() - p_len).min(rest.len());
            self.prefix[p_len..p_len + take].copy_from_slice(&rest[..take]);
            p_len += take;
            self.prefix_len = p_len as u8;
            rest = &rest[take..];
            if self.try_classify_prefix() {
                return self.feed_mode_bytes(rest);
            }
        } else {
            self.mode = LineMode::Ignored;
            self.prefix_len = 0;
            return self.feed_mode_bytes(rest);
        }
        Ok(())
    }
}

#[inline]
fn parse_ascii_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    let mut val = 0u64;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as u64)?;
    }
    Some(val)
}

pin_project_lite::pin_project! {
    struct BoundedSseByteStream<S> {
        #[pin]
        inner: S,
        parser: SseParser,
        pending: Bytes,
        pending_offset: usize,
        failed: bool,
    }
}

impl<S, E> Stream for BoundedSseByteStream<S>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: std::error::Error + Send + Sync + 'static,
{
    type Item = Result<Sse, SseError>;

    fn poll_next(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Self::Item>> {
        let mut this = self.project();
        loop {
            if *this.failed {
                return Poll::Ready(None);
            }

            if *this.pending_offset < this.pending.len() {
                match this
                    .parser
                    .parse_next_event(&this.pending[*this.pending_offset..])
                {
                    Ok(ParseOutcome::Event(sse, consumed)) => {
                        *this.pending_offset += consumed;
                        if *this.pending_offset >= this.pending.len() {
                            *this.pending = Bytes::new();
                            *this.pending_offset = 0;
                        }
                        return Poll::Ready(Some(Ok(sse)));
                    }
                    Ok(ParseOutcome::NeedMore(consumed)) => {
                        *this.pending_offset += consumed;
                        if *this.pending_offset >= this.pending.len() {
                            *this.pending = Bytes::new();
                            *this.pending_offset = 0;
                        }
                    }
                    Err(err) => {
                        *this.failed = true;
                        *this.pending = Bytes::new();
                        *this.pending_offset = 0;
                        return Poll::Ready(Some(Err(SseError::Body(Box::new(err)))));
                    }
                }
            }

            match ready!(this.inner.as_mut().poll_next(cx)) {
                Some(Ok(chunk)) => {
                    if !chunk.is_empty() {
                        *this.pending = chunk;
                        *this.pending_offset = 0;
                    }
                }
                Some(Err(error)) => {
                    *this.failed = true;
                    *this.pending = Bytes::new();
                    *this.pending_offset = 0;
                    return Poll::Ready(Some(Err(SseError::Body(Box::new(
                        BoundedSseStreamError::Source(Box::new(error)),
                    )))));
                }
                None => return Poll::Ready(None),
            }
        }
    }
}

pub(crate) fn bounded_sse_stream<S, E>(stream: S, max_event_size: usize) -> BoxedSseResponse
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: std::error::Error + Send + Sync + 'static,
{
    BoundedSseByteStream {
        inner: stream,
        parser: SseParser::new(max_event_size),
        pending: Bytes::new(),
        pending_offset: 0,
        failed: false,
    }
    .boxed()
}

fn is_event_too_large_error(error: &SseError) -> bool {
    matches!(
        error,
        SseError::Body(error)
            if matches!(
                error.downcast_ref::<BoundedSseStreamError>(),
                Some(BoundedSseStreamError::EventTooLarge { .. })
            )
    )
}

pub trait SseRetryPolicy: std::fmt::Debug + Send + Sync {
    fn retry(&self, current_times: usize) -> Option<Duration>;
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct FixedInterval {
    pub max_times: Option<usize>,
    pub duration: Duration,
}

impl SseRetryPolicy for FixedInterval {
    fn retry(&self, current_times: usize) -> Option<Duration> {
        if let Some(max_times) = self.max_times
            && current_times >= max_times
        {
            return None;
        }
        Some(self.duration)
    }
}

impl FixedInterval {
    pub const DEFAULT_MIN_DURATION: Duration = Duration::from_millis(1000);
}

impl Default for FixedInterval {
    fn default() -> Self {
        Self {
            max_times: None,
            duration: Self::DEFAULT_MIN_DURATION,
        }
    }
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ExponentialBackoff {
    pub max_times: Option<usize>,
    pub base_duration: Duration,
    /// Optional upper bound on a single reconnect delay. `None` (the default) preserves the
    /// pre-existing unbounded doubling behavior. Once the multiplier saturates near the bit
    /// width that can still produce very long sleeps, so callers that need the client to
    /// actually reconnect can set `Some(...)` to clamp the delay.
    pub max_delay: Option<Duration>,
}

impl ExponentialBackoff {
    pub const DEFAULT_DURATION: Duration = Duration::from_millis(1000);
}

impl Default for ExponentialBackoff {
    fn default() -> Self {
        Self {
            max_times: None,
            base_duration: Self::DEFAULT_DURATION,
            max_delay: None,
        }
    }
}

impl SseRetryPolicy for ExponentialBackoff {
    fn retry(&self, current_times: usize) -> Option<Duration> {
        if let Some(max_times) = self.max_times
            && current_times >= max_times
        {
            return None;
        }
        // `current_times` is unbounded when `max_times` is unset, so the exponent can reach
        // the bit width. Saturate the multiplier at `u32::MAX` and use saturating multiplication
        // for the base duration so the delay stays monotonic and panic-free instead of an
        // overflow panic (debug) or a wrapped-to-zero backoff (release).
        let multiplier = 2u32.saturating_pow(current_times as u32);
        let delay = self.base_duration.saturating_mul(multiplier);
        Some(match self.max_delay {
            Some(max_delay) => delay.min(max_delay),
            None => delay,
        })
    }
}

#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct NeverRetry;

impl SseRetryPolicy for NeverRetry {
    fn retry(&self, _current_times: usize) -> Option<Duration> {
        None
    }
}

#[derive(Debug, Default)]
pub struct NeverReconnect<E> {
    error: Option<E>,
}

impl<E: std::error::Error + Send> SseStreamReconnect for NeverReconnect<E> {
    type Error = E;
    type Future = futures::future::Ready<Result<BoxedSseResponse, Self::Error>>;
    fn retry_connection(&mut self, _last_event_id: Option<&str>) -> Self::Future {
        futures::future::ready(Err(self.error.take().expect("should not be called again")))
    }
}

/// Controls whether an SSE reconnection failure should follow the retry policy or stop.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ReconnectErrorDisposition {
    Retry,
    Terminate,
}

/// Abstraction for SSE reconnection logic. Implementors can hook into
/// [`handle_control_event`](Self::handle_control_event) to consume control
/// frames (e.g. `event: endpoint`) that arrive when a server restarts an SSE
/// stream. The default implementation is a no-op, keeping existing behaviour
/// intact.
pub(crate) trait SseStreamReconnect {
    type Error: std::error::Error;
    type Future: Future<Output = Result<BoxedSseResponse, Self::Error>> + Send;
    fn retry_connection(&mut self, last_event_id: Option<&str>) -> Self::Future;
    fn classify_reconnect_error(&self, _error: &Self::Error) -> ReconnectErrorDisposition {
        ReconnectErrorDisposition::Retry
    }
    fn handle_control_event(&mut self, _event: &Sse) -> Result<(), Self::Error> {
        Ok(())
    }
    fn handle_stream_error(
        &mut self,
        error: &(dyn std::error::Error + 'static),
        last_event_id: Option<&str>,
    ) {
        if let Some(id) = last_event_id {
            tracing::warn!(%id, "sse stream error: {error}");
        } else {
            tracing::warn!("sse stream error: {error}");
        }
    }
    fn map_fatal_stream_error(&mut self, error: SseError) -> Option<Self::Error> {
        tracing::warn!("fatal sse stream error: {error}");
        None
    }
}

pin_project_lite::pin_project! {
    pub(crate) struct SseAutoReconnectStream<R>
    where R: SseStreamReconnect
     {
        retry_policy: Arc<dyn SseRetryPolicy>,
        reconnect_only_after_event_id: bool,
        last_event_id: Option<String>,
        server_retry_interval: Option<Duration>,
        connector: R,
        #[pin]
        state: SseAutoReconnectStreamState<R::Future>,
    }
}

impl<R: SseStreamReconnect> SseAutoReconnectStream<R> {
    pub fn new(
        stream: BoxedSseResponse,
        connector: R,
        retry_policy: Arc<dyn SseRetryPolicy>,
    ) -> Self {
        Self {
            retry_policy,
            reconnect_only_after_event_id: false,
            last_event_id: None,
            server_retry_interval: None,
            connector,
            state: SseAutoReconnectStreamState::Connected { stream },
        }
    }

    pub fn new_after_event_id(
        stream: BoxedSseResponse,
        connector: R,
        retry_policy: Arc<dyn SseRetryPolicy>,
    ) -> Self {
        Self {
            retry_policy,
            reconnect_only_after_event_id: true,
            last_event_id: None,
            server_retry_interval: None,
            connector,
            state: SseAutoReconnectStreamState::Connected { stream },
        }
    }
}

impl<E: std::error::Error + Send> SseAutoReconnectStream<NeverReconnect<E>> {
    #[allow(dead_code)]
    pub(crate) fn never_reconnect(stream: BoxedSseResponse, error_when_reconnect: E) -> Self {
        Self {
            retry_policy: Arc::new(NeverRetry),
            reconnect_only_after_event_id: false,
            last_event_id: None,
            server_retry_interval: None,
            connector: NeverReconnect {
                error: Some(error_when_reconnect),
            },
            state: SseAutoReconnectStreamState::Connected { stream },
        }
    }
}

pin_project_lite::pin_project! {
    #[project = SseAutoReconnectStreamStateProj]
    #[non_exhaustive]
    pub enum SseAutoReconnectStreamState<F> {
        Connected {
            #[pin]
            stream: BoxedSseResponse,
        },
        Retrying {
            retry_times: usize,
            #[pin]
            retrying: F,
        },
        WaitingNextRetry {
            #[pin]
            sleep: tokio::time::Sleep,
            retry_times: usize,
        },
        Terminated,
    }
}

impl<R> Stream for SseAutoReconnectStream<R>
where
    R: SseStreamReconnect,
{
    type Item = Result<ServerJsonRpcMessage, R::Error>;
    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Self::Item>> {
        loop {
            let mut this = self.as_mut().project();
            // let this_state = this.state.as_mut().project()
            let state = this.state.as_mut().project();
            let next_state = match state {
                SseAutoReconnectStreamStateProj::Connected { stream } => {
                    match ready!(stream.poll_next(cx)) {
                        Some(Ok(sse)) => {
                            if let Some(new_server_retry) = sse.retry {
                                *this.server_retry_interval =
                                    Some(Duration::from_millis(new_server_retry));
                            }
                            // An empty id resets the cursor. An omitted id leaves it unchanged.
                            if let Some(ref event_id) = sse.id {
                                *this.last_event_id =
                                    (!event_id.is_empty()).then(|| event_id.clone());
                            }
                            // Only treat blank/`message` events as JSON-RPC payloads.
                            // Other control frames (endpoint, ping, etc.) are passed to
                            // the reconnection handler.
                            let is_message_event =
                                matches!(sse.event.as_deref(), None | Some("") | Some("message"));
                            if !is_message_event {
                                match this.connector.handle_control_event(&sse) {
                                    Ok(()) => continue,
                                    Err(e) => {
                                        this.state.set(SseAutoReconnectStreamState::Terminated);
                                        return Poll::Ready(Some(Err(e)));
                                    }
                                }
                            }
                            if let Some(data) = sse.data {
                                match serde_json::from_str::<ServerJsonRpcMessage>(&data) {
                                    Err(e) => {
                                        // Downgrade to debug to avoid noisy logs when servers emit
                                        // non-JSON payloads as message frames. Include last_event_id
                                        // to aid troubleshooting while keeping default behaviour.
                                        let last_id = this.last_event_id.as_deref().unwrap_or("");
                                        tracing::debug!(last_event_id=%last_id, "failed to deserialize server message: {e}");
                                        continue;
                                    }
                                    Ok(message) => {
                                        return Poll::Ready(Some(Ok(message)));
                                    }
                                };
                            } else {
                                continue;
                            }
                        }
                        Some(Err(e)) => {
                            if is_event_too_large_error(&e) {
                                this.state.set(SseAutoReconnectStreamState::Terminated);
                                return Poll::Ready(
                                    this.connector.map_fatal_stream_error(e).map(Err),
                                );
                            }
                            if *this.reconnect_only_after_event_id && this.last_event_id.is_none() {
                                this.state.set(SseAutoReconnectStreamState::Terminated);
                                return Poll::Ready(
                                    this.connector.map_fatal_stream_error(e).map(Err),
                                );
                            }
                            this.connector
                                .handle_stream_error(&e, this.last_event_id.as_deref());
                            let interval = this
                                .retry_policy
                                .retry(0)
                                .map(|interval| this.server_retry_interval.unwrap_or(interval));
                            if let Some(interval) = interval {
                                tracing::debug!(
                                    ?interval,
                                    "sse stream errored, waiting before reconnecting"
                                );
                                SseAutoReconnectStreamState::WaitingNextRetry {
                                    sleep: tokio::time::sleep(interval),
                                    retry_times: 0,
                                }
                            } else {
                                tracing::debug!("sse stream errored, no reconnect policy");
                                this.state.set(SseAutoReconnectStreamState::Terminated);
                                return Poll::Ready(
                                    this.connector.map_fatal_stream_error(e).map(Err),
                                );
                            }
                        }
                        None => {
                            if *this.reconnect_only_after_event_id && this.last_event_id.is_none() {
                                tracing::debug!(
                                    "sse response ended before an event ID was received; cannot resume"
                                );
                                this.state.set(SseAutoReconnectStreamState::Terminated);
                                return Poll::Ready(None);
                            }
                            // Per SEP-1699, a graceful stream close is
                            // reconnectable.  If the server sent a `retry` field
                            // we MUST wait that long before reconnecting.
                            let interval = this
                                .retry_policy
                                .retry(0)
                                .map(|interval| this.server_retry_interval.unwrap_or(interval));
                            if let Some(interval) = interval {
                                tracing::debug!(
                                    ?interval,
                                    "sse stream ended gracefully, reconnecting"
                                );
                                SseAutoReconnectStreamState::WaitingNextRetry {
                                    sleep: tokio::time::sleep(interval),
                                    retry_times: 0,
                                }
                            } else {
                                tracing::debug!("sse stream terminated, no reconnect policy");
                                this.state.set(SseAutoReconnectStreamState::Terminated);
                                return Poll::Ready(None);
                            }
                        }
                    }
                }
                SseAutoReconnectStreamStateProj::Retrying {
                    retry_times,
                    retrying,
                } => {
                    let retry_result = ready!(retrying.poll(cx));
                    match retry_result {
                        Ok(new_stream) => {
                            SseAutoReconnectStreamState::Connected { stream: new_stream }
                        }
                        Err(e) => {
                            tracing::debug!("retry sse stream error: {e}");
                            if let ReconnectErrorDisposition::Terminate =
                                this.connector.classify_reconnect_error(&e)
                            {
                                this.state.set(SseAutoReconnectStreamState::Terminated);
                                return Poll::Ready(Some(Err(e)));
                            }
                            *retry_times += 1;
                            if let Some(interval) = this.retry_policy.retry(*retry_times) {
                                let interval = this
                                    .server_retry_interval
                                    .map(|server_retry_interval| {
                                        server_retry_interval.max(interval)
                                    })
                                    .unwrap_or(interval);
                                let sleep = tokio::time::sleep(interval);
                                SseAutoReconnectStreamState::WaitingNextRetry {
                                    sleep,
                                    retry_times: *retry_times,
                                }
                            } else {
                                tracing::error!("sse stream error: {e}, max retry times reached");
                                this.state.set(SseAutoReconnectStreamState::Terminated);
                                return Poll::Ready(Some(Err(e)));
                            }
                        }
                    }
                }
                SseAutoReconnectStreamStateProj::WaitingNextRetry { sleep, retry_times } => {
                    ready!(sleep.poll(cx));
                    let retrying = this
                        .connector
                        .retry_connection(this.last_event_id.as_deref());
                    let retry_times = *retry_times;
                    SseAutoReconnectStreamState::Retrying {
                        retry_times,
                        retrying,
                    }
                }
                SseAutoReconnectStreamStateProj::Terminated => {
                    return Poll::Ready(None);
                }
            };
            // update the state
            this.state.set(next_state);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Debug, Error)]
    enum TestReconnectError {
        #[error("SSE stream error: {0}")]
        Sse(SseError),
        #[error("unexpected reconnect")]
        Reconnect,
    }

    struct CountingReconnect {
        attempts: Arc<AtomicUsize>,
    }

    impl SseStreamReconnect for CountingReconnect {
        type Error = TestReconnectError;
        type Future = futures::future::Ready<Result<BoxedSseResponse, Self::Error>>;

        fn retry_connection(&mut self, _last_event_id: Option<&str>) -> Self::Future {
            self.attempts.fetch_add(1, Ordering::Relaxed);
            futures::future::ready(Err(TestReconnectError::Reconnect))
        }

        fn map_fatal_stream_error(&mut self, error: SseError) -> Option<Self::Error> {
            Some(TestReconnectError::Sse(error))
        }
    }

    #[rstest::rstest]
    #[case::unknown("foo: bar", Sse::default())]
    #[case::bare_unknown("foo", Sse::default())]
    #[case::case_sensitive("Data: ignored", Sse::default())]
    #[case::event("event: ping\nevent: message", Sse::default().event("message"))]
    #[case::id("id: old\nid: new", Sse::default().id("new"))]
    #[case::retry("retry: 1\nretry:000", Sse::default().retry(0))]
    #[case::empty_retry("retry:", Sse::default())]
    #[case::invalid_retry("retry: abc", Sse::default())]
    #[case::bare_event("event: ping\nevent", Sse::default().event(""))]
    #[case::bare_id("id: old\nid", Sse::default().id(""))]
    #[case::nul_id("id: good\nid: bad\0id", Sse::default().id("good"))]
    #[case::invalid_after_valid(
        "retry: 37\nretry\nretry:\nretry: -1\nretry: +1\nretry: 10ms\nretry: 1 2\n\
         retry:  3\nretry: 4 \nretry: ５\nretry: 18446744073709551616",
        Sse::default().retry(37)
    )]
    #[tokio::test]
    async fn whatwg_fields_preserve_the_message(#[case] fields: &str, #[case] expected: Sse) {
        let body = Bytes::from(format!("{fields}\ndata: ok\n\n"));
        let source = futures::stream::iter([Ok::<_, std::io::Error>(body)]);
        let mut stream = bounded_sse_stream(source, 1024);

        assert_eq!(stream.next().await.unwrap().unwrap(), expected.data("ok"));
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn whatwg_lines_are_independent_of_chunk_boundaries() {
        let body = Bytes::from_static(
            "\u{feff}data:  한:글\r\n: comment\rdata\rdata:\tend\n\
             event: ping\nevent: message\rid:1\nretry:10\r\r\
             \u{feff}data: ignored\n\ndata\n\ndata: unfinished\n"
                .as_bytes(),
        );
        for split in 0..=body.len() {
            let source = futures::stream::iter([
                Ok::<_, std::io::Error>(body.slice(..split)),
                Ok(body.slice(split..)),
            ]);
            let mut stream = bounded_sse_stream(source, 1024);

            assert_eq!(
                stream.next().await.unwrap().unwrap(),
                Sse::default()
                    .data(" 한:글\n\n\tend")
                    .event("message")
                    .id("1")
                    .retry(10),
                "split at byte {split}"
            );
            assert_eq!(
                stream.next().await.unwrap().unwrap(),
                Sse::default().data("")
            );
            assert!(stream.next().await.is_none());
        }
    }

    #[tokio::test]
    async fn whatwg_replaces_invalid_utf8_in_field_values() {
        let source = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(
            b"data: a\xffb\nid: \xfe\n\n",
        ))]);
        let mut stream = bounded_sse_stream(source, 1024);

        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            Sse::default().data("a\u{fffd}b").id("\u{fffd}")
        );
    }

    #[tokio::test]
    async fn whatwg_ignored_lines_still_count_toward_the_raw_event_limit() {
        let source = futures::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"foo: abc\n")),
            Ok(Bytes::from_static(b"retry: bad\n\n")),
            Ok(Bytes::from_static(b"data: ok\n\n")),
        ]);
        let mut stream = bounded_sse_stream(source, 16);

        let error = stream.next().await.unwrap().unwrap_err();
        assert!(is_event_too_large_error(&error));
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn whatwg_unknown_field_before_first_id_does_not_close_the_response() {
        let source = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(
            b"foo: bar\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[]}}\n\n",
        ))]);
        let attempts = Arc::new(AtomicUsize::new(0));
        let stream = SseAutoReconnectStream::new_after_event_id(
            bounded_sse_stream(source, 1024),
            CountingReconnect {
                attempts: attempts.clone(),
            },
            Arc::new(NeverRetry),
        );
        let mut stream = std::pin::pin!(stream);

        assert!(matches!(
            stream.next().await,
            Some(Ok(ServerJsonRpcMessage::Response(_)))
        ));
        assert!(stream.next().await.is_none());
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn bounded_sse_stream_rejects_unterminated_event_over_limit() {
        let source = futures::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"data: aaaaa")),
            Ok(Bytes::from_static(b"aaaaaa")),
        ]);
        let mut stream = bounded_sse_stream(source, 16);

        let error = stream.next().await.unwrap().unwrap_err();

        assert!(
            error.to_string().contains("maximum size of 16 bytes"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn bounded_sse_stream_resets_limit_after_event_terminator() {
        let source = futures::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"data: a\r")),
            Ok(Bytes::from_static(b"\n\r\ndata: b\n\n")),
        ]);
        let mut stream = bounded_sse_stream(source, 8);

        let first = stream.next().await.unwrap().unwrap();
        let second = stream.next().await.unwrap().unwrap();

        assert_eq!(
            (first.data.as_deref(), second.data.as_deref()),
            (Some("a"), Some("b"))
        );
    }

    #[tokio::test]
    async fn bounded_sse_stream_passes_event_at_exact_limit() {
        let source =
            futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"data: ab\n\n"))]);
        let mut stream = bounded_sse_stream(source, 9);

        let event = stream.next().await.unwrap().unwrap();
        assert_eq!(event.data.as_deref(), Some("ab"));
    }

    #[tokio::test]
    async fn bounded_sse_stream_rejects_oversize_split_across_many_chunks() {
        let source = futures::stream::iter(
            std::iter::repeat_with(|| Ok::<_, std::io::Error>(Bytes::from_static(b"data: x")))
                .take(20),
        );
        let mut stream = bounded_sse_stream(source, 32);

        let mut found_error = false;
        while let Some(item) = stream.next().await {
            if item.is_err() {
                found_error = true;
                break;
            }
        }
        assert!(found_error, "expected oversize error");
    }

    #[tokio::test]
    async fn bounded_sse_stream_handles_crlf_split_across_chunks() {
        let source = futures::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"data: hello\r")),
            Ok(Bytes::from_static(b"\n\ndata: world\n\n")),
        ]);
        let mut stream = bounded_sse_stream(source, 64);

        let first = stream.next().await.unwrap().unwrap();
        let second = stream.next().await.unwrap().unwrap();

        assert_eq!(first.data.as_deref(), Some("hello"));
        assert_eq!(second.data.as_deref(), Some("world"));
    }

    #[tokio::test]
    async fn bounded_sse_stream_discards_completed_comment_lines_from_limit() {
        let source = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(
            b": ping\n: ping\n: ping\n",
        ))]);
        let mut stream = bounded_sse_stream(source, 6);

        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn bounded_sse_stream_comments_do_not_reset_accumulated_data() {
        let source = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(
            b"data: a\n: ping\ndata: b\n",
        ))]);
        let mut stream = bounded_sse_stream(source, 14);

        assert!(stream.next().await.unwrap().is_err());
    }

    #[tokio::test]
    async fn bounded_sse_stream_counts_multiline_data_join_newlines() {
        let source = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(
            b"data: aaa\ndata: bbb\n\n",
        ))]);
        let mut stream = bounded_sse_stream(source, 18);

        let error = stream.next().await.unwrap().unwrap_err();
        assert!(
            error.to_string().contains("maximum size"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn bounded_sse_stream_propagates_source_error() {
        let source = futures::stream::iter([Err::<Bytes, _>(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "connection reset",
        ))]);
        let mut stream = bounded_sse_stream(source, 1024);

        let error = stream.next().await.unwrap().unwrap_err();
        assert!(
            error.to_string().contains("connection reset"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn is_event_too_large_error_detects_oversize() {
        let source = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from(vec![b'A'; 100]))]);
        let mut stream = bounded_sse_stream(source, 8);

        let error = stream.next().await.unwrap().unwrap_err();
        assert!(is_event_too_large_error(&error));
    }

    #[tokio::test]
    async fn is_event_too_large_error_rejects_other_errors() {
        let source =
            futures::stream::iter([Err::<Bytes, _>(std::io::Error::other("something else"))]);
        let mut stream = bounded_sse_stream(source, 1024);

        let error = stream.next().await.unwrap().unwrap_err();
        assert!(!is_event_too_large_error(&error));
    }

    #[tokio::test]
    async fn oversized_event_returns_error_without_reconnecting() {
        let source = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from(vec![b'A'; 100]))]);
        let attempts = Arc::new(AtomicUsize::new(0));
        let connector = CountingReconnect {
            attempts: attempts.clone(),
        };
        let stream = SseAutoReconnectStream::new(
            bounded_sse_stream(source, 8),
            connector,
            Arc::new(FixedInterval {
                max_times: Some(1),
                duration: Duration::ZERO,
            }),
        );
        let mut stream = std::pin::pin!(stream);

        let result = stream.next().await;

        assert!(
            matches!(result, Some(Err(TestReconnectError::Sse(_))))
                && attempts.load(Ordering::Relaxed) == 0
        );
    }

    #[tokio::test]
    async fn skipped_events_do_not_grow_the_stack() {
        // Every frame here fails to deserialize, so each one takes the "skip this
        // event" path. The inner stream is always ready, so nothing yields in
        // between: when that path recursed into poll_next instead of looping, this
        // overflowed the stack and aborted the process.
        const SKIPPED_EVENTS: usize = 50_000;
        let mut payload = Vec::with_capacity(SKIPPED_EVENTS * 9);
        for _ in 0..SKIPPED_EVENTS {
            payload.extend_from_slice(b"data: x\n\n");
        }

        let source = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from(payload))]);
        let attempts = Arc::new(AtomicUsize::new(0));
        let connector = CountingReconnect {
            attempts: attempts.clone(),
        };
        let stream = SseAutoReconnectStream::new(
            bounded_sse_stream(source, 1024),
            connector,
            Arc::new(NeverRetry),
        );
        let mut stream = std::pin::pin!(stream);

        assert!(stream.next().await.is_none());
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
    }

    #[rstest::rstest]
    #[case::missing(b"")]
    #[case::empty(b"id:\ndata:\n\n")]
    #[case::reset(b"id: 17\ndata:\n\nid:\ndata:\n\n")]
    #[case::bare_reset(b"id: 17\ndata:\n\nid\ndata:\n\n")]
    #[tokio::test]
    async fn response_without_event_id_does_not_reconnect(#[case] body: &'static [u8]) {
        let source = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(body))]);
        let attempts = Arc::new(AtomicUsize::new(0));
        let connector = CountingReconnect {
            attempts: attempts.clone(),
        };
        let stream = SseAutoReconnectStream::new_after_event_id(
            bounded_sse_stream(source, 1024),
            connector,
            Arc::new(FixedInterval {
                max_times: Some(1),
                duration: Duration::ZERO,
            }),
        );
        let mut stream = std::pin::pin!(stream);

        assert!(stream.next().await.is_none());
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
    }

    /// Reconnects with a stream that sends one notification with an ID but no
    /// `retry` field, then closes, recording when each reconnect happens.
    struct ClosingReconnect {
        reconnects: Arc<std::sync::Mutex<Vec<tokio::time::Instant>>>,
    }

    impl SseStreamReconnect for ClosingReconnect {
        type Error = TestReconnectError;
        type Future = futures::future::Ready<Result<BoxedSseResponse, Self::Error>>;

        fn retry_connection(&mut self, _last_event_id: Option<&str>) -> Self::Future {
            let mut reconnects = self.reconnects.lock().unwrap();
            reconnects.push(tokio::time::Instant::now());
            let mut sse = Sse::default()
                .data(r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#);
            sse.id = Some(format!("{}", reconnects.len() + 1));
            futures::future::ready(Ok(futures::stream::iter([Ok(sse)]).boxed()))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn server_retry_interval_applies_to_every_graceful_reconnect() {
        let mut first = Sse::default().data("");
        first.id = Some("1".into());
        first.retry = Some(5000);
        let reconnects = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stream = SseAutoReconnectStream::new(
            futures::stream::iter([Ok(first)]).boxed(),
            ClosingReconnect {
                reconnects: reconnects.clone(),
            },
            Arc::new(ExponentialBackoff::default()),
        );
        let mut stream = std::pin::pin!(stream);
        let start = tokio::time::Instant::now();

        for _ in 0..3 {
            assert!(matches!(stream.next().await, Some(Ok(_))));
        }

        let reconnects = reconnects.lock().unwrap();
        let offsets: Vec<_> = reconnects.iter().map(|at| *at - start).collect();
        assert_eq!(
            offsets,
            [5, 10, 15].map(Duration::from_secs),
            "the server's retry interval should be used for every reconnect, not just the first"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn never_retry_does_not_reconnect_after_graceful_close_with_server_retry() {
        let mut first = Sse::default().data("");
        first.id = Some("1".into());
        first.retry = Some(5000);
        let reconnects = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stream = SseAutoReconnectStream::new(
            futures::stream::iter([Ok(first)]).boxed(),
            ClosingReconnect {
                reconnects: reconnects.clone(),
            },
            Arc::new(NeverRetry),
        );
        let mut stream = std::pin::pin!(stream);

        assert!(stream.next().await.is_none());
        assert!(reconnects.lock().unwrap().is_empty());
    }

    #[test]
    fn exponential_backoff_saturates_at_high_retry_counts() {
        // With `max_times` unset, `current_times` can reach the bit width. The old
        // `2u32.pow(current_times)` panicked in debug builds and wrapped in release;
        // the saturating implementation must return a monotonic, non-zero delay instead.
        let policy = ExponentialBackoff {
            max_times: None,
            base_duration: Duration::from_millis(1),
            max_delay: None,
        };
        let mut previous = Duration::ZERO;
        for current_times in [31usize, 32, 63, 64, 100] {
            let delay = policy
                .retry(current_times)
                .expect("unbounded policy never gives up");
            assert!(
                !delay.is_zero(),
                "delay must stay non-zero at {current_times}"
            );
            assert!(
                delay >= previous,
                "delay must stay monotonic at {current_times}"
            );
            previous = delay;
        }
    }

    #[test]
    fn exponential_backoff_caps_delay_at_max_delay() {
        // An explicit cap keeps the unbounded doubling policy from producing decades-long
        // sleeps once the multiplier saturates. The delay must grow monotonically, stop at
        // the configured ceiling, and never exceed it.
        let policy = ExponentialBackoff {
            max_times: None,
            base_duration: Duration::from_secs(1),
            max_delay: Some(Duration::from_secs(30)),
        };
        let mut previous = Duration::ZERO;
        for current_times in [0usize, 1, 2, 3, 4, 5, 10, 32, 64, 100] {
            let delay = policy
                .retry(current_times)
                .expect("unbounded policy never gives up");
            assert!(
                delay >= previous,
                "delay must stay monotonic at {current_times}"
            );
            assert!(
                delay <= Duration::from_secs(30),
                "delay must respect max_delay at {current_times}"
            );
            previous = delay;
        }
        // Beyond the ceiling the delay stays pinned at max_delay.
        assert_eq!(
            policy.retry(100).expect("never gives up"),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn exponential_backoff_respects_max_times() {
        let policy = ExponentialBackoff {
            max_times: Some(3),
            base_duration: Duration::from_millis(1),
            max_delay: None,
        };
        assert!(policy.retry(0).is_some());
        assert!(policy.retry(2).is_some());
        assert!(policy.retry(3).is_none());
    }

    #[tokio::test]
    async fn never_retry_does_not_reconnect_after_stream_error() {
        let source = futures::stream::iter([Err::<Bytes, _>(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "connection reset",
        ))]);
        let attempts = Arc::new(AtomicUsize::new(0));
        let connector = CountingReconnect {
            attempts: attempts.clone(),
        };
        let stream = SseAutoReconnectStream::new(
            bounded_sse_stream(source, 1024),
            connector,
            Arc::new(NeverRetry),
        );
        let mut stream = std::pin::pin!(stream);

        let result = stream.next().await;

        assert!(matches!(result, Some(Err(TestReconnectError::Sse(_)))));
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn max_times_zero_does_not_reconnect_after_stream_error() {
        let source = futures::stream::iter([Err::<Bytes, _>(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "connection reset",
        ))]);
        let attempts = Arc::new(AtomicUsize::new(0));
        let connector = CountingReconnect {
            attempts: attempts.clone(),
        };
        let stream = SseAutoReconnectStream::new(
            bounded_sse_stream(source, 1024),
            connector,
            Arc::new(FixedInterval {
                max_times: Some(0),
                duration: Duration::ZERO,
            }),
        );
        let mut stream = std::pin::pin!(stream);

        let result = stream.next().await;

        assert!(matches!(result, Some(Err(TestReconnectError::Sse(_)))));
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn server_retry_interval_applies_after_stream_error() {
        let source = futures::stream::iter([
            Ok::<Bytes, std::io::Error>(Bytes::from_static(b"id: 1\nretry: 5000\ndata: \n\n")),
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "connection reset",
            )),
        ]);
        let reconnects = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stream = SseAutoReconnectStream::new(
            bounded_sse_stream(source, 1024),
            ClosingReconnect {
                reconnects: reconnects.clone(),
            },
            Arc::new(ExponentialBackoff::default()),
        );
        let mut stream = std::pin::pin!(stream);
        let start = tokio::time::Instant::now();

        assert!(matches!(stream.next().await, Some(Ok(_))));

        let reconnects = reconnects.lock().unwrap();
        let offsets: Vec<_> = reconnects.iter().map(|at| *at - start).collect();
        assert_eq!(
            offsets,
            [Duration::from_secs(5)],
            "the server's retry interval should be respected after a stream error"
        );
    }

    #[tokio::test]
    async fn graceful_close_with_never_retry_transitions_to_terminated() {
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_clone = polls.clone();
        // A non-fused inner stream that returns `None` on the first poll and
        // yields a valid JSON-RPC notification if polled again. Without
        // transitioning to `Terminated`, a second `poll_next` polls the inner
        // stream again and surfaces `Some(Ok(_))`.
        let inner: BoxedSseResponse = futures::stream::poll_fn(move |_cx| {
            if polls_clone.fetch_add(1, Ordering::Relaxed) == 0 {
                Poll::Ready(None)
            } else {
                let sse = Sse::default()
                    .data(r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#);
                Poll::Ready(Some(Ok(sse)))
            }
        })
        .boxed();

        let attempts = Arc::new(AtomicUsize::new(0));
        let connector = CountingReconnect {
            attempts: attempts.clone(),
        };
        let stream = SseAutoReconnectStream::new(inner, connector, Arc::new(NeverRetry));
        let mut stream = std::pin::pin!(stream);

        assert!(stream.next().await.is_none());
        assert!(stream.next().await.is_none());
        assert_eq!(polls.load(Ordering::Relaxed), 1);
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn invalid_and_multibyte_utf8_split_across_every_boundary() {
        let payload = Bytes::from_static(
            b"\xef\xbb\xbfdata: a\xe0\xa0b \xed\x95\x9c \xf0\x9f\x98\x80 \xff\r\nid: \xe0\x80x\xe0\xa0y\n\ndata: \xf0\x9f\n\n",
        );
        let expected = vec![
            Sse::default()
                .data(format!(
                    "a\u{fffd}b 한 😀 {}",
                    String::from_utf8_lossy(b"\xff")
                ))
                .id(format!(
                    "{}x{}y",
                    String::from_utf8_lossy(b"\xe0\x80"),
                    String::from_utf8_lossy(b"\xe0\xa0"),
                )),
            Sse::default().data("\u{fffd}"),
        ];

        // Single chunk
        let mut stream = bounded_sse_stream(
            futures::stream::iter([Ok::<_, std::io::Error>(payload.clone())]),
            1024,
        );
        let mut got = Vec::new();
        while let Some(ev) = stream.next().await {
            got.push(ev.unwrap());
        }
        assert_eq!(got, expected);

        // Every 2-chunk split
        for split in 0..=payload.len() {
            let src = futures::stream::iter([
                Ok::<_, std::io::Error>(payload.slice(..split)),
                Ok(payload.slice(split..)),
            ]);
            let mut stream = bounded_sse_stream(src, 1024);
            let mut got = Vec::new();
            while let Some(ev) = stream.next().await {
                got.push(ev.unwrap());
            }
            assert_eq!(got, expected, "2-chunk split at {split}");
        }

        // 1-byte chunks
        let one_byte_chunks: Vec<_> = (0..payload.len())
            .map(|i| Ok::<_, std::io::Error>(payload.slice(i..i + 1)))
            .collect();
        let mut stream = bounded_sse_stream(futures::stream::iter(one_byte_chunks), 1024);
        let mut got = Vec::new();
        while let Some(ev) = stream.next().await {
            got.push(ev.unwrap());
        }
        assert_eq!(got, expected);
    }

    #[tokio::test]
    async fn empty_chunks_between_cr_and_lf_and_bom_limits() {
        let src = futures::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"data: a\r")),
            Ok(Bytes::new()),
            Ok(Bytes::from_static(b"\n")),
            Ok(Bytes::new()),
            Ok(Bytes::from_static(b"\r\ndata: b\n\n")),
        ]);
        let mut stream = bounded_sse_stream(src, 16);
        assert_eq!(
            stream.next().await.unwrap().unwrap().data.as_deref(),
            Some("a")
        );
        assert_eq!(
            stream.next().await.unwrap().unwrap().data.as_deref(),
            Some("b")
        );
        assert!(stream.next().await.is_none());

        // BOM bytes are charged before stripping: 3 (BOM) + 7 ("data: a") + 1 (newline) = 11.
        let bom_body = Bytes::from_static(b"\xef\xbb\xbfdata: a\n\n");
        let mut too_small = bounded_sse_stream(
            futures::stream::iter([Ok::<_, std::io::Error>(bom_body.clone())]),
            10,
        );
        assert!(is_event_too_large_error(
            &too_small.next().await.unwrap().unwrap_err()
        ));

        let mut exact = bounded_sse_stream(
            futures::stream::iter([Ok::<_, std::io::Error>(bom_body)]),
            11,
        );
        assert_eq!(
            exact.next().await.unwrap().unwrap().data.as_deref(),
            Some("a")
        );
        assert!(exact.next().await.is_none());

        // BOM followed by comment does not add to retained_size (3 BOM + 4 comment = 7).
        let mut comment_stream = bounded_sse_stream(
            futures::stream::iter([
                Ok::<_, std::io::Error>(Bytes::from_static(b"\xef\xbb\xbf: hi\n")),
                Ok(Bytes::from_static(b": hi\n")),
            ]),
            7,
        );
        assert!(comment_stream.next().await.is_none());
    }

    #[tokio::test]
    async fn valid_event_before_oversized_event_in_same_chunk() {
        let chunk = Bytes::from_static(b"data: ok\n\ndata: 0123456789abcdef\n\n");
        let mut stream =
            bounded_sse_stream(futures::stream::iter([Ok::<_, std::io::Error>(chunk)]), 16);
        assert_eq!(
            stream.next().await.unwrap().unwrap().data.as_deref(),
            Some("ok")
        );
        let err = stream.next().await.unwrap().unwrap_err();
        assert!(is_event_too_large_error(&err));
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn byte_by_byte_streaming_multi_event_equivalence() {
        let payload = Bytes::from_static(
            "\u{feff}: first comment\r\nfoo: ignored\nevent: first\nevent: message\rid: old\nid: bad\0id\nid: 42\rretry: bad\nretry: 250\ndata: line1\r\ndata\ndata: line3\r\r: ping\ndata: second\n\n".as_bytes(),
        );
        let expected = vec![
            Sse::default()
                .event("message")
                .id("42")
                .retry(250)
                .data("line1\n\nline3"),
            Sse::default().data("second"),
        ];

        let one_byte_chunks: Vec<_> = (0..payload.len())
            .map(|i| Ok::<_, std::io::Error>(payload.slice(i..i + 1)))
            .collect();
        let mut stream = bounded_sse_stream(futures::stream::iter(one_byte_chunks), 1024);
        let mut got = Vec::new();
        while let Some(ev) = stream.next().await {
            got.push(ev.unwrap());
        }
        assert_eq!(got, expected);
    }
}
