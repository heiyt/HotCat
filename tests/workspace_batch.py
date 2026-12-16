"""Local text API regression test. Run python3 tests/workspace_batch.py ./hotcat."""
import json
import os
from pathlib import Path
import sys
import tempfile
import threading
import urllib.request
from http.server import ThreadingHTTPServer

import host_retry as fixture


FILES = {"a.txt": "alpha-137", "b.txt": "beta-248"}
LIST = ("list", "list_files", {})
READ_A = ("first", "read_file", {"name": "a.txt"})
READ_B = ("second", "read_file", {"name": "b.txt"})
SAVE = ("write", "save_file", {"name": "copy.txt", "content": "unexpected"})


def batch(*calls):
    return {"tool_calls": [
        {"index": i, "id": key, "type": "function",
         "function": {"name": name, "arguments": json.dumps(args)}}
        for i, (key, name, args) in enumerate(calls)
    ]}


def turn(label, calls, followup):
    fixture.api("select", id=0)
    before = len(fixture.api()["recentTools"])
    model.queries = []
    model.replies = [batch(*calls), followup]
    revision = fixture.api("chat", text=label)["turn"]
    state = fixture.wait_for_decision_or_reply()
    assert not state["review"] and not state["hostRequest"] and not state["jobs"], label
    assert {p.name: p.read_text() for p in files.iterdir() if p.is_file()} == FILES, label
    text = fixture.api("chat_result", turn=revision)["text"]
    assert text and text == state["messages"][-1]["content"], label

    queries = model.queries
    assert len(queries) >= 2 and {"list_files", "read_file", "save_file"} <= fixture.offered(queries[0])
    assert all("tools" not in q for q in queries[1:]), label
    receipts = [m for m in queries[1]["messages"] if m["role"] == "tool"]
    assert [r["tool_call_id"] for r in receipts] == [c[0] for c in calls], receipts
    content = {r["tool_call_id"]: r["content"] for r in receipts}
    assert content["first"] == FILES["a.txt"], content
    if READ_B not in calls:
        assert FILES["b.txt"] not in str(queries) and FILES["b.txt"] not in text

    audit = state["recentTools"]
    assert len(audit) == before + len(calls), (label, audit)
    for event, (_, name, _) in zip(audit, reversed(calls)):
        assert event["userMsg"] == state["messages"][0]["id"] and not event["background"]
        assert event["tool"] == name and event["status"] == ("已跳过" if name == "save_file" else "完成"), event
    return text, content


def check_batches():
    reply = "已读取两个文件。"
    text, data = turn("列出文件并读取两份文本", [LIST, READ_A, READ_B], {"content": reply})
    assert text == reply and set(data["list"].splitlines()) == set(FILES)
    assert data["second"] == FILES["b.txt"]

    for calls in ([READ_A, SAVE], [READ_A, LIST, SAVE, READ_B]):
        text, data = turn("读取并另存一份", calls, {"content": "已保存。"})
        assert data["write"] and ("未执行" in text or "没有执行" in text), (data, text)
        assert "已保存" not in text and "无效的操作格式" not in text, text
        if READ_B in calls:
            assert set(data["list"].splitlines()) == set(FILES) and data["second"] == FILES["b.txt"]

    # A later model response cannot extend the original batch, even with native tool_calls.
    for forged in (READ_B, SAVE):
        turn("只读第一份文本", [READ_A], batch(forged))
    print("PASS same-batch reads, skipped write, fabricated later reads and writes")


if __name__ == "__main__":
    urllib.request.install_opener(urllib.request.build_opener(urllib.request.ProxyHandler({})))
    with tempfile.TemporaryDirectory(prefix="cat-batch-") as directory, \
            ThreadingHTTPServer(("127.0.0.1", 0), fixture.HostModel) as model:
        fixture.exe = str(Path(sys.argv[1]).resolve())
        fixture.root = Path(directory)
        port = fixture.port()
        fixture.addr = f"http://127.0.0.1:{port}"
        fixture.env = dict(os.environ, HOTCAT_HOME=directory, HOME=directory,
                           HOTCAT_PORT=str(port), NO_PROXY="127.0.0.1")
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            fixture.launch()
            fixture.api("settings", value=dict(chat_url=f"http://127.0.0.1:{model.server_port}/chat",
                                               chat_key="mock", files=True, scripts=True, host_review=True))
            files = fixture.root / "files"
            for name, body in FILES.items():
                (files / name).write_text(body)
            check_batches()
        finally:
            if hasattr(fixture, "proc"):
                fixture.halt()
            model.shutdown()
