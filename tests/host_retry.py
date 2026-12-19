"""Run as a non-root Linux user: python3 tests/host_retry.py ./hotcat"""
from pathlib import Path

# Share the isolated launch, authenticated API and polling helpers with automation.py.
smoke = Path(__file__).with_name("smoke.py").read_text(encoding="utf-8")
exec(smoke[:smoke.index("exe=str(pathlib.Path(sys.argv[1])")])


# Each invocation leaves one byte in the disposable workspace, even on failure.
FAIL = "printf F >> runs.txt; printf bad-input >&2; exit 7"
FAIL_AGAIN = "printf G >> runs.txt; printf still-bad >&2; exit 8"
FIXED = "printf S >> runs.txt; printf corrected"
MALFORMED = {"content": '<｜｜DSML｜｜calls><｜｜DSML｜｜invoke name="host_command">'
                         '<｜｜DSML｜｜parameter name="command">printf X >> runs.txt'}


def call(index, command):
    return {"tool_calls": [{
        "index": 0, "id": f"call-{index}", "type": "function",
        "function": {"name": "host_command", "arguments": json.dumps({"command": command})},
    }]}


class HostModel(Model):
    def do_POST(self):
        query = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        index = len(self.server.queries)
        self.server.queries.append(query)
        # An optional text-only repair also returns malformed content.
        replies = self.server.replies
        delta = replies[index] if index < len(replies) else MALFORMED
        event = json.dumps({"choices": [{"delta": delta}]})
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(f"data: {event}\n\ndata: [DONE]\n\n".encode())


def wait_for_decision_or_reply():
    state = {}

    def ready():
        nonlocal state
        state = api()
        return state["hostRequest"] or not state["live"]["busy"]

    wait(ready)
    assert not state["live"]["error"], state["live"]["error"]
    return state


def offered(query):
    return {tool["function"]["name"] for tool in query.get("tools", [])}


def receipt(query, index):
    msg = query["messages"][-1]
    assert msg["role"] == "tool" and msg["tool_call_id"] == f"call-{index}", msg
    return json.loads(msg["content"])


def check_turn(label, commands, approvals, malformed_first=False):
    api("select", id=0)
    before = len(api()["recentTools"])
    trace = root / "files" / "runs.txt"
    trace.write_text("")
    model.queries = []
    model.replies = [MALFORMED] if malformed_first else []
    model.replies.extend(call(i, cmd) for i, cmd in enumerate(commands))
    turn = api("chat", text=label)["turn"]

    previous = None
    expected = ""
    statuses = []
    for i, allow in enumerate(approvals):
        pending = wait_for_decision_or_reply()["hostRequest"]
        command = commands[i]
        assert pending and pending["command"] == command, (label, pending)
        if i:
            assert "7" in pending["correction"] and "bad-input" not in pending["correction"]
        else:
            assert not pending.get("correction")
        ticket = pending["ticket"]
        assert ticket and ticket != previous
        if previous:
            assert "error" in request_json("host_decide", ticket=previous, command=command, allow=True)
        assert "error" in request_json("host_decide", ticket=ticket, command=command + " ", allow=True)
        assert trace.read_text() == expected, label
        api("host_decide", ticket=ticket, command=command, allow=allow)
        assert "error" in request_json("host_decide", ticket=ticket, command=command, allow=True)
        previous = ticket
        if allow:
            expected += {FAIL: "F", FAIL_AGAIN: "G", FIXED: "S"}[command]
        statuses.append("完成" if allow and command == FIXED else "失败")

    state = wait_for_decision_or_reply()
    assert not state["hostRequest"], (label, "unexpected extra approval")
    assert trace.read_text() == expected, (label, trace.read_text())
    audit = state["recentTools"]
    assert len(audit) == before + len(statuses), (label, audit)
    latest = audit[:len(statuses)]
    assert all(r["tool"] == "host_command" and not r["background"] for r in latest)
    assert [r["status"] for r in reversed(latest)] == statuses, latest
    assert all(r["userMsg"] == state["messages"][0]["id"] for r in latest), latest
    assert all(bool(r.get("reason")) == (r["status"] == "失败") for r in latest), latest
    assert not any(value in str(latest) for value in ("runs.txt", "bad-input", "still-bad", "corrected"))

    queries = model.queries
    assert len(queries) >= len(model.replies), (label, len(queries))
    if malformed_first:
        assert "host_command" in offered(queries[0])
        queries = queries[1:]
    assert "host_command" in offered(queries[0])
    if len(commands) == 2:
        assert offered(queries[1]) == {"host_command"}, label
        failed = receipt(queries[1], 0)
        assert failed["ok"] is False and failed["code"] == 7 and "bad-input" in failed["stderr"], failed
    summaries = queries[len(commands):]
    assert len(summaries) <= 2 and all(not offered(q) for q in summaries), label
    if approvals[-1] and commands[-1] == FIXED:
        assert summaries, label
        result = receipt(summaries[0], len(commands) - 1)
        assert result["ok"] is True and result["code"] == 0 and "corrected" in result["stdout"], result

    text = api("chat_result", turn=turn)["text"]
    assert text == state["messages"][-1]["content"]
    assert "命令" in text and "无效的操作格式" not in text and "DSML" not in text, (label, text)
    if commands[0] == FAIL:
        assert "7" in text, (label, text)
    if approvals == [True, False]:
        assert "修正" in text and "拒绝" in text, (label, text)
    print("PASS", label, flush=True)


def revoke_in_flight():
    api("select", id=0)
    file = root / "files" / "grant.txt"
    command = "printf A > grant.txt; sleep 3; printf B >> grant.txt"
    model.queries = []
    model.replies = [call(0, command), {"content": "已中止。"}]
    api("chat", text="测试授权撤回")
    pending = wait_for_decision_or_reply()["hostRequest"]
    api("settings", value={"name": "fixture"})
    api("host_decide", ticket=pending["ticket"], command=command, allow=True)
    wait(lambda: file.exists() and file.read_text() == "A")
    api("settings", value={"host_review": False})
    api("settings", value={"host_review": True})
    state = wait_for_decision_or_reply()
    assert not state["hostRequest"] and state["recentTools"][0]["status"] == "待核实"
    assert "中断" in state["messages"][-1]["content"]
    time.sleep(3.1)
    assert file.read_text() == "A"
    print("PASS unrelated setting keeps ticket, revocation stops process and regrant cannot revive it", flush=True)


if __name__ == "__main__":
    exe = str(Path(sys.argv[1]).resolve())
    urllib.request.install_opener(urllib.request.build_opener(urllib.request.ProxyHandler({})))
    with tempfile.TemporaryDirectory(prefix="cat-host-") as directory, \
            ThreadingHTTPServer(("127.0.0.1", 0), HostModel) as model:
        root = Path(directory)
        p = port()
        addr = f"http://127.0.0.1:{p}"
        env = dict(os.environ, HOTCAT_HOME=directory, HOME=directory,
                   HOTCAT_PORT=str(p), NO_PROXY="127.0.0.1")
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            launch()
            api("settings", value=dict(chat_url=f"http://127.0.0.1:{model.server_port}/chat",
                                       chat_key="mock", files=True, scripts=True, host_review=True))
            check_turn("失败后修正并逐条批准", [FAIL, FIXED], [True, True])
            check_turn("拒绝后停止", [FIXED], [False])
            check_turn("拒绝修正后的命令", [FAIL, FIXED], [True, False])
            check_turn("重复命令不得重跑", [FAIL, FAIL], [True])
            check_turn("第二次失败后停止", [FAIL, FAIL_AGAIN], [True, True])
            check_turn("格式修复只执行一次", [FIXED], [True], malformed_first=True)
            revoke_in_flight()
        finally:
            if "proc" in globals():
                halt()
            model.shutdown()
