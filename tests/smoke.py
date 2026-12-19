"""Isolated local tests. No private configuration. --search uses one public search query. --mic is opt-in."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os, tempfile, urllib.request, urllib.error, sys, time, threading, socket
import subprocess, pathlib, json

task_started=threading.Event()
task_release=threading.Event()

def port():
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]

class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        query = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        assert not any('web' in m for m in query['messages'])
        msg = query['messages'][-1]
        text = msg['content']
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        def emit(**delta):
            event = json.dumps({'choices':[{'delta':delta}]})
            self.wfile.write(('data: '+event+'\n\n').encode())
        if msg['role']=='user' and text in ('查询终端系统','申请受限脚本'):
            names={t['function']['name'] for t in query['tools']}
            assert {'terminal_query','request_script','script_status'} <= names
            name,args=('terminal_query',{'topic':'system'}) if text=='查询终端系统' else ('request_script',{'name':'review.py'})
            emit(tool_calls=[{'id':name,'index':0,'type':'function','function':{'name':name,'arguments':json.dumps(args)}}])
        elif text in ('请记住我偏爱青色','空口答应','拒绝的记忆'):
            if '本轮没有记忆写入回执' in query['messages'][0]['content'] and text!='空口答应':
                assert {x['function']['name'] for x in query['tools']}=={'remember','correct_memory'}
                args={'text':'偏爱青色' if text!='拒绝的记忆' else '验证码 0000','explicit':True}
                emit(tool_calls=[dict(id='mem',index=0,type='function',function=dict(name='remember',arguments=json.dumps(args)))])
            else:
                emit(content='[chat:cur')
                emit(content='ious]我记下来了。')
        elif msg.get('tool_call_id')=='mem':
            emit(content='[chat:curious]我记住了。')
        elif msg.get('tool_call_id')=='terminal_query':
            assert 'Linux' in json.loads(text)['output']
            emit(content='查询完成')
        elif msg.get('tool_call_id')=='request_script':
            assert '尚未运行' in text and 'review' in text and 'SANDBOX_OK' not in text
            emit(content='请在终端确认')
        elif msg['role']=='user' and '事件模拟诊断' in text:
            names={t['function']['name'] for t in query.get('tools',[])}
            assert names and names <= {'system_info','telemetry','search','read_page'}
            assert len(query['messages'])==2 and '工作区有新增文件' in text
            serialized=json.dumps(query,ensure_ascii=False)
            assert all(v not in serialized for v in ['secret-local-name','私有文档测试','喜欢猫'])
            emit(content='事件诊断完成')
        elif text=='查设备并整理成文档存到本机' and msg['role']=='user':
            funcs={t['function']['name']:t['function'] for t in query['tools']}
            assert 'output_name' in funcs['background']['parameters']['properties']
            assert '后台' in query['messages'][0]['content']
            args={'title':'设备简报','text':'执行简报生成','output_name':'设备简报.md'}
            emit(tool_calls=[{'id':'queue','index':0,'type':'function','function':{'name':'background','arguments':json.dumps(args)}}])
        elif msg.get('tool_call_id')=='queue':
            assert json.loads(text)['output_name']=='设备简报.md'
            assert not query.get('tools')
            emit(content='已开始整理')
        elif text=='执行简报生成':
            assert not {'save_file','background','volume','device_schedule','condition'}.intersection(t['function']['name'] for t in query['tools'])
            emit(tool_calls=[{'id':'brief','index':0,'type':'function','function':{'name':'system_info','arguments':'{}'}}])
        elif msg.get('tool_call_id')=='brief':
            assert 'memory' in json.loads(text)
            emit(content='# 设备简报\n测试正文。')
        elif text=='模拟先成功再保存失败':
            emit(tool_calls=[{'id':'one','index':0,'type':'function','function':{'name':'system_info','arguments':'{}'}}])
        elif msg.get('tool_call_id')=='one':
            args={'name':'cat.txt','content':'不得覆盖'}
            emit(tool_calls=[{'id':'collision','index':0,'type':'function','function':{'name':'save_file','arguments':json.dumps(args)}}])
        elif msg.get('tool_call_id')=='collision':
            assert '同名' in text
            emit(content='已保存')
        elif text=='保存上条回答':
            emit(tool_calls=[{'id':'copy','index':0,'type':'function','function':{'name':'save_last_reply','arguments':json.dumps({'name':'上条.txt'})}}])
        elif text=='读取缺失文件' and msg['role']=='user':
            emit(tool_calls=[{'id':'missing','index':0,'type':'function','function':{'name':'read_file','arguments':json.dumps({'name':'missing.txt'})}}])
        elif msg.get('tool_call_id')=='missing':
            assert '工具未完成' in text
            emit(content='已完成')
        elif text=='设备例行检查' and msg['role']=='user':
            names={t['function']['name'] for t in query['tools']}
            assert 'system_info' in names and not names.intersection({'background','schedule','remind','save_file','cancel','volume','monitor_cpu'})
            assert len(query['messages'])==2
            emit(tool_calls=[{'id':'health','index':0,'type':'function','function':{'name':'system_info','arguments':'{}'}}])
        elif msg['role']=='tool' and msg.get('tool_call_id')=='health':
            assert 'uptime' in json.loads(text)
            emit(content='例行检查完成')
        elif msg['role']=='tool' and query['messages'][-2]['tool_calls'][0]['function']['name']=='search':
            try:
                hits=json.loads(text)
                assert hits and hits[0]['title'] and hits[0]['url'].startswith('http')
                assert all(f['function']['name'] in ('read_page','save_file','search') for f in query.get('tools',[]))
                print('PASS public search,',len(hits),'results',flush=True)
                assert '摘要' in query['messages'][0]['content']
                emit(tool_calls=[{'id':'c2','index':0,'type':'function',
                      'function':{'name':'read_page','arguments':json.dumps({'url':'http://example.invalid/'})}}])
            except (AssertionError,ValueError,KeyError):
                print('FAIL public search',text[:120],flush=True)
                emit(content='搜索无效')
        elif msg['role']=='tool' and msg.get('tool_call_id')=='c2':
            assert text.startswith('工具未完成')
            assert '已得到搜索结果' in query['messages'][0]['content']
            emit(content='模拟回复。完成')
        elif msg['role']=='user' and text.startswith('工具'):
            name = text[2:]
            assert name in [t['function']['name'] for t in query.get('tools',[])]
            if name=='search':
                assert all(t['function']['name']!='read_page' for t in query['tools'])
            args = {'query':'詹姆斯是谁', 'text':'喜欢猫', 'explicit': True,'delay':30,'period':0,
                    'name':'cat.txt','content':'测试文件'}
            emit(tool_calls=[{'id':'c1','index':0,'type':'function',
                              'function':{'name':name,'arguments':json.dumps(args)}}])
        else:
            if text=='稍后取消':
                task_started.set()
                assert task_release.wait(15)
                try:emit(content='已取消任务的迟到回复')
                except (BrokenPipeError, ConnectionResetError):return
                return
            if text=='延迟':
                time.sleep(1.4)
                try:emit(content='这条应被丢弃')
                except (BrokenPipeError, ConnectionResetError):return
                return
            emit(content='[hap')
            emit(content='py:60]模拟回复。')
            emit(content='完成[playful:25]')
        self.wfile.write(b'data: [DONE]\n\n')

def wait(check, seconds=8):
    end=time.monotonic()+seconds
    while time.monotonic()<end:
        try:
            if check():return
        except OSError:
            pass
        time.sleep(.08)
    raise AssertionError('timeout '+str(check))

def request_json(op,**kw):
    req=urllib.request.Request(addr+'/api',json.dumps(dict(op=op,**kw)).encode(),
                               {'Authorization':'Bearer '+token})
    with urllib.request.urlopen(req,timeout=4) as r:
        return json.load(r)

def api(op='state',**kw):
    obj=request_json(op,**kw)
    assert 'error' not in obj, obj
    return obj

def launch():
    global token,proc
    proc=subprocess.Popen([exe,'serve'], env=env,stdout=subprocess.DEVNULL)
    wait(lambda:(root/'access.key').exists() and urllib.request.urlopen(addr,timeout=2).status==200)
    token=(root/'access.key').read_text()
    assert proc.poll() is None and api()['live']['active'] is False

def halt():
    if proc.poll() is None:
        proc.terminate()
        try:proc.wait(5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
def turn(t):
    api('chat',text=t)
    wait(lambda:not api()['live']['busy'],20 if t=='工具search' else 8)
    st=api()
    assert not st['live']['error'],st['live']['error']
    assert st['messages'][-1]['content']=='模拟回复。完成'

def check_reminder_edits():
    before=api()['jobs'][0]
    key=dict(id=before['id'],rev=before['rev'])
    due=int(time.time())+3600
    assert request_json('delete_job',id=key['id']).get('error')
    assert request_json('edit_job',**key,text='缺少周期',due=due).get('error')
    assert request_json('edit_job',**key,text='周期太短',due=due,period=30).get('error')
    api('edit_job',**key,text='休息一下',due=due,period=3600)
    updated=api()['jobs'][0]
    assert updated['text']==updated['title']=='休息一下'
    assert updated['due']==due and updated['period']==3600 and updated['rev']!=key['rev']
    for op in ('delete_job','cancel'):
        assert request_json(op,**key).get('error')
    assert api()['jobs'][0]==updated
    api('cancel',id=key['id']) # Existing clients may not have a revision.
    cancelled=api()['jobs'][0]
    assert cancelled['status']=='已取消'
    api('delete_job',id=key['id'],rev=cancelled['rev'])
    assert all(j['id']!=key['id'] for j in api()['jobs'])

def check_task_title():
    initial=api()
    previous=initial['jobs'][0]
    api('edit_job',id=previous['id'],rev=previous['rev'],text='整理记录')
    edited=api()['jobs'][0]
    assert edited['title']=='整理记录' and edited['text']==previous['text']=='整理资料'
    assert edited['detail']==previous['detail'] and edited['status']=='完成'
    api('delete_job',id=edited['id'],rev=edited['rev'])
    after=api()
    assert all(j['id']!=edited['id'] for j in after['jobs'])
    assert after['messages']==initial['messages']

def cancel_running_task():
    api('task',text='稍后取消')
    try:
        assert task_started.wait(5)
        job=api()['jobs'][0]
        assert job['status']=='执行中'
        key=dict(id=job['id'],rev=job['rev'])
        assert request_json('edit_job',**key,text='执行中的改名').get('error')
        assert request_json('delete_job',**key).get('error')
        api('cancel',**key)
        stopped=api()['jobs'][0]
        assert stopped['status']=='已取消'
        api('delete_job',id=stopped['id'],rev=stopped['rev'])
        return stopped['id']
    finally:
        task_release.set()

def check_scheduled():
    due=int(time.time())+4
    id=api('create_plan',kind='定时执行',text='设备例行检查',period=3600,due=due)['id']
    assert isinstance(id,str) and len(id)==32 and api()['jobs'][0]['id']==id
    assert api()['jobs'][0]['status']=='等待中'
    api('pause_job',id=id,rev=0)
    assert request_json('resume_job',id=id,rev=0).get('error')
    api('resume_job',id=id,rev=1)
    wait(lambda: '例行检查完成' in api()['jobs'][0]['detail'],seconds=12)
    j=api()['jobs'][0]
    assert j['due']==due+3600 and j['status']=='等待中'
    events=api('job_events',id=id)
    assert any('system_info' in row['detail'] for row in events)
    assert api()['messages'][-1]['content']=='例行检查完成'
    api('delete_job',id=id,rev=j['rev'])
    assert not api('job_events',id=id)
    p=dict(kind='温度监控',text='模拟高温',threshold=119)
    id=api('create_plan',**p)['id']
    api('pause_job',id=id,rev=api()['jobs'][0]['rev'])
    p['threshold']=120
    api('change_plan',id=id,rev=api()['jobs'][0]['rev'],**p)
    halt()
    launch()
    j=api()['jobs'][0]
    assert j['id']==id and j['status']=='已暂停' and j['threshold']==120
    api('delete_job',id=id,rev=j['rev'])
    print('PASS scheduled tool loop, run log, pause, resume, monitor edit and restart',flush=True)

def check_documents():
    import hashlib
    api('chat',text='查设备并整理成文档存到本机')
    wait(lambda:not api()['live']['busy'] and api()['jobs'][0]['status']=='完成',12)
    state=api()
    job=state['jobs'][0]
    assert job['title']=='设备简报'
    file=job['files'][0]
    body=(root/'files/设备简报.md').read_bytes()
    assert body.decode()=='# 设备简报\n测试正文。'
    assert file['bytes']==len(body) and file['sha256']==hashlib.sha256(body).hexdigest()
    answer=next(m for m in state['messages'] if m.get('files')==[file])
    assert api('file_preview',**file)['content']==answer['content']
    assert request_json('file_preview',name=file['name'],sha256='old').get('error')
    assert request_json('file_preview',name='../hotcat.db').get('error')
    page='作品.HTML'
    original=b'\xef\xbb\xbf<!doctype html>\r\n<script>throw 1</script>'
    (root/'files'/page).write_bytes(original)
    html=api('file_preview',name=page,sha256=hashlib.sha256(original).hexdigest())
    assert html['name']==page and html['content'].encode('utf-8')==original
    assert 'mime' not in html and 'base64' not in html
    key={'active':state['active'],'message':answer['id'],'name':'原文.md'}
    copy=api('file_save_reply',**key)
    assert copy['sha256']==file['sha256']
    assert request_json('file_save_reply',**key).get('error')
    assert request_json('file_save_reply',**dict(key,active=0,name='意外.txt')).get('error')
    assert not (root/'files/意外.txt').exists()
    turn('简短聊天')
    turn('保存上条回答')
    assert (root/'files/上条.txt').read_text()=='模拟回复。完成'
    api('create_plan',kind='后台任务',text='模拟先成功再保存失败')
    wait(lambda:api()['jobs'][0]['status']=='失败')
    assert '同名' in api()['jobs'][0]['detail'] and (root/'files/cat.txt').read_text()=='测试文件'
    api('settings',value={'files':False})
    assert request_json('file_catalog').get('error') and request_json('file_preview',name=file['name']).get('error')
    assert request_json('create_plan',kind='后台任务',text='生成',output_name='x.txt').get('error')
    api('settings',value={'files':True})
    halt()
    launch()
    assert any(f['name']==file['name'] for f in api('file_catalog'))
    assert api('file_preview',**file)['content']==answer['content']
    assert any(m.get('files')==[file,copy] for m in api()['messages'])
    target=root/'files/恢复测试.md'
    target.write_text('已有内容')
    job_id=api('create_plan',kind='后台任务',text='生成恢复测试',output_name=target.name)['id']
    wait(lambda:api()['jobs'][0]['status']=='失败')
    halt()
    launch()
    j=api()['jobs'][0]
    assert j['id']==job_id and j['recoverable']
    key=dict(id=job_id,rev=j['rev'])
    assert request_json('recover_document',**key).get('error')
    assert target.read_text()=='已有内容'
    target.rename(root/'files/保留内容.md')
    api('settings',value={'files':False})
    assert request_json('recover_document',**key).get('error') and not target.exists()
    api('settings',value={'files':True})
    assert request_json('recover_document',id=job_id,rev=j['rev']+1).get('error')
    api('recover_document',**key)
    assert target.read_text()=='模拟回复。完成'
    assert request_json('recover_document',**key).get('error')
    recovered=api()['jobs'][0]
    assert recovered['status']=='完成' and not recovered['recoverable']
    assert recovered['files'][0]['name']==target.name
    print('PASS delegation, verified file, preview, copy, collisions, access and restart',flush=True)

def check_condition():
    data=dict(kind='条件触发',rule={'event':'file_added'},text='事件模拟诊断',run_model=True)
    assert request_json('create_plan',**data,device={'op':'status'}).get('error')
    assert request_json('create_plan',**data,threshold=75).get('error')
    assert request_json('create_plan',**dict(data,rule={'event':'untrusted'})).get('error')
    assert request_json('create_plan',**dict(data,rule={'event':'board_offline','metric':'cpu'})).get('error')
    id=api('create_plan',**data)['id']
    time.sleep(2.2)
    assert api()['jobs'][0]['rev']==0
    (root/'files/secret-local-name.txt').write_text('私有文档测试')
    wait(lambda: '事件诊断完成' in api()['jobs'][0]['detail'],12)
    j=api()['jobs'][0]
    assert j['status']=='等待中' and j['run_model'] and not j['device']
    assert api()['messages'][-1]['content']=='事件诊断完成'
    halt()
    launch()
    time.sleep(2.2)
    assert api()['jobs'][0]['rev']==j['rev']
    api('delete_job',id=id,rev=j['rev'])
    print('PASS event-triggered model task, privacy, exclusive actions, no restart replay',flush=True)

def check_system_schedule():
    params=dict(kind='定时执行',text='状态快照',due=int(time.time())+3)
    assert request_json('create_plan',**params,device={'op':'mute'}).get('error')
    assert request_json('create_plan',**params,device={'op':'other'}).get('error')
    api('create_plan',**params,device={'op':'status'})
    wait(lambda:api()['jobs'][0]['status']=='完成',10)
    assert '内存占用' in api()['jobs'][0]['detail']
    assert '内存占用' in api()['messages'][-1]['content']
    print('PASS local system snapshot and disabled device actions',flush=True)

def check_console():
    # All files and credentials in this test belong to the disposable fixture.
    api('settings',value={'terminal':True,'scripts':True,'files':True})
    r=subprocess.run([exe,'chat'],input='/status\n/history\n/tasks\n查询终端系统\n下一轮\n/quit\n',
                     env=env,text=True,capture_output=True,timeout=18)
    assert r.returncode==0 and '查询完成' in r.stdout and '模拟回复。完成' in r.stdout, r.stderr
    assert '语音已关闭' in r.stdout and '第一个' in r.stdout and 'dummy-token' not in r.stdout
    script=root/'files/review.py'
    script.write_text("import os,resource,math\nassert 'HOTCAT_HOME' not in os.environ\n"
                      "assert not os.path.exists('/home') and not os.path.exists('/proc')\n"
                      "assert resource.getrlimit(resource.RLIMIT_NPROC)==(0,0)\nprint('SANDBOX_OK',math.sqrt(49))\n")
    api('chat',text='申请受限脚本')
    wait(lambda: not api()['live']['busy'])
    assert api()['messages'][-1]['content']=='请在终端确认'
    bad=subprocess.run([exe,'review'],input='RUN\n',text=True,capture_output=True,timeout=6,env=env)
    assert bad.returncode!=0 and 'SANDBOX_OK' not in bad.stdout
    if '--sandbox' in sys.argv:
        review_terminal(b'no','已拒绝')
        api('chat',text='申请受限脚本')
        wait(lambda:not api()['live']['busy'])
        review_terminal(b'RUN','SANDBOX_OK 7.0')
        assert 'SANDBOX_OK' not in str(api())
        assert request_json('script_preview').get('error')
        script.write_text('import time\ntime.sleep(15)\n')
        api('chat',text='申请受限脚本')
        wait(lambda:not api()['live']['busy'])
        review_terminal(b'RUN','隔离脚本超时',success=False)
        print('PASS isolated Python, tty confirmation, no host data or result upload',flush=True)
    api('settings',value={'scripts':False,'terminal':False})
    assert request_json('script_preview').get('error')
    print('PASS interactive CLI, read-only tool, non-TTY rejection and opt-out',flush=True)

def review_terminal(answer,expected,success=True):
    import pty,select
    master,slave=pty.openpty()
    child=subprocess.Popen([exe,'review'],stdin=slave,stdout=slave,stderr=slave,env=env)
    os.close(slave)
    try:
        out=b''
        deadline=time.monotonic()+12
        while time.monotonic()<deadline:
            if select.select([master],[],[],.15)[0]:
                try:chunk=os.read(master,8192)
                except OSError:break
                if not chunk:break
                out+=chunk
                if b'RUN' in out and b' > ' in out and answer:
                    os.write(master,answer+b'\n')
                    answer=None
            elif child.poll() is not None:break
        log=out.decode(errors='replace')
        assert (child.wait(2)==0)==success and expected in log,log[-450:]
    finally:
        if child.poll() is None:child.kill();child.wait()
        os.close(master)

def check_io():
    start=api()
    assert not start['chats'] and not start['settings']['voice']
    try:urllib.request.urlopen(addr+'/api',b'{}')
    except urllib.error.HTTPError as e:assert e.code==403
    else:raise AssertionError("missing auth")
    api('settings',value={'chat_key':'dummy-token','chat_url':mock,'files':True})
    if '--search' in sys.argv:
        api('settings',value={'web':True})
        turn('工具search')
        receipt=api()['messages'][-1]['web']
        assert receipt['searches']==1 and receipt['pages']==0 and receipt['failures']==1
        assert receipt['links'] and not receipt['links'][0]['read']
        print("PASS retained sources after blocked page",flush=True)
    turn('工具remember')
    st=api()
    assert 'dummy-token' not in str(st) and st['memories'][0]['text']=='喜欢猫'
    assert st['messages'][-2]['memoryWrite']=='完成'
    for question in ('请记住我偏爱青色','空口答应','拒绝的记忆'):
        api('chat',text=question)
        wait(lambda:not api()['live']['busy'])
        state=api()
        answer=state['messages'][-1]['content']
        assert '[chat' not in answer and not state['live']['error']
        assert [m['text'] for m in state['memories']].count('偏爱青色')==1
        assert not any('验证码' in m['text'] for m in state['memories'])
        if question=='请记住我偏爱青色':
            assert answer=='我记住了。' and state['messages'][-2]['memoryWrite']=='完成'
        else:
            assert '没有收到' in answer,answer
    mem=next(m for m in state['memories'] if m['text']=='偏爱青色')
    key=dict(id=mem['id'],rev=mem['rev'],previous=mem['text'])
    api('remember',**key,text=mem['text'],kind='event',importance=5,topics='颜色')
    assert request_json('forget',**key).get('error')
    assert request_json('remember',**key,text='冲突更新').get('error')
    print('PASS memory claim repair, rejected write, tags, stale edit and delete',flush=True)
    first=st['active']
    api('rename',id=first,text='第一个')
    turn('工具remind')
    check_reminder_edits()
    turn('工具save_file')
    assert (root/'files/cat.txt').read_text()=='测试文件'
    api('settings',value={'edit': True})
    turn('工具trash_file')
    assert not (root/'files/cat.txt').exists()
    versions=api('versions')
    assert len(versions)==1
    api('settings',value={'files':False})
    assert request_json('versions').get('error')
    assert request_json('restore',name='cat.txt',version=versions[0]).get('error')
    assert not (root/'files/cat.txt').exists()
    api('settings',value={'files':True,'edit':True})
    api('restore',name='cat.txt',version=versions[0])
    assert (root/'files/cat.txt').read_text()=='测试文件'
    api('chat',text='延迟')
    api('select',id=0)
    turn('你好')
    new=api()['active']
    assert new!=first
    time.sleep(1.6)
    assert len(api()['messages'])==2
    api('task', text='整理资料')
    wait(lambda:api()['jobs'][0]['status']=='完成')
    check_task_title()
    api('create_plan',kind='后台任务',text='读取缺失文件')
    wait(lambda:api()['jobs'][0]['status']=='失败')
    failed=api()['jobs'][0]
    assert 'read_file' in failed['detail'] and '工具未完成' in failed['detail']
    api('delete_job',id=failed['id'],rev=failed['rev'])
    stopped=cancel_running_task()
    api('remind',text='时间到',due=int(time.time())+2)
    wait(lambda:api()['jobs'][0]['status']=='已到时')
    halt()
    launch()
    st=api()
    assert st['active']==new and len(st['chats'])==2 and st['settings']['chat_key']
    assert st['jobs'][0]['status']=='已到时'
    notice=next(x for x in st['inbox'] if x['text']=='时间到')
    api('ack_notice',token=notice['token'])
    assert notice not in api()['inbox']
    assert request_json('ack_notice',token=notice['token']).get('error')
    assert all(j['id']!=stopped for j in st['jobs'])
    assert '已取消任务的迟到回复' not in str(st['messages'])
    api('delete_chat',id=new)
    api('select',id=first)
    assert api()['chats'][0]['title']=='第一个'
    if '--search' in sys.argv:
        assert api()['messages'][1]['web']==receipt
    assert '这条应被丢弃' not in str(api()['messages'])
    check_scheduled()
    check_documents()
    check_system_schedule()
    check_condition()
    check_console()
    print('PASS auth, SSE, tags, file, memory, reminders, jobs, edits, deletion, conflict, interruption, restart',flush=True)

def mobile():
    import http.client
    def post(op, status, cookie='', origin='https://cat.example', **kwargs):
        conn=http.client.HTTPConnection('127.0.0.1',p,timeout=5)
        conn.request("POST","/api",json.dumps(dict(op=op,**kwargs)), {
            "Host":"cat.example","X-Forwarded-Proto":"https","Origin":origin,
            "Content-Type":"application/json","Cookie":cookie})
        r=conn.getresponse()
        assert r.status==status,(op,r.status)
        value=r.getheader("Set-Cookie","")
        assert token.encode() not in r.read()
        conn.close()
        return value
    post('state',403)
    code=api('pair-code')['code']
    post('pair',403,code='invalid')
    post('pair',403,code=code,origin='https://other.example')
    session=post('pair',200,code=code)
    assert 'Secure' in session and 'SameSite=Strict' in session and 'HttpOnly' in session
    cookie=session.split(';')[0]
    post('pair',403,code=code)
    post('state',200,cookie)
    for op in ('script_preview','script_claim','script_done','script_reject'):post(op,403,cookie)
    post('pair-code',403,cookie)
    post('state',403,cookie,origin='https://other.example')
    halt()
    launch()
    post('status',200,cookie)
    post('logout',200,cookie)
    post('status',403,cookie)
    new=post('pair',200,code=api('pair-code')['code']).split(';')[0]
    api('revoke-phones')
    post('status',403,new)
    print("PASS mobile pairing, cookies, origin, restart, logout, revocation",flush=True)

def check_mic():
    # No credentials. Cold start with the local keyword detector only.
    api('settings',value={'voice':True})
    try:
        wait(lambda:api()['live']['ready'] or api()['live']['audio_error'],15)
        live=api()['live']
        assert live['ready'],live['audio_error']
        print('PASS audio opened',flush=True)
        for i in range(12):
            time.sleep(.5)
            live=api('status')['live']
            assert live['ready'] and not live['audio_error'],live
        print('PASS local standby for 6s',flush=True)
    finally:
        api('settings',value={'voice':False})
        wait(lambda:not api()['live']['ready'])
        print('PASS mic disabled',flush=True)

exe=str(pathlib.Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix='cat-e2e-') as directory:
    root=pathlib.Path(directory)
    p=port()
    addr=f'http://127.0.0.1:{p}'
    env=dict(os.environ,HOTCAT_PORT=str(p),HOTCAT_HOME=directory,HOTCAT_HTTPS_HOST="cat.example")
    try:
        launch()
        if '--mic' in sys.argv:
            check_mic()
        else:
            model=ThreadingHTTPServer(('127.0.0.1',0), Model)
            mock=f'http://127.0.0.1:{model.server_port}/chat'
            threading.Thread(target=model.serve_forever,daemon=True).start()
            mobile()
            check_io()
            model.shutdown()
    finally:
        halt()
