//! Joins the text of a turn's agent messages as it streams.

use crate::Event;
use std::borrow::Cow;

/// The most line breaks that count toward a blank line.
const BLANK_LINE: usize = 2;

/// Joins the streamed text of one session's agent messages, with one blank
/// line between two messages.
///
/// fx sends an answer as `agent_message_chunk` updates. A turn can hold
/// several messages, such as the text before a tool call and the text after
/// it, and fx puts no line break between them. Give [`push`](Self::push)
/// every event of a turn and print what it returns. Use a new `MessageText`
/// for each turn, so the first message of a turn gets no separator.
///
/// ```
/// use infx::{Event, MessageText, json};
///
/// let chunk = |id: &str, text: &str| Event {
///     sequence: 1,
///     method: "session/update".into(),
///     params: json!({"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk",
///         "messageId":id,"content":{"type":"text","text":text}}}),
/// };
/// let mut text = MessageText::new("s");
/// let mut answer = String::new();
/// for event in [chunk("m1", "Looking."), chunk("m2", "Found it.")] {
///     if let Some(part) = text.push(&event) {
///         answer.push_str(&part);
///     }
/// }
/// assert_eq!(answer, "Looking.\n\nFound it.");
/// ```
#[derive(Debug, Clone)]
pub struct MessageText {
    session_id: String,
    /// The message the last chunk with an ID belonged to.
    message_id: Option<String>,
    /// Whether any text other than line breaks was returned.
    started: bool,
    /// Whether a new message began and its separator is still owed.
    boundary: bool,
    /// The line breaks the returned text ends with, at most [`BLANK_LINE`].
    trailing: usize,
}

impl MessageText {
    /// Joins the messages of the session `session_id`.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            message_id: None,
            started: false,
            boundary: false,
            trailing: 0,
        }
    }

    /// The text to append for `event`: its chunk, after the line breaks that
    /// set it one blank line apart from an earlier message. `None`, with no
    /// change to the joiner, for an event of another session, an update that
    /// is not an `agent_message_chunk`, and content that is not text.
    pub fn push<'a>(&mut self, event: &'a Event) -> Option<Cow<'a, str>> {
        let (message_id, text) = self.chunk(event)?;
        Some(self.join(message_id, text))
    }

    /// The message ID and text `event` carries for this session, if it is
    /// an agent message chunk with text.
    pub(crate) fn chunk<'a>(&self, event: &'a Event) -> Option<(Option<&'a str>, &'a str)> {
        if event.params["sessionId"] != self.session_id.as_str() {
            return None;
        }
        let update = &event.params["update"];
        if update["sessionUpdate"] != "agent_message_chunk" {
            return None;
        }
        let text = update["content"]["text"].as_str()?;
        Some((update["messageId"].as_str(), text))
    }

    /// `text`, a chunk of the message `message_id`, after the separator it
    /// needs. The rule is the one `fx ask` prints by:
    ///
    /// 1. A chunk whose ID differs from the last one starts a message, and a
    ///    separator is owed if text came before. A chunk without an ID
    ///    never starts one.
    /// 2. Line breaks alone are returned as they are and count for the text
    ///    after them; an owed separator stays owed.
    /// 3. Other text pays an owed separator: what is missing for one blank
    ///    line, given the line breaks before it and the ones it starts with.
    pub(crate) fn join<'a>(&mut self, message_id: Option<&str>, text: &'a str) -> Cow<'a, str> {
        if let Some(id) = message_id {
            if self.message_id.as_deref() != Some(id) {
                self.boundary = self.started;
                self.message_id = Some(id.to_owned());
            }
        }
        let content = text.trim_start_matches(['\r', '\n']);
        if content.is_empty() {
            self.trailing = BLANK_LINE.min(self.trailing + line_breaks(text));
            return Cow::Borrowed(text);
        }
        let separator = if self.boundary {
            let leading = line_breaks(&text[..text.len() - content.len()]);
            &"\n\n"[BLANK_LINE.min(self.trailing + leading)..]
        } else {
            ""
        };
        self.boundary = false;
        self.started = true;
        let ending = &content[content.trim_end_matches(['\r', '\n']).len()..];
        self.trailing = BLANK_LINE.min(line_breaks(ending));
        if separator.is_empty() {
            Cow::Borrowed(text)
        } else {
            Cow::Owned([separator, text].concat())
        }
    }
}

/// How many line breaks `text` holds, with `\r\n` as one.
fn line_breaks(text: &str) -> usize {
    text.bytes().filter(|byte| *byte == b'\n').count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn update(session: &str, update: serde_json::Value) -> Event {
        Event {
            sequence: 1,
            method: "session/update".into(),
            params: json!({"sessionId":session,"update":update}),
        }
    }

    fn chunk(id: Option<&str>, text: &str) -> Event {
        let mut body =
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}});
        if let Some(id) = id {
            body["messageId"] = json!(id);
        }
        update("s", body)
    }

    /// What a turn of `chunks`, as (message ID, text), joins to.
    fn joined(chunks: &[(Option<&str>, &str)]) -> String {
        let mut text = MessageText::new("s");
        chunks
            .iter()
            .map(|(id, part)| text.push(&chunk(*id, part)).unwrap().into_owned())
            .collect()
    }

    #[test]
    fn chunks_of_one_message_are_concatenated() {
        assert_eq!(
            joined(&[(Some("m1"), "Hel"), (Some("m1"), "lo"), (Some("m1"), ".")]),
            "Hello."
        );
        // Line breaks inside a message stay as the model wrote them.
        assert_eq!(
            joined(&[
                (Some("m1"), "a\n"),
                (Some("m1"), "b\n\n\n"),
                (Some("m1"), "c")
            ]),
            "a\nb\n\n\nc"
        );
    }

    #[test]
    fn a_new_message_after_text_starts_one_blank_line_below() {
        assert_eq!(
            joined(&[(Some("m1"), "Looking."), (Some("m2"), "Found it.")]),
            "Looking.\n\nFound it."
        );
        assert_eq!(
            joined(&[(Some("m1"), "a"), (Some("m2"), "b"), (Some("m3"), "c")]),
            "a\n\nb\n\nc"
        );
        // Going back to an earlier ID is a new message as well.
        assert_eq!(
            joined(&[(Some("m1"), "a"), (Some("m2"), "b"), (Some("m1"), "c")]),
            "a\n\nb\n\nc"
        );
    }

    #[test]
    fn line_breaks_already_there_count_toward_the_blank_line() {
        // One trailing and one leading line break are the blank line.
        assert_eq!(
            joined(&[(Some("m1"), "a\n"), (Some("m2"), "\nb")]),
            "a\n\nb"
        );
        assert_eq!(joined(&[(Some("m1"), "a\n"), (Some("m2"), "b")]), "a\n\nb");
        assert_eq!(
            joined(&[(Some("m1"), "a\n\n"), (Some("m2"), "b")]),
            "a\n\nb"
        );
        assert_eq!(
            joined(&[(Some("m1"), "a\r\n"), (Some("m2"), "\r\nb")]),
            "a\r\n\r\nb"
        );
        // More than a blank line is left as it is.
        assert_eq!(
            joined(&[(Some("m1"), "a\n\n\n"), (Some("m2"), "b")]),
            "a\n\n\nb"
        );
    }

    #[test]
    fn a_line_break_chunk_under_the_new_id_keeps_the_separator_owed() {
        // fx sends its own text this way: "\n" under the new ID, then text.
        assert_eq!(
            joined(&[(Some("m1"), "a"), (Some("m2"), "\n"), (Some("m2"), "b")]),
            "a\n\nb"
        );
        assert_eq!(
            joined(&[
                (Some("m1"), "a"),
                (Some("m2"), "\r\n"),
                (Some("m2"), "\n"),
                (Some("m2"), "b")
            ]),
            "a\r\n\nb"
        );
        // Line breaks in a chunk of their own add to the ones before them.
        assert_eq!(
            joined(&[(Some("m1"), "a\n"), (Some("m1"), "\n"), (Some("m2"), "b")]),
            "a\n\nb"
        );
    }

    #[test]
    fn a_blank_line_fx_leads_a_message_with_is_not_doubled() {
        assert_eq!(
            joined(&[(Some("m1"), "a"), (Some("m2"), "\n\nb")]),
            "a\n\nb"
        );
        assert_eq!(
            joined(&[(Some("m1"), "a\n"), (Some("m2"), "\n\nb")]),
            "a\n\n\nb"
        );
    }

    #[test]
    fn other_events_return_nothing_and_change_nothing() {
        let mut text = MessageText::new("s");
        assert_eq!(text.push(&chunk(Some("m1"), "a")).unwrap(), "a");
        let before = format!("{text:?}");
        let ignored = [
            update(
                "other",
                json!({"sessionUpdate":"agent_message_chunk","messageId":"m2","content":{"type":"text","text":"x"}}),
            ),
            update(
                "s",
                json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"Read","messageId":"m2"}),
            ),
            update(
                "s",
                json!({"sessionUpdate":"agent_thought_chunk","messageId":"m2","content":{"type":"text","text":"x"}}),
            ),
            update(
                "s",
                json!({"sessionUpdate":"agent_message_chunk","messageId":"m2","content":{"type":"image","data":"x"}}),
            ),
            Event {
                sequence: 2,
                method: "fx/notice".into(),
                params: json!({"sessionId":"s"}),
            },
        ];
        for event in &ignored {
            assert!(text.push(event).is_none(), "{event:?}");
            assert_eq!(format!("{text:?}"), before, "{event:?}");
        }
        // The message is still the first one, so no separator is added.
        assert_eq!(text.push(&chunk(Some("m1"), "b")).unwrap(), "b");
    }

    #[test]
    fn chunks_without_an_id_are_concatenated() {
        assert_eq!(joined(&[(None, "a"), (None, "b"), (None, "c")]), "abc");
        // A chunk without an ID belongs to the message before it.
        assert_eq!(
            joined(&[(Some("m1"), "a"), (None, "b"), (Some("m1"), "c")]),
            "abc"
        );
    }

    #[test]
    fn the_first_message_gets_no_separator() {
        assert_eq!(joined(&[(Some("m1"), "a")]), "a");
        // Line breaks alone are not text a later message is set apart from.
        assert_eq!(joined(&[(Some("m1"), "\n"), (Some("m2"), "a")]), "\na");
        assert_eq!(joined(&[(Some("m1"), ""), (Some("m2"), "a")]), "a");
    }

    #[test]
    fn text_is_borrowed_unless_a_separator_is_added() {
        let mut text = MessageText::new("s");
        let first = chunk(Some("m1"), "a");
        assert!(matches!(text.push(&first), Some(Cow::Borrowed("a"))));
        let second = chunk(Some("m2"), "b");
        assert!(matches!(text.push(&second), Some(Cow::Owned(_))));
        let third = chunk(Some("m3"), "\n\nc");
        assert!(matches!(text.push(&third), Some(Cow::Borrowed("\n\nc"))));
    }
}
