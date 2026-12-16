"""Runs only inside the isolated mount namespace. The host verifies every output."""
import base64, json, os, stat, sys
sys.path.insert(0, "/plot")
stream = sys.stdout.buffer
import hashlib
source, inputs = json.load(sys.stdin.buffer)
original = {}
for filename, content in inputs:
    content = base64.b64decode(content)
    with open(filename,"xb") as f:
        f.write(content)
    # Timestamps here belong to the disposable snapshot, never to the host.
    # A deterministic redraw may write exactly the same pixels in the same tick.
    if filename.lower().endswith((".png", ".jpg", ".jpeg", ".webp")):
        os.utime(filename, ns=(0, 0))
    original[filename] = hashlib.sha256(content).digest()
del inputs
scope = {"__name__": "__main__", "__file__": "script.py"}
exec(compile(source, "script.py", "exec"), scope)
sys.stdout.flush()
out = []
total = 0
for name in sorted(os.listdir("/out")):
    if name.startswith("."):
        continue
    path = "/out/" + name
    st = os.lstat(path)
    if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1:
        raise ValueError("only regular files allowed")
    if name in original:
        if st.st_size > 2097152:
            raise ValueError("output limit: 2 MiB each")
        redrawn = name.lower().endswith((".png", ".jpg", ".jpeg", ".webp")) and st.st_mtime_ns != 0
        if not redrawn:
            with open(path,"rb") as f:
                if hashlib.sha256(f.read()).digest() == original[name]:
                    continue
    total += st.st_size
    if len(out) >= 6 or st.st_size > 2097152 or total > 4194304:
        raise ValueError("output limit: 6 files, 2 MiB each, 4 MiB total")
    with open(path, "rb") as f:
        out.append([name, base64.b64encode(f.read()).decode("ascii")])
stream.write(b"\x00HOTCAT\x00" + json.dumps(out).encode())
stream.flush()
