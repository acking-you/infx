//! `infx run`: one prompt, printed as it streams.

use crate::{
    options::Output,
    output::{Ended, Exit, Printer, exit_for, stop_message},
    stop::{STOP_GRACE, Stop, Stops},
};
use infx::{Error, Events, Harness, Result, Session, TurnResult};
use std::{io::Write, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt};

/// The most a prompt read from standard input may hold. The limit that
/// applies in the end is fx's: the prompt, escaped as JSON inside its
/// `session/prompt` request, must fit one 8 MiB ACP frame.
pub const MAX_PROMPT_BYTES: usize = 8 * 1024 * 1024;

/// The prompt to send: `argument`, or standard input read to its end when
/// `argument` is `-`.
pub async fn prompt_text(argument: &str, stops: &mut Stops) -> std::result::Result<String, Ended> {
    if argument != "-" {
        return Ok(argument.to_owned());
    }
    tokio::select! {
        prompt = read_prompt(tokio::io::stdin()) => prompt.map_err(Ended::Failed),
        stop = stops.next() => Err(Ended::Stopped(stop)),
    }
}

/// Reads `input` to its end, keeping one byte past the limit to see it
/// passed.
async fn read_prompt(input: impl AsyncRead + Unpin) -> Result<String> {
    let mut bytes = Vec::new();
    input
        .take(MAX_PROMPT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    prompt_from(bytes)
}

/// The prompt that `bytes` from standard input hold: UTF-8 of at most
/// [`MAX_PROMPT_BYTES`], without the white space around it, and not empty.
fn prompt_from(bytes: Vec<u8>) -> Result<String> {
    if bytes.len() > MAX_PROMPT_BYTES {
        return Err(Error::Invalid(
            "the prompt on standard input exceeds 8 MiB".into(),
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| Error::Invalid("the prompt on standard input is not UTF-8".into()))?;
    match text.trim() {
        "" => Err(Error::Invalid(
            "the prompt on standard input is empty".into(),
        )),
        prompt => Ok(prompt.to_owned()),
    }
}

/// Runs one prompt in a new session and writes it as `output` asks. Gives
/// the exit status once fx has answered, or how the run ended without an
/// answer. A stop cancels the turn, which then has [`STOP_GRACE`] to
/// answer.
pub async fn turn(
    harness: &Harness,
    prompt: String,
    output: Output,
    timeout: Option<Duration>,
    stops: &mut Stops,
) -> std::result::Result<Exit, Ended> {
    // Subscribed before the session exists, so its first updates are seen.
    let mut events = harness.subscribe();
    let session = tokio::select! {
        session = harness.session() => session.map_err(Ended::Failed)?,
        stop = stops.next() => return Err(Ended::Stopped(stop)),
    };
    let mut printer = Printer::new(output, session.id(), std::io::stdout(), std::io::stderr());
    let (reply, stop) = reply(&session, prompt, &mut events, &mut printer, stops).await?;
    let turn = match (reply, stop) {
        (Ok(turn), _) => turn,
        (Err(_), Some(stop)) => return Err(Ended::Stopped(stop)),
        (Err(error), None) => return Err(Ended::Failed(error)),
    };
    drain(&mut events, &mut printer).map_err(Ended::Failed)?;
    printer.finish(&turn).map_err(Ended::Failed)?;
    let exit = exit_for(&turn, stop);
    // A stop that did not decide the status needs no line: the turn ended
    // normally before the cancel reached it.
    if let Some(stop) = stop.filter(|stop| exit == Exit::stopped(*stop)) {
        printer.diagnose(&stop_message(stop, timeout));
    }
    Ok(exit)
}

/// Sends the prompt and writes events until fx answers. Returns fx's
/// answer and the stop taken meanwhile, if any. The first stop cancels the
/// turn; a second one, or [`STOP_GRACE`] without an answer, ends the wait.
async fn reply<O: Write, D: Write>(
    session: &Session,
    prompt: String,
    events: &mut Events,
    printer: &mut Printer<O, D>,
    stops: &mut Stops,
) -> std::result::Result<(Result<TurnResult>, Option<Stop>), Ended> {
    let reply = session.prompt(prompt);
    tokio::pin!(reply);
    let mut stop = None;
    let grace = tokio::time::sleep(STOP_GRACE);
    tokio::pin!(grace);
    loop {
        tokio::select! {
            result = &mut reply => return Ok((result, stop)),
            next = stops.next() => {
                if let Some(first) = stop {
                    return Err(Ended::Stopped(first));
                }
                // A cancel that cannot be queued still ends the CLI.
                if session.cancel().is_err() {
                    return Err(Ended::Stopped(next));
                }
                stop = Some(next);
                grace.as_mut().reset(tokio::time::Instant::now() + STOP_GRACE);
            },
            () = &mut grace, if stop.is_some() => {
                if let Some(first) = stop {
                    return Err(Ended::Stopped(first));
                }
            },
            event = events.recv() => printer.event(event).map_err(Ended::Failed)?,
        }
    }
}

/// Writes the events that were queued when fx answered. Missed events are
/// counted; a harness that closed right after answering has nothing more
/// to give.
fn drain<O: Write, D: Write>(events: &mut Events, printer: &mut Printer<O, D>) -> Result<()> {
    loop {
        match events.try_recv() {
            Ok(Some(event)) => printer.event(Ok(event))?,
            Ok(None) | Err(Error::Closed) => return Ok(()),
            Err(error) => printer.event(Err(error))?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piped_prompt_is_trimmed_utf8_within_the_limit() {
        assert_eq!(
            prompt_from(b"\n  Explain this.\r\n".to_vec()).unwrap(),
            "Explain this."
        );
        assert_eq!(prompt_from(b"a\n\nb".to_vec()).unwrap(), "a\n\nb");
        let message = |bytes: Vec<u8>| prompt_from(bytes).unwrap_err().to_string();
        assert!(message(Vec::new()).contains("is empty"));
        assert!(message(b" \n\t".to_vec()).contains("is empty"));
        assert!(message(vec![0xff, 0xfe]).contains("not UTF-8"));
        assert!(prompt_from(vec![b'x'; MAX_PROMPT_BYTES]).is_ok());
        assert!(message(vec![b'x'; MAX_PROMPT_BYTES + 1]).contains("exceeds 8 MiB"));
    }

    #[tokio::test]
    async fn standard_input_is_read_to_its_end_and_no_further_than_the_limit() {
        assert_eq!(read_prompt(&b"hello\n"[..]).await.unwrap(), "hello");
        // Input without an end is refused once it passes the limit.
        let endless = tokio::io::repeat(b'x');
        let error = read_prompt(endless).await.unwrap_err().to_string();
        assert!(error.contains("exceeds 8 MiB"), "{error}");
    }
}
