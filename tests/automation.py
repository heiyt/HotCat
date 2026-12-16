"""Run next to smoke.py with an ARM64 HotCat executable and plot-libs, no cloud."""
import base64, hashlib
from pathlib import Path
exec((Path(__file__).parent/'smoke.py').read_text().split('exe=str(pathlib.Path(sys.argv[1])')[0])
class Tools(Model):
    def do_POST(self):
        query=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        m=query["messages"][-1]
        if m["role"]=="user":
            tool,args=("host_command",{"command":"printf approved"}) if m["content"]=="host" else ("request_script",{"name":"draw.py"})
            assert tool in [t["function"]["name"] for t in query["tools"]]
            delta={"tool_calls":[{"index":0,"id":"X","type":"function","function":{"name":tool,"arguments":json.dumps(args)}}]}
        else:
            delta={"content":m["content"]}
        self.send_response(200)
        self.send_header("Content-Type","text/event-stream")
        self.end_headers()
        self.wfile.write(("data: "+json.dumps({"choices":[{"delta":delta}]})+"\n\ndata: [DONE]\n\n").encode())

exe=str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory() as directory:
    root=Path(directory)
    p=port()
    addr=f'http://127.0.0.1:{p}'
    env=dict(os.environ,HOTCAT_PORT=str(p),HOTCAT_HOME=directory)
    model=ThreadingHTTPServer(('127.0.0.1',0), Tools)
    threading.Thread(target=model.serve_forever,daemon=True).start()
    try:
        launch()
        api("settings",value=dict(chat_url=f"http://127.0.0.1:{model.server_port}/chat",chat_key="mock",scripts=True,files=True,terminal=True,host_review=True))
        files=root/"files"
        (files/"sample.txt").write_text("private test")
        script=files/"draw.py"
        script.write_text("""from PIL import Image, ImageDraw
assert open("sample.txt").read()=="private test"
import os
assert not os.path.exists("/home") and not os.path.exists("/proc")
img=Image.new("RGB",(256,256),"skyblue")
d=ImageDraw.Draw(img)
d.rectangle((48,112,208,220),fill="gold")
d.polygon([(26,112),(230,112),(128,32)],fill="red")
img.save("house.png")
open("test.csv","w").write("a,b")
print("house ok")""")
        api('chat',text='house')
        wait(lambda:not api()['live']['busy'])
        review=api('review_source')
        key=dict(ticket=review["ticket"],digest=review["digest"])
        assert 'error' in request_json('review_run',ticket='bad',digest=key['digest'])
        api('review_run',**key)
        assert 'error' in request_json('review_run',**key)
        wait(lambda:not api()['review'],16)
        msg=api()['messages'][-1]
        print(msg['content'][:500],flush=True)
        assert "house ok" in msg['content']
        pic=next(f for f in msg['files'] if f['name']=='house.png')
        image=api('file_preview',name=pic['name'],sha256=pic['sha256'])
        assert image['mime']=='image/png' and hashlib.sha256(base64.b64decode(image['base64'])).hexdigest()==pic['sha256']
        assert api('file_preview',name='test.csv')['content']=='a,b'
        api("settings",value={"script_mode":"auto"})
        script.write_text("""import matplotlib.pyplot as plt
plt.plot([1,4,2])
plt.savefig("house.png")
print("plot ok")""")
        api("chat",text="plot")
        wait(lambda:not api()['live']['busy'],18)
        result=api()['messages'][-1]['content']
        print(result[:800],flush=True)
        assert 'plot ok' in result and len(list(files.glob("house*.png")))==2
        for approve in (False,True):
            api('chat',text='host')
            wait(lambda:api()['hostRequest'])
            cmd=api()['hostRequest']
            assert 'error' in request_json('host_decide',ticket=cmd['ticket'],command='changed',allow=True)
            api('host_decide',ticket=cmd['ticket'],command=cmd['command'],allow=approve)
            assert 'error' in request_json('host_decide',ticket=cmd['ticket'],command=cmd['command'],allow=True)
            wait(lambda:not api()['live']['busy'])
            assert ('approved' in api()['messages'][-1]['content'])==approve
        print('PASS web approval, isolation, PNG, CSV, automatic plotting, host reject/approve/replay')
    finally:
        halt()
        model.shutdown()
