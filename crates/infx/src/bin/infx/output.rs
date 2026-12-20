//! What `infx run` writes, and the status the CLI exits with.

use crate::{options::Output, stop::Stop};
use infx::{Error, Event, MessageText, Result, RpcError, TurnResult, Value};
use serde::Serialize;
use std::{io::Write, time::Duration};

/// The most joined text a JSON `result` line carries, as `Session::ask`
/// collects at most. Longer text is left to the event lines.
pub const MAX_RESULT_TEXT_BYTES: usize = 8 * 1024 * 1024;

/// The status the process exits with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The turn ended `end_turn`, help or the version was printed, or
    /// `infx acp` ended normally.
    Done,
    /// A failure after the command line was accepted, a turn that ended
    /// any other way than the ones below, or an unclean shutdown.
    Failed,
    /// The command line is wrong.
    Usage,
    /// The turn reached a token or request limit.
    Limit,
    /// `--timeout` passed before the turn ended `end_turn`.
    Timeout,
    /// A signal came before the turn ended `end_turn`.
    Interrupted,
}

impl Exit {
    pub fn code(self) -> i32 {
        match self {
            Self::Done => 0,
            Self::Failed => 1,
            Self::Usage => 2,
            Self::Limit => 3,
            Self::Timeout => 124,
            Self::Interrupted => 130,
        }
    }

    /// The status of a run that `stop` ended.
    pub fn stopped(stop: Stop) -> Self {
        match stop {
            Stop::Timeout => Self::Timeout,
            Stop::Interrupt => Self::Interrupted,
        }
    }

    /// This status once the shutdown failed or was cut short: a run that
    /// had ended well ends as `unclean`, and any other status stands.
    pub fn after_unclean_shutdown(self, unclean: Self) -> Self {
        if self == Self::Done { unclean } else { self }
    }
}

/// The status for a turn fx answered, given the stop taken before its
/// reply, if any. A turn that ended `end_turn` succeeded even when a cancel
/// was already sent; otherwise a stop decides before the stop reason does.
/// `refusal` is fx's stop reason for a failed turn it did not keep, and
/// `cancelled` with no stop taken was not asked for here: both are failures.
pub fn exit_for(turn: &TurnResult, stop: Option<Stop>) -> Exit {
    match (turn.stop_reason.as_str(), stop) {
        ("end_turn", _) => Exit::Done,
        (_, Some(stop)) => Exit::stopped(stop),
        ("max_tokens" | "max_turn_requests", None) => Exit::Limit,
        (_, None) => Exit::Failed,
    }
}

/// How a run ended when it got no reply to its prompt.
#[derive(Debug)]
pub enum Ended {
    Failed(Error),
    Stopped(Stop),
}

/// What stderr says about `stop`.
pub fn stop_message(stop: Stop, timeout: Option<Duration>) -> String {
    match (stop, timeout) {
        (Stop::Timeout, Some(timeout)) => format!("timed out after {} s", timeout.as_secs()),
        (Stop::Timeout, None) => "timed out".into(),
        (Stop::Interrupt, _) => "interrupted".into(),
    }
}

/// One line of JSON output. Fields are only ever added.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Line<'a> {
    /// A harness event, with the fields of `infx::Event`.
    Event {
        sequence: u64,
        method: &'a str,
        params: &'a Value,
    },
    /// A gap in the events: this many were missed.
    Lagged { missed: u64 },
    /// The closing line of a run whose prompt got a reply. `turn` is fx's
    /// reply; `text` is null once it would pass [`MAX_RESULT_TEXT_BYTES`].
    #[serde(rename_all = "camelCase")]
    Result {
        session_id: &'a str,
        text: Option<&'a str>,
        turn: &'a TurnResult,
        missed_events: u64,
    },
    /// The closing line of a run whose prompt got none. `rpc` is there for
    /// a JSON-RPC error only.
    Error {
        message: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        rpc: Option<&'a RpcError>,
    },
}

fn write_line(out: &mut impl Write, line: &Line) -> Result<()> {
    let mut bytes = serde_json::to_vec(line)?;
    bytes.push(b'\n');
    out.write_all(&bytes)?;
    Ok(out.flush()?)
}

/// Writes `infx: <message>`. A closed stderr is not worth an error.
fn diagnose(diagnostics: &mut impl Write, message: &str) {
    let _ = writeln!(diagnostics, "infx: {message}");
}

/// Writes `infx: <message>` to stderr.
pub fn warn(message: &str) {
    diagnose(&mut std::io::stderr().lock(), message);
}

/// Writes one turn of one session: its text, or every event as JSON Lines.
pub struct Printer<O: Write, D: Write> {
    output: Output,
    out: O,
    diagnostics: D,
    session_id: String,
    joiner: MessageText,
    /// The joined text for the JSON `result` line, until it is too long.
    text: Option<String>,
    /// How many events this subscriber missed.
    missed: u64,
}

impl<O: Write, D: Write> Printer<O, D> {
    pub fn new(output: Output, session_id: &str, out: O, diagnostics: D) -> Self {
        Self {
            output,
            out,
            diagnostics,
            session_id: session_id.to_owned(),
            joiner: MessageText::new(session_id),
            text: Some(String::new()),
            missed: 0,
        }
    }

    /// Writes an event. Missed events are counted and reported, and the
    /// turn goes on: they are lost, not the run. A closed harness and a
    /// failed write, as under `| head`, are returned.
    pub fn event(&mut self, event: Result<Event>) -> Result<()> {
        let event = match event {
            Ok(event) => event,
            Err(Error::Lagged(missed)) => return self.lagged(missed),
            Err(error) => return Err(error),
        };
        let part = self.joiner.push(&event);
        match (self.output, part) {
            (Output::Text, Some(part)) => {
                self.out.write_all(part.as_bytes())?;
                self.out.flush()?;
            }
            (Output::Text, None) => {}
            (Output::Json, part) => {
                if let Some(part) = part {
                    keep(&mut self.text, &part);
                }
                let line = Line::Event {
                    sequence: event.sequence,
                    method: &event.method,
                    params: &event.params,
                };
                write_line(&mut self.out, &line)?;
            }
        }
        Ok(())
    }

    fn lagged(&mut self, missed: u64) -> Result<()> {
        self.missed = self.missed.saturating_add(missed);
        match self.output {
            Output::Text => {
                let message = format!("missed {missed} events; the output may be incomplete");
                diagnose(&mut self.diagnostics, &message);
                Ok(())
            }
            Output::Json => write_line(&mut self.out, &Line::Lagged { missed }),
        }
    }

    /// Closes the output of a turn fx answered with `turn`.
    pub fn finish(&mut self, turn: &TurnResult) -> Result<()> {
        match self.output {
            Output::Text => {
                self.out.write_all(b"\n")?;
                self.out.flush()?;
                if turn.stop_reason != "end_turn" {
                    let reason = &turn.stop_reason;
                    let message = format!("the turn ended with stop reason {reason}");
                    diagnose(&mut self.diagnostics, &message);
                }
                Ok(())
            }
            Output::Json => {
                let line = Line::Result {
                    session_id: &self.session_id,
                    text: self.text.as_deref(),
                    turn,
                    missed_events: self.missed,
                };
                write_line(&mut self.out, &line)
            }
        }
    }

    /// Writes a diagnostic line about the run.
    pub fn diagnose(&mut self, message: &str) {
        diagnose(&mut self.diagnostics, message);
    }
}

/// Adds `part` to the text of the `result` line, or gives the text up once
/// it would pass [`MAX_RESULT_TEXT_BYTES`].
fn keep(text: &mut Option<String>, part: &str) {
    match text {
        Some(kept) if kept.len() + part.len() <= MAX_RESULT_TEXT_BYTES => kept.push_str(part),
        _ => *text = None,
    }
}

/// Reports a run that got no reply to its prompt, and returns its status.
/// The diagnostic goes to stderr; JSON output also gets its closing `error`
/// line on stdout.
pub fn report(ended: &Ended, output: Output, timeout: Option<Duration>) -> Exit {
    let (mut out, mut diagnostics) = (std::io::stdout().lock(), std::io::stderr().lock());
    report_to(ended, output, timeout, &mut out, &mut diagnostics)
}

fn report_to(
    ended: &Ended,
    output: Output,
    timeout: Option<Duration>,
    out: &mut impl Write,
    diagnostics: &mut impl Write,
) -> Exit {
    let (message, rpc, exit) = match ended {
        Ended::Failed(Error::Rpc(error)) => (error.to_string(), Some(error), Exit::Failed),
        Ended::Failed(error) => (error.to_string(), None, Exit::Failed),
        Ended::Stopped(stop) => (stop_message(*stop, timeout), None, Exit::stopped(*stop)),
    };
    diagnose(diagnostics, &message);
    if output == Output::Json {
        // A closed stdout leaves nowhere to write the line.
        let line = Line::Error {
            message: &message,
            rpc,
        };
        let _ = write_line(out, &line);
    }
    exit
}

#[cfg(test)]
mod tests {
    use super::*;
    use infx::json;

    fn turn(stop_reason: &str) -> TurnResult {
        serde_json::from_value(json!({"stopReason":stop_reason,"usage":{"outputTokens":5}}))
            .unwrap()
    }

    fn update(sequence: u64, update: Value) -> Event {
        Event {
            sequence,
            method: "session/update".into(),
            params: json!({"sessionId":"s","update":update}),
        }
    }

    fn chunk(sequence: u64, message_id: &str, text: &str) -> Event {
        update(
            sequence,
            json!({"sessionUpdate":"agent_message_chunk","messageId":message_id,
                "content":{"type":"text","text":text}}),
        )
    }

    fn printer(output: Output) -> Printer<Vec<u8>, Vec<u8>> {
        Printer::new(output, "s", Vec::new(), Vec::new())
    }

    fn lines(bytes: &[u8]) -> Vec<Value> {
        let text = std::str::from_utf8(bytes).unwrap();
        assert!(text.is_empty() || text.ends_with('\n'), "{text:?}");
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn the_exit_status_follows_the_turn_and_the_stop() {
        let stops = [None, Some(Stop::Timeout), Some(Stop::Interrupt)];
        let exits = |reason: &str| stops.map(|stop| exit_for(&turn(reason), stop));
        // A turn that ended normally succeeded, even after a cancel was sent.
        assert_eq!(exits("end_turn"), [Exit::Done; 3]);
        for (reason, alone) in [
            ("cancelled", Exit::Failed),
            ("refusal", Exit::Failed),
            ("max_tokens", Exit::Limit),
            ("max_turn_requests", Exit::Limit),
            ("something_new", Exit::Failed),
        ] {
            let expected = [alone, Exit::Timeout, Exit::Interrupted];
            assert_eq!(exits(reason), expected, "{reason}");
        }
        let all = [Exit::Done, Exit::Failed, Exit::Usage, Exit::Limit];
        assert_eq!(all.map(Exit::code), [0, 1, 2, 3]);
        assert_eq!(Exit::Timeout.code(), 124);
        assert_eq!(Exit::Interrupted.code(), 130);
    }

    #[test]
    fn an_unclean_shutdown_changes_only_a_run_that_ended_well() {
        for (exit, unclean, expected) in [
            (Exit::Done, Exit::Failed, Exit::Failed),
            (Exit::Done, Exit::Interrupted, Exit::Interrupted),
            (Exit::Limit, Exit::Failed, Exit::Limit),
            (Exit::Timeout, Exit::Interrupted, Exit::Timeout),
        ] {
            assert_eq!(exit.after_unclean_shutdown(unclean), expected);
        }
    }

    #[test]
    fn text_output_keeps_two_messages_apart() {
        let mut printer = printer(Output::Text);
        let events = [
            chunk(1, "m1", "Looking."),
            update(
                2,
                json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"Read"}),
            ),
            chunk(3, "m2", "| File |"),
        ];
        for event in events {
            printer.event(Ok(event)).unwrap();
        }
        printer.finish(&turn("end_turn")).unwrap();
        assert_eq!(printer.out, b"Looking.\n\n| File |\n");
        assert!(printer.diagnostics.is_empty());
    }

    #[test]
    fn text_output_names_a_stop_reason_that_is_not_end_turn() {
        let mut printer = printer(Output::Text);
        printer.event(Ok(chunk(1, "m1", "Half an ans"))).unwrap();
        printer.finish(&turn("max_tokens")).unwrap();
        assert_eq!(printer.out, b"Half an ans\n");
        assert_eq!(
            printer.diagnostics,
            b"infx: the turn ended with stop reason max_tokens\n"
        );
    }

    #[test]
    fn json_output_is_every_event_and_one_result_line() {
        let mut printer = printer(Output::Json);
        let tool = json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"Read"});
        printer.event(Ok(chunk(4, "m1", "Looking."))).unwrap();
        printer.event(Ok(update(5, tool.clone()))).unwrap();
        printer.event(Ok(chunk(6, "m2", "Found it."))).unwrap();
        printer.finish(&turn("end_turn")).unwrap();
        assert!(printer.diagnostics.is_empty());
        let lines = lines(&printer.out);
        assert_eq!(lines.len(), 4);
        assert_eq!(
            lines[1],
            json!({"type":"event","sequence":5,"method":"session/update",
                "params":{"sessionId":"s","update":tool}})
        );
        assert_eq!(lines[0]["params"]["update"]["content"]["text"], "Looking.");
        assert_eq!(
            lines[3],
            json!({"type":"result","sessionId":"s","text":"Looking.\n\nFound it.",
                "turn":{"stopReason":"end_turn","usage":{"outputTokens":5}},"missedEvents":0})
        );
        // The type comes first, so a reader can tell a line by its start.
        let text = String::from_utf8(printer.out).unwrap();
        assert!(
            text.lines()
                .take(3)
                .all(|line| line.starts_with(r#"{"type":"event","#))
        );
        assert!(
            text.lines()
                .nth(3)
                .unwrap()
                .starts_with(r#"{"type":"result","#)
        );
    }

    #[test]
    fn missed_events_are_reported_and_the_turn_goes_on() {
        let mut json = printer(Output::Json);
        json.event(Err(Error::Lagged(7))).unwrap();
        json.event(Ok(chunk(9, "m1", "Late."))).unwrap();
        json.finish(&turn("end_turn")).unwrap();
        let lines = lines(&json.out);
        assert_eq!(lines[0], json!({"type":"lagged","missed":7}));
        assert_eq!(lines[2]["missedEvents"], 7);
        assert_eq!(lines[2]["text"], "Late.");
        assert!(json.diagnostics.is_empty());

        let mut text = printer(Output::Text);
        text.event(Err(Error::Lagged(7))).unwrap();
        text.event(Err(Error::Lagged(2))).unwrap();
        text.event(Ok(chunk(12, "m1", "Late."))).unwrap();
        assert_eq!(text.missed, 9);
        assert_eq!(text.out, b"Late.");
        assert_eq!(
            String::from_utf8(text.diagnostics).unwrap(),
            "infx: missed 7 events; the output may be incomplete\n\
             infx: missed 2 events; the output may be incomplete\n"
        );
        // A closed harness is an error, not a gap.
        assert!(matches!(
            printer(Output::Json).event(Err(Error::Closed)),
            Err(Error::Closed)
        ));
    }

    #[test]
    fn text_over_the_limit_is_null_in_the_result_line() {
        let mut printer = printer(Output::Json);
        let half = "x".repeat(MAX_RESULT_TEXT_BYTES / 2);
        printer.event(Ok(chunk(1, "m1", &half))).unwrap();
        printer.event(Ok(chunk(2, "m1", &half))).unwrap();
        assert_eq!(printer.text.as_ref().unwrap().len(), MAX_RESULT_TEXT_BYTES);
        printer.event(Ok(chunk(3, "m1", "y"))).unwrap();
        // Text that would fit again does not bring a partial text back.
        printer.event(Ok(chunk(4, "m1", "z"))).unwrap();
        printer.out.clear();
        printer.finish(&turn("end_turn")).unwrap();
        let lines = lines(&printer.out);
        assert!(lines[0]["text"].is_null(), "{}", lines[0]["type"]);
        assert_eq!(lines[0]["type"], "result");
    }

    #[test]
    fn a_run_without_a_reply_ends_with_an_error_line() {
        let report = |ended: Ended, output: Output| {
            let (mut out, mut diagnostics) = (Vec::new(), Vec::new());
            let timeout = Some(Duration::from_secs(5));
            let exit = report_to(&ended, output, timeout, &mut out, &mut diagnostics);
            (exit, lines(&out), String::from_utf8(diagnostics).unwrap())
        };
        let failed = || Ended::Failed(Error::Invalid("no model".into()));
        let (exit, lines, diagnostics) = report(failed(), Output::Json);
        assert_eq!(exit, Exit::Failed);
        assert_eq!(lines, [json!({"type":"error","message":"no model"})]);
        assert_eq!(diagnostics, "infx: no model\n");
        // Text output has no closing line: the diagnostic says it all.
        let (exit, lines, diagnostics) = report(failed(), Output::Text);
        assert_eq!((exit, lines.len()), (Exit::Failed, 0));
        assert_eq!(diagnostics, "infx: no model\n");

        let rpc = RpcError {
            code: -32603,
            message: "Model request failed".into(),
            data: None,
        };
        let (exit, lines, _) = report(Ended::Failed(Error::Rpc(rpc)), Output::Json);
        assert_eq!(exit, Exit::Failed);
        assert_eq!(
            lines,
            [
                json!({"type":"error","message":"Model request failed (RPC -32603)",
                "rpc":{"code":-32603,"message":"Model request failed"}})
            ]
        );

        let (exit, lines, diagnostics) = report(Ended::Stopped(Stop::Timeout), Output::Json);
        assert_eq!(exit, Exit::Timeout);
        assert_eq!(
            lines,
            [json!({"type":"error","message":"timed out after 5 s"})]
        );
        assert_eq!(diagnostics, "infx: timed out after 5 s\n");
        let (exit, lines, diagnostics) = report(Ended::Stopped(Stop::Interrupt), Output::Text);
        assert_eq!((exit, lines.len()), (Exit::Interrupted, 0));
        assert_eq!(diagnostics, "infx: interrupted\n");
    }
}
