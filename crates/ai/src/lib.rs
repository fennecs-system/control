//! Provider protocol boundary: no credentials, runtime state, networking or execution.
//! Transports frame provider records; decoders normalize them into owned, bounded events.
pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod grok;
pub mod model;
mod types;
use serde_json::Value;
use std::io::{self, Read};
pub use types::{Accounting, Activity, ContextPressure, StatusPart, Tokens, Usage, attempt_status, status_text};

/// Provider-reported results. Missing usage is unknown, never an estimate of zero.
#[derive(Debug, Default)]
pub struct Output {
    pub text: Option<String>,
    pub tokens: Option<Tokens>,
}

#[derive(Debug)]
pub enum Event {
    Activity(Activity),
    /// Abort execution immediately; waiting for EOF could allow unauthorized tools.
    RejectedTools,
}

/// Pure record decoder. CLI JSONL and future HTTP/SSE transports share this contract.
/// Provider-specific validation stays here; permissions and effects stay with the caller.
pub trait Decoder {
    fn decode(&mut self, record: &Value, emit: &mut dyn FnMut(Event));
    fn malformed(&mut self);
    fn accepts_partial_record(&self) -> bool {
        false
    }
    fn finish(self) -> io::Result<Output>;
    /// Usage reported so far, available even when `finish` fails: a turn that
    /// ends with an error or is stopped still consumed tokens.
    fn usage(&self) -> Usage {
        Usage::default()
    }
}

pub const MAX_RECORD_BYTES: usize = 1_048_576;

/// `emit` behind a fence: once a decoder rejects the tools, no activity it
/// decodes afterwards reaches the caller, so a forbidden call's result, or a
/// message built on it, is never recorded. A decoder rejects before it emits
/// the record's own activity.
fn fenced(mut emit: impl FnMut(Event)) -> impl FnMut(Event) {
    let mut closed = false;
    move |event| match event {
        Event::RejectedTools => {
            closed = true;
            emit(Event::RejectedTools)
        }
        Event::Activity(_) if closed => {}
        Event::Activity(activity) => emit(Event::Activity(activity)),
    }
}

/// Reuses one bounded buffer and parses each record once. No transcript retention,
/// queues, background tasks, cloned JSON trees or allocation per input chunk.
pub fn json_lines(reader: impl Read, decoder: impl Decoder, emit: impl FnMut(Event)) -> io::Result<Output> {
    json_lines_usage(reader, decoder, emit).0
}
/// [`json_lines`] plus the usage the provider reported, also on failure.
pub fn json_lines_usage(
    reader: impl Read,
    decoder: impl Decoder,
    emit: impl FnMut(Event),
) -> (io::Result<Output>, Usage) {
    json_lines_live(reader, decoder, emit, |_| {})
}
/// [`json_lines_usage`] that also reports the usage so far whenever a record
/// changes its token counts, so a running turn can show live totals.
pub fn json_lines_live(
    reader: impl Read,
    mut decoder: impl Decoder,
    emit: impl FnMut(Event),
    mut progress: impl FnMut(&Usage),
) -> (io::Result<Output>, Usage) {
    let mut emit = fenced(emit);
    let mut seen = None;
    let mut reader = reader;
    let mut line = Vec::new();
    let mut oversized = false;
    let mut chunk = [0; 8192];
    loop {
        let length = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return (Err(e), decoder.usage()),
        };
        for &byte in &chunk[..length] {
            if byte == b'\n' {
                record(&line, oversized, &mut decoder, &mut emit);
                let now = decoder.usage();
                if now.tokens != seen {
                    seen = now.tokens;
                    progress(&now);
                }
                line.clear();
                oversized = false;
            } else if !oversized {
                if line.len() < MAX_RECORD_BYTES {
                    line.push(byte);
                } else {
                    oversized = true;
                    line.clear();
                }
            }
        }
    }
    if oversized || !line.is_empty() {
        if decoder.accepts_partial_record() {
            record(&line, oversized, &mut decoder, &mut emit);
        } else {
            decoder.malformed();
        }
    }
    let usage = decoder.usage();
    (decoder.finish(), usage)
}
fn record(line: &[u8], oversized: bool, decoder: &mut impl Decoder, emit: &mut dyn FnMut(Event)) {
    if oversized {
        decoder.malformed();
    } else if !line.is_empty() {
        match serde_json::from_slice(line) {
            Ok(value) => decoder.decode(&value, emit),
            Err(_) => decoder.malformed(),
        }
    }
}
