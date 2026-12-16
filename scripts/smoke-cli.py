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
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

binary = str(pathlib.Path(sys.argv[1]).resolve())


class Model(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        events = [
            {"type": "response.output_text.delta", "item_id": "answer", "output_index": 0,
             "content_index": 0, "delta": "CLI_SMOKE_OK"},
            {"type": "response.completed", "response": {"status": "completed",
             "usage": {"input_tokens": 3, "output_tokens": 2}}},
        ]
        body = ("".join(f"data: {json.dumps(event)}\n\n" for event in events) + "data: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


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


async def accept_failure_smoke(root):
    """Running out of file descriptors must not stop the listener."""
    if os.name == "nt":
        return
    import resource
    hard = resource.getrlimit(resource.RLIMIT_NOFILE)[1]
    process = await asyncio.create_subprocess_exec(
        binary, "acp", "--listen", "127.0.0.1:0", "--workspace", root,
        stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.DEVNULL,
        stderr=asyncio.subprocess.PIPE,
        preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_NOFILE, (32, hard)))
    try:
        address, token_file = await startup(process)
        # Authenticated clients keep their sockets, so more of them than the
        # descriptor limit allows make accept fail until they leave.
        crowd = [await connect(address, token_file) for _ in range(40)]
        await asyncio.sleep(1)
        held = descriptor_count(process.pid)
        assert held is None or held >= 30, f"the crowd never exhausted the limit: {held}"
        for _, write in crowd:
            write.close()
        await asyncio.sleep(1)
        read, write = await connect(address, token_file)
        try:
            assert (await request(write, read, 1, "initialize", {"protocolVersion": 1}))["protocolVersion"] == 1
        finally:
            write.close()
        process.send_signal(signal.SIGINT)
        assert await asyncio.wait_for(process.wait(), timeout=15) == 0
        assert not await process.stderr.read()
    finally:
        if process.returncode is None:
            process.kill()
            await process.wait()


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
    server = ThreadingHTTPServer(("127.0.0.1", 0), Model)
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
    finally:
        server.shutdown()
        server.server_close()
        thread.join()

    asyncio.run(acp_smoke(root))
    asyncio.run(stdio_eof_smoke(root))
    asyncio.run(accept_failure_smoke(root))
    asyncio.run(busy_refusal_smoke(root))
    asyncio.run(unanswered_smoke())
print("CLI model turn, stdio/listener shared state, token, bridge, end of input, "
      "accept failures, busy refusals, independent detach, and shutdown passed")
