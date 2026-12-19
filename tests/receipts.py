"""Exercise chat and job commits against a scripted model."""
import os
from pathlib import Path
import sys
import tempfile
import threading
import urllib.request
from http.server import ThreadingHTTPServer

import host_retry as fixture
from workspace_batch import batch


def check_receipts():
    old = files / "a.txt"
    old.write_text("original")
    problems = []
    for i, new in enumerate(["b.txt", "c.txt", "d.txt", "e.txt"]):
        names = [old.name, new]
        if i % 2:
            names.reverse()
        model.queries = []
        model.replies = [batch(*[(n[0], "save_file", dict(name=n, content="new")) for n in names]),
                         {"content": "两个文件都已保存。"}]
        if i < 2:
            ticket = fixture.api("chat", text="保存两个文件")["turn"]
            state = fixture.wait_for_decision_or_reply()
            text = fixture.api("chat_result", turn=ticket)["text"]
            item = state["messages"][-1]
            assert text == item["content"]
        else:
            fixture.api("create_plan", kind="后台任务", text="保存两个文件")
            fixture.wait(lambda: fixture.api()["jobs"][0]["status"] not in ["等待中", "执行中"], 15)
            state = fixture.api()
            item = state["jobs"][0]
            text = item["detail"]
            if item["status"] != "部分完成" or state["inbox"][0]["kind"] != "部分完成":
                problems.append((item["status"], state["inbox"][0]["kind"]))
        assert old.read_text() == "original" and (files / new).read_text() == "new"
        assert [v["name"] for v in item["files"]] == [new], item
        if not all(s in text for s in ("部分完成", new, old.name, "同名")) or "都已保存" in text:
            problems.append(text)
    model.queries = []
    model.replies = [{"content": "[chat]已经设置好明早八点的提醒了。"}]
    ticket = fixture.api("chat", text="明早八点提醒我开会")["turn"]
    state = fixture.wait_for_decision_or_reply()
    text = fixture.api("chat_result", turn=ticket)["text"]
    if "回执" not in text or len(state["jobs"]) != 2 or len(model.queries) != 1:
        problems.append(text)
    assert not problems, problems
    model.queries = []
    model.replies = [{"content":"[chat]已保存。"}]
    ticket = fixture.api("chat", text="把上次回答保存为文档")["turn"]
    fixture.wait_for_decision_or_reply()
    assert "没有收到" in fixture.api("chat_result", turn=ticket)["text"]
    model.queries = []
    reminder = dict(title="开会", text="开会", delay=3600, period=0)
    model.replies = [batch(("first", "remind", reminder), ("dup", "remind", reminder)),
                     {"content": "已经设置好明早八点的提醒了。"}]
    ticket = fixture.api("chat", text="一小时后提醒我开会")["turn"]
    state = fixture.wait_for_decision_or_reply()
    text = fixture.api("chat_result", turn=ticket)["text"]
    assert "已登记提醒" in text and "开会" in text and "明早八点" not in text, text
    assert len(state["jobs"]) == 3
    assert sum(t["tool"] == "remind" for t in state["recentTools"]) == 1
    results = [m for m in model.queries[1]["messages"] if m["role"] == "tool"]
    assert [m["tool_call_id"] for m in results] == ["first", "dup"]
    assert results[0]["content"] == results[1]["content"]
    fixture.halt()
    fixture.launch()
    jobs = fixture.api()["jobs"]
    assert len(jobs) == 3 and sum(j["status"] == "部分完成" for j in jobs) == 2
    assert sum(j["kind"] == "提醒" for j in jobs) == 1
    print("PASS verified reminder time, duplicate suppression, receipt IDs and restart")
    print("PASS mixed writes in both orders, chat, jobs, inbox, missing reminder receipt")


if __name__ == "__main__":
    urllib.request.install_opener(urllib.request.build_opener(urllib.request.ProxyHandler({})))
    with tempfile.TemporaryDirectory(prefix="cat-receipts-") as directory, \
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
                                               chat_key="mock", files=True, tools=True))
            files = fixture.root / "files"
            check_receipts()
        finally:
            if hasattr(fixture, "proc"):
                fixture.halt()
            model.shutdown()
