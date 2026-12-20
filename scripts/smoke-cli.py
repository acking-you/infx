#!/usr/bin/env python3
"""Exercise the real CLI against local model and ACP transports."""
import asyncio
import json
import os
import pathlib
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

binary = str(pathlib.Path(sys.argv[1]).resolve())


# How long the CLI gives each wait after a stop (`STOP_GRACE`), in seconds.
STOP_GRACE = 10
NOTE = "smoke-note.txt"
TWO_MESSAGES = "Reading the note.\n\nThe note says SMOKE_NOTE_OK."
# A place in a reply where the model holds its stream until teardown.
HOLD = object()


def completed():
    return {"type": "response.completed", "response": {"status": "completed",
            "usage": {"input_tokens": 3, "output_tokens": 2}}}


def text_event(text):
    return {"type": "response.output_text.delta", "item_id": "answer", "output_index": 0,
            "content_index": 0, "delta": text}


def tool_events(name, arguments, index=0):
    return [
        {"type": "response.output_item.added", "output_index": index,
         "item": {"type": "function_call", "id": "tool_1", "call_id": "call_1", "name": name}},
        {"type": "response.function_call_arguments.done", "item_id": "tool_1", "call_id": "call_1",
         "output_index": index, "arguments": json.dumps(arguments)},
    ]


class Fixture(ThreadingHTTPServer):
    """A Responses model that picks its reply by a marker in the prompt."""
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Model)
        self.errors = []
        self.requests = []
        self.started = threading.Event()
        self.release = threading.Event()

    def reply(self, body):
        self.requests.append(body)
        conversation = json.dumps(body["input"])
        # fx may review a tool call with a model request of its own.
        if "permission_decision" in json.dumps(body.get("tools", [])):
            return tool_events("permission_decision", {"risk": "low", "decision": "clear",
                               "rationale": "explicit smoke request"}) + [completed()]
        if "SMOKE_TWO_MESSAGES" in conversation:
            outputs = [item for item in body["input"] if item.get("type") == "function_call_output"]
            if not outputs:
                assert any(tool.get("name") == "read_file" for tool in body["tools"]), body["tools"]
                return ([text_event("Reading the note.")]
                        + tool_events("read_file", {"path": NOTE}, index=1) + [completed()])
            assert "SMOKE_NOTE_OK" in json.dumps(outputs[-1]), outputs[-1]
            return [text_event("The note says SMOKE_NOTE_OK."), completed()]
        if "SMOKE_SLOW" in conversation:
            return [text_event("Started"), HOLD, completed()]
        if "SMOKE_PIPED" in conversation:
            return [text_event("PIPED_OK"), completed()]
        return [text_event("CLI_SMOKE_OK"), completed()]


class Model(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        try:
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            events = self.server.reply(body)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Connection", "close")
            self.end_headers()
            for event in events:
                if event is HOLD:
                    self.server.started.set()
                    self.server.release.wait(120)
                    continue
                self.wfile.write(f"data: {json.dumps(event)}\n\n".encode())
                self.wfile.flush()
            self.wfile.write(b"data: [DONE]\n\n")
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass  # A cancelled turn closes its stream.
        except Exception as error:
            self.server.errors.append(repr(error))
            self.close_connection = True


def run_arguments(server, root, prompt, *options):
    return [binary, "run", prompt, "--workspace", root, "--model", "openai/gpt-5",
            "--base-url", f"http://127.0.0.1:{server.server_port}/v1",
            "--api-key-env", "INFX_SMOKE_KEY", *options]


def run_environment():
    return {**os.environ, "INFX_SMOKE_KEY": "synthetic-fixture-key"}


def run_cli(server, root, prompt, *options, piped=None, timeout=30):
    return subprocess.run(run_arguments(server, root, prompt, *options), env=run_environment(),
                          text=True, capture_output=True, timeout=timeout, input=piped,
                          stdin=None if piped is not None else subprocess.DEVNULL)


def json_lines(stdout):
    """Every line of `--output json`, which ends with exactly one closing line."""
    lines = [json.loads(line) for line in stdout.splitlines()]
    assert lines, "no JSON output"
    assert all(line["type"] in ("event", "lagged") for line in lines[:-1]), stdout
    assert lines[-1]["type"] in ("result", "error"), lines[-1]
    return lines


def run_smoke(server, root):
    """`infx run`: messages kept apart, JSON output, the piped prompt, exit statuses."""
    pathlib.Path(root, NOTE).write_text("SMOKE_NOTE_OK\n")
    result = run_cli(server, root, "SMOKE_TWO_MESSAGES: read the note")
    assert result.returncode == 0, result.stderr
    assert result.stdout == TWO_MESSAGES + "\n", result.stdout
    assert not result.stderr, result.stderr

    result = run_cli(server, root, "SMOKE_TWO_MESSAGES: read the note", "--output", "json")
    assert result.returncode == 0, result.stderr
    assert not result.stderr, result.stderr
    closing = json_lines(result.stdout)[-1]
    assert closing["type"] == "result" and closing["text"] == TWO_MESSAGES, closing
    assert closing["turn"]["stopReason"] == "end_turn" and closing["missedEvents"] == 0, closing

    result = subprocess.run([binary, "run"], text=True, capture_output=True, timeout=30,
                            stdin=subprocess.DEVNULL)
    assert result.returncode == 2, (result.returncode, result.stderr)
    assert not result.stdout and result.stderr.startswith("infx: "), (result.stdout, result.stderr)

    result = run_cli(server, root, "-", "--no-native-tools", piped="\nSMOKE_PIPED prompt\n")
    assert result.returncode == 0, result.stderr
    assert result.stdout == "PIPED_OK\n", result.stdout
    assert "SMOKE_PIPED prompt" in json.dumps(server.requests[-1]["input"]), server.requests[-1]

    timeout_smoke(server, root)
    interrupt_smoke(server, root)


def timeout_smoke(server, root):
    """`--timeout` cancels a turn whose model holds its stream, and bounds the run."""
    limit = 3
    started = time.monotonic()
    result = run_cli(server, root, "SMOKE_SLOW until the timeout", "--no-native-tools",
                     "--output", "json", "--timeout", str(limit),
                     timeout=limit + 2 * STOP_GRACE + 10)
    elapsed = time.monotonic() - started
    assert result.returncode == 124, (result.returncode, result.stdout, result.stderr)
    assert elapsed <= limit + 2 * STOP_GRACE, f"the timed-out run took {elapsed:.1f} s"
    assert f"infx: timed out after {limit} s" in result.stderr, result.stderr
    # A deadline that passes before the prompt is in flight leaves no turn
    # to answer, and the closing line is the error.
    closing = json_lines(result.stdout)[-1]
    assert closing["type"] == "error" or closing["turn"]["stopReason"] == "cancelled", closing

    # A stop before any reply: the prompt never arrives on standard input,
    # so the engine is not even started.
    process = subprocess.Popen(
        run_arguments(server, root, "-", "--output", "json", "--timeout", "1"),
        env=run_environment(), text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE)
    try:
        assert process.wait(timeout=1 + STOP_GRACE) == 124, process.returncode
        assert json_lines(process.stdout.read()) == [
            {"type": "error", "message": "timed out after 1 s"}]
        assert process.stderr.read() == "infx: timed out after 1 s\n"
    finally:
        if process.poll() is None:
            process.kill()
        process.communicate(timeout=15)


def interrupt_smoke(server, root):
    """A signal cancels the turn; the CLI prints its result and exits 130."""
    options = {"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP} if os.name == "nt" else {}
    server.started.clear()
    # The timeout only keeps a run that went wrong from waiting forever.
    process = subprocess.Popen(
        run_arguments(server, root, "SMOKE_SLOW until the signal", "--no-native-tools",
                      "--output", "json", "--timeout", "60"),
        env=run_environment(), text=True, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, **options)
    try:
        assert server.started.wait(15), "the slow turn did not start"
        # Signal once the turn's first text is out, so the result has it.
        seen = ""
        while "agent_message_chunk" not in seen:
            line = process.stdout.readline()
            assert line, f"the run ended before its first text: {seen}"
            assert json.loads(line)["type"] == "event", line
            seen += line
        process.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGINT)
        stdout, stderr = process.communicate(timeout=2 * STOP_GRACE + 10)
        assert process.returncode == 130, (process.returncode, stdout, stderr)
        closing = json_lines(seen + stdout)[-1]
        assert closing["type"] == "result", closing
        assert closing["turn"]["stopReason"] == "cancelled", closing
        assert closing["text"] == "Started", closing
        assert "infx: interrupted" in stderr, stderr
    finally:
        if process.poll() is None:
            process.kill()
            process.communicate(timeout=15)


async def request(write, read, number, method, params):
    write.write((json.dumps({"jsonrpc": "2.0", "id": number, "method": method, "params": params}) + "\n").encode())
    await write.drain()
    while True:
        line = await asyncio.wait_for(read.readline(), timeout=15)
        if not line:
            raise RuntimeError(f"EOF waiting for {method}")
        value = json.loads(line)
        if value.get("id") == number:
            assert "error" not in value, value
            return value["result"]


def message(number, method, params):
    return json.dumps({"jsonrpc": "2.0", "id": number, "method": method, "params": params}) + "\n"


def replies(stdout):
    values = (json.loads(line) for line in stdout.decode().splitlines() if line.strip())
    return {value["id"]: value for value in values if "id" in value and "method" not in value}


async def startup(process):
    address = (await asyncio.wait_for(process.stderr.readline(), timeout=15)).decode().strip()
    token_file = (await asyncio.wait_for(process.stderr.readline(), timeout=15)).decode().strip()
    assert address.startswith("ACP listening on "), address
    assert token_file.startswith("ACP token file: "), token_file
    return address.removeprefix("ACP listening on "), token_file.removeprefix("ACP token file: ")


async def connect(address, token_file):
    host, port = address.rsplit(":", 1)
    read, write = await asyncio.wait_for(asyncio.open_connection(host, int(port)), timeout=15)
    token = pathlib.Path(token_file).read_text().strip()
    write.write((json.dumps({"jsonrpc": "2.0", "method": "infx/authenticate",
                             "params": {"token": token}}) + "\n").encode())
    await write.drain()
    return read, write


async def run_with_input(args, data, succeeds=True, env=None):
    process = await asyncio.create_subprocess_exec(
        binary, *args, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE, limit=1024 * 1024, env=env)
    stdout, stderr = await asyncio.wait_for(process.communicate(data.encode()), timeout=30)
    if succeeds:
        assert process.returncode == 0, stderr
        assert not stderr, stderr
        return stdout
    assert process.returncode != 0, (stdout, stderr)
    return stdout, stderr


async def stdio_eof_smoke(root):
    # Input ends right after the requests, even inside the last line, as
    # printf leaves it; every reply still arrives.
    for ending in ("", "\n"):
        stdout = await run_with_input(["acp", "--workspace", root],
            message(1, "initialize", {"protocolVersion": 1})
            + "".join(message(n, "nope/x", {}) for n in range(2, 40))
            + message(40, "session/new", {}).rstrip("\n") + ending)
        answered = replies(stdout)
        assert answered[1]["result"]["protocolVersion"] == 1, answered
        assert all("error" in answered[n] for n in range(2, 40)), answered
        assert answered[40]["result"]["sessionId"], answered


async def bridge_smoke(address, token_file, session):
    stdout = await run_with_input(["acp", "--connect", address, "--token-file", token_file],
        message(1, "initialize", {"protocolVersion": 1})
        + message(2, "fx/turn/status", {"sessionId": session}))
    answered = replies(stdout)
    assert answered[1]["result"]["protocolVersion"] == 1, answered
    assert answered[2]["result"]["sessionId"] == session, answered
    with tempfile.TemporaryDirectory() as directory:
        wrong = pathlib.Path(directory) / "wrong.token"
        wrong.write_text("0" * 64)
        stdout, stderr = await run_with_input(
            ["acp", "--connect", address, "--token-file", str(wrong)],
            message(1, "initialize", {"protocolVersion": 1}), succeeds=False)
        assert not stdout, stdout
        assert b"refused the connection" in stderr, stderr
    bridge = ["acp", "--connect", address, "--token-file", token_file]
    # The last line may lack its newline; every reply still arrives.
    stdout = await run_with_input(bridge, message(1, "initialize", {"protocolVersion": 1})
        + message(2, "fx/turn/status", {"sessionId": session}).rstrip("\n"))
    assert set(replies(stdout)) == {1, 2}, stdout
    # A frame over 8 MiB stops the bridge; earlier requests keep their replies.
    oversized = json.dumps({"jsonrpc": "2.0", "id": 2, "method": "nope/x",
                            "params": "x" * (8 * 1024 * 1024)}) + "\n"
    stdout, stderr = await run_with_input(
        bridge, message(1, "initialize", {"protocolVersion": 1}) + oversized, succeeds=False)
    assert set(replies(stdout)) == {1}, stdout
    assert b"exceeds 8 MiB" in stderr, stderr
    # Nothing to send, or only notifications: the listener closing after
    # stdin ends is a normal end.
    assert not await run_with_input(bridge, "")
    assert not await run_with_input(bridge, json.dumps({"jsonrpc": "2.0",
        "method": "session/cancel", "params": {"sessionId": session}}) + "\n")


async def open_bridge(address, token_file):
    """A bridge whose stdin stays open, after its initialize is answered."""
    bridge = await asyncio.create_subprocess_exec(
        binary, "acp", "--connect", address, "--token-file", token_file,
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE)
    await request(bridge.stdin, bridge.stdout, 1, "initialize", {"protocolVersion": 1})
    return bridge


async def closed_bridge(bridge):
    """The listener stopped while the bridge's stdin was open: an error."""
    try:
        stderr = await asyncio.wait_for(bridge.stderr.read(), timeout=15)
        assert await asyncio.wait_for(bridge.wait(), timeout=15) != 0
        # Usually a clean close; a platform may reset the connection instead.
        assert stderr.startswith(b"infx: "), stderr
    finally:
        if bridge.returncode is None:
            bridge.kill()
            await bridge.wait()


async def unanswered_smoke():
    """A listener that closes after stdin ends without every reply fails the bridge."""
    async def listener(read, write):
        await read.readline()  # the token line
        while line := await read.readline():
            request = json.loads(line)
            if request["id"] == 1:
                write.write((json.dumps({"jsonrpc": "2.0", "id": 1, "result": {}}) + "\n").encode())
                await write.drain()
        write.close()
    server = await asyncio.start_server(listener, "127.0.0.1", 0)
    try:
        address = "127.0.0.1:%d" % server.sockets[0].getsockname()[1]
        bridge = ["acp", "--connect", address]
        env = {**os.environ, "INFX_ACP_TOKEN": "fixture"}
        stdout = await run_with_input(bridge, message(1, "initialize", {}), env=env)
        assert replies(stdout)[1]["result"] == {}, stdout
        stdout, stderr = await run_with_input(
            bridge, message(1, "initialize", {}) + message(2, "session/new", {}),
            succeeds=False, env=env)
        assert replies(stdout)[1]["result"] == {}, stdout
        assert b"1 request unanswered" in stderr, stderr
    finally:
        server.close()
        await server.wait_closed()


def descriptor_count(pid):
    """Open file descriptors of `pid`, or None where they cannot be counted."""
    descriptors = pathlib.Path(f"/proc/{pid}/fd")
    if descriptors.exists():
        return len(list(descriptors.iterdir()))
    if shutil.which("lsof"):
        listed = subprocess.run(["lsof", "-a", "-p", str(pid), "-d", "0-1023", "-F", "f"],
                                capture_output=True, text=True).stdout
        return sum(1 for line in listed.splitlines() if line.startswith("f"))
    return None


async def busy_refusal_smoke(root):
    """Clients refused while the listener is full must not pile up sockets."""
    if os.name == "nt":
        return
    process = await asyncio.create_subprocess_exec(
        binary, "acp", "--listen", "127.0.0.1:0", "--workspace", root,
        stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.DEVNULL,
        stderr=asyncio.subprocess.PIPE)
    clients = []
    try:
        address, token_file = await startup(process)
        clients += [await connect(address, token_file) for _ in range(32)]
        await asyncio.sleep(0.5)
        served = descriptor_count(process.pid)
        # Refused clients that keep their sockets open hold the listener's
        # side while it drains them; at most 64 may be held at once.
        clients += [await connect(address, token_file) for _ in range(100)]
        await asyncio.sleep(0.5)
        held = descriptor_count(process.pid)
        if served is not None and held is not None:
            assert held - served <= 64, f"busy refusals held {held - served} sockets"
        refused = await asyncio.wait_for(clients[-1][0].readline(), timeout=15)
        assert json.loads(refused)["error"]["code"] == -32002, refused
        for _, write in clients:
            write.close()
        process.send_signal(signal.SIGINT)
        assert await asyncio.wait_for(process.wait(), timeout=15) == 0
        assert not await process.stderr.read()
    finally:
        if process.returncode is None:
            process.kill()
            await process.wait()


async def acp_smoke(root):
    options = {"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP} if os.name == "nt" else {}
    # The token file sits outside the temporary state directory, so only the
    # CLI's own shutdown can remove it and the last check below can fail.
    expected = os.path.join(root, "acp-smoke.token")
    process = await asyncio.create_subprocess_exec(
        binary, "acp", "--stdio", "--listen", "127.0.0.1:0", "--workspace", root,
        "--token-file", expected,
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE, limit=1024 * 1024, **options)
    try:
        address, token_file = await startup(process)
        assert pathlib.Path(token_file) == pathlib.Path(expected), token_file
        await request(process.stdin, process.stdout, 1, "initialize", {"protocolVersion": 1})
        session = (await request(process.stdin, process.stdout, 2, "session/new", {}))["sessionId"]
        read, write = await connect(address, token_file)
        try:
            await request(write, read, 1, "initialize", {"protocolVersion": 1})
            assert (await request(write, read, 2, "fx/turn/status", {"sessionId": session}))["sessionId"] == session
            process.stdin.close()
            await process.stdin.wait_closed()
            assert (await request(write, read, 3, "fx/turn/status", {"sessionId": session}))["state"] == "idle"
            await bridge_smoke(address, token_file, session)
        finally:
            write.close()
            await write.wait_closed()
        bridge = await open_bridge(address, token_file)
        process.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGINT)
        await closed_bridge(bridge)
        assert await asyncio.wait_for(process.wait(), timeout=15) == 0
        assert not await process.stderr.read()
        assert not pathlib.Path(token_file).exists(), "the token file outlived the listener"
    finally:
        if process.returncode is None:
            process.kill()
            await process.wait()


with tempfile.TemporaryDirectory() as root:
    server = Fixture()
    thread = threading.Thread(target=server.serve_forever)
    thread.start()
    try:
        result = subprocess.run([binary, "run", "Reply with CLI_SMOKE_OK", "--workspace", root,
            "--model", "openai/gpt-5", "--base-url", f"http://127.0.0.1:{server.server_port}/v1",
            "--api-key-env", "INFX_SMOKE_KEY", "--no-native-tools"],
            env={**os.environ, "INFX_SMOKE_KEY": "synthetic-fixture-key"},
            text=True, capture_output=True, timeout=30)
        assert result.returncode == 0, result.stderr
        assert result.stdout.strip() == "CLI_SMOKE_OK", result.stdout
        assert not result.stderr, result.stderr
        run_smoke(server, root)
        assert not server.errors, server.errors
    finally:
        # Let go of the streams the slow turns left held.
        server.release.set()
        server.shutdown()
        server.server_close()
        thread.join()

    asyncio.run(acp_smoke(root))
    asyncio.run(stdio_eof_smoke(root))
    asyncio.run(busy_refusal_smoke(root))
    asyncio.run(unanswered_smoke())
print("CLI model turn, messages kept apart, JSON output, piped prompt, exit statuses, timeout, "
      "interrupt, stdio/listener shared state, token, bridge, end of input, "
      "busy refusals, independent detach, and shutdown passed")
