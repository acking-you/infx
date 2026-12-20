//! Collects the answer text of one turn for `Session::ask`.

use crate::{Error, Event, Events, MessageText, Result};
use std::collections::VecDeque;

/// The most text `Session::ask` collects.
const MAX_ANSWER: usize = 8 * 1024 * 1024;

fn push_text(text: &mut String, chunk: &str) -> Result<()> {
    if text.len() + chunk.len() > MAX_ANSWER {
        return Err(Error::Invalid(
            "collected answer exceeds 8 MiB; use streaming".into(),
        ));
    }
    text.push_str(chunk);
    Ok(())
}

/// The answer text `Session::ask` has collected for its turn.
pub(super) struct Collected {
    joiner: MessageText,
    text: String,
    /// This session's chunks from before the prompt was queued, as sequence
    /// number, message ID and text. Whether they are the turn's is unknown
    /// until then, so at most 8 MiB of text waits here; the oldest goes
    /// first, as it is the earlier turn's.
    early: VecDeque<(u64, Option<String>, String)>,
    /// The bytes of text in `early`.
    early_bytes: usize,
    /// The number of the turn's first event, once the prompt is queued.
    /// Events numbered below it belong to an earlier turn.
    pub(super) first: Option<u64>,
    /// Once fx has answered, events from here on are a later turn's.
    pub(super) end: u64,
}

impl Collected {
    pub(super) fn new(session_id: &str) -> Self {
        Self {
            joiner: MessageText::new(session_id),
            text: String::new(),
            early: VecDeque::new(),
            early_bytes: 0,
            first: None,
            end: u64::MAX,
        }
    }

    /// The prompt is queued and its events start at `first`, which is
    /// `u64::MAX` for a prompt that never was: it has no events of its own.
    pub(super) fn queued(&mut self, first: u64) -> Result<()> {
        self.first = Some(first);
        self.take_early(first)
    }

    /// Collects an event received while the turn runs.
    pub(super) fn event(&mut self, event: &Event) -> Result<()> {
        match self.first {
            Some(first) => self.collect(first, event),
            None => {
                self.hold(event);
                Ok(())
            }
        }
    }

    /// The turn's text, once fx has answered the prompt whose events start
    /// at `first`: what was collected, and what still waits in `events`.
    pub(super) fn finish(mut self, first: u64, events: &mut Events) -> Result<String> {
        self.take_early(first)?;
        // A harness that closed right after answering has nothing more to
        // give; the answer stands.
        loop {
            match events.try_recv() {
                Ok(Some(event)) if event.sequence >= self.end => break,
                Ok(Some(event)) => self.collect(first, &event)?,
                Ok(None) | Err(Error::Closed) => break,
                Err(error) => return Err(error),
            }
        }
        Ok(self.text)
    }

    /// Collects `event`'s text if the turn that starts at `first` sent it.
    /// An event outside the turn never reaches the joiner, so an earlier
    /// turn's text cannot put a separator before this turn's answer.
    fn collect(&mut self, first: u64, event: &Event) -> Result<()> {
        if !(first..self.end).contains(&event.sequence) {
            return Ok(());
        }
        let Some((message_id, chunk)) = self.joiner.chunk(event) else {
            return Ok(());
        };
        let joined = self.joiner.join(message_id, chunk);
        push_text(&mut self.text, &joined)
    }

    /// Keeps `event`'s text until the prompt is queued.
    fn hold(&mut self, event: &Event) {
        if event.sequence >= self.end {
            return;
        }
        let Some((message_id, chunk)) = self.joiner.chunk(event) else {
            return;
        };
        if chunk.is_empty() {
            return;
        }
        self.early_bytes += chunk.len();
        let message_id = message_id.map(str::to_owned);
        self.early
            .push_back((event.sequence, message_id, chunk.to_owned()));
        while self.early_bytes > MAX_ANSWER {
            let (_, _, dropped) = self.early.pop_front().unwrap();
            self.early_bytes -= dropped.len();
        }
    }

    /// Collects the held text that the turn starting at `first` sent, in
    /// order, and drops the rest.
    fn take_early(&mut self, first: u64) -> Result<()> {
        self.early_bytes = 0;
        for (sequence, message_id, chunk) in std::mem::take(&mut self.early) {
            if (first..self.end).contains(&sequence) {
                let joined = self.joiner.join(message_id.as_deref(), &chunk);
                push_text(&mut self.text, &joined)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chunk(sequence: u64, message_id: &str, text: &str) -> Event {
        Event {
            sequence,
            method: "session/update".into(),
            params: json!({"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk",
                "messageId":message_id,"content":{"type":"text","text":text}}}),
        }
    }

    #[test]
    fn an_earlier_turns_text_adds_no_separator() {
        // Held before the prompt is queued, and received after it.
        let mut collected = Collected::new("s");
        collected.event(&chunk(3, "old", "Earlier.")).unwrap();
        collected.queued(5).unwrap();
        collected
            .event(&chunk(4, "old", " Still earlier."))
            .unwrap();
        collected.event(&chunk(5, "m1", "Answer.")).unwrap();
        assert_eq!(collected.text, "Answer.");
    }

    #[test]
    fn held_text_of_the_turn_is_joined_in_order() {
        let mut collected = Collected::new("s");
        collected.event(&chunk(4, "old", "Earlier.")).unwrap();
        collected.event(&chunk(5, "m1", "Looking.")).unwrap();
        collected.event(&chunk(6, "m2", "Found")).unwrap();
        collected.queued(5).unwrap();
        assert!(collected.early.is_empty() && collected.early_bytes == 0);
        collected.event(&chunk(7, "m2", " it.")).unwrap();
        assert_eq!(collected.text, "Looking.\n\nFound it.");
    }

    #[test]
    fn text_after_the_answer_belongs_to_a_later_turn() {
        let mut collected = Collected::new("s");
        collected.event(&chunk(5, "m1", "Answer.")).unwrap();
        collected.event(&chunk(8, "m2", "Held, later.")).unwrap();
        collected.end = 8;
        collected.event(&chunk(9, "m2", "Not held.")).unwrap();
        collected.queued(5).unwrap();
        collected.event(&chunk(10, "m3", "Later.")).unwrap();
        assert_eq!(collected.text, "Answer.");
        // A prompt that was never queued has no text of its own.
        let mut collected = Collected::new("s");
        collected.event(&chunk(5, "m1", "Another turn's.")).unwrap();
        collected.queued(u64::MAX).unwrap();
        assert_eq!(collected.text, "");
    }

    #[test]
    fn held_text_is_bounded_and_the_oldest_goes_first() {
        let mut collected = Collected::new("s");
        let large = "x".repeat(MAX_ANSWER / 2 + 1);
        collected.event(&chunk(1, "m1", &large)).unwrap();
        collected.event(&chunk(2, "m1", "")).unwrap();
        collected.event(&chunk(3, "m2", &large)).unwrap();
        assert_eq!(collected.early.len(), 1);
        assert_eq!(collected.early_bytes, large.len());
        collected.queued(1).unwrap();
        assert_eq!(collected.text.len(), large.len());
        // More than 8 MiB of the turn's own text is an error.
        assert!(collected.event(&chunk(4, "m2", &large)).is_err());
    }
}
