"""Headless Chromium UI test, local HTML fixture, disposable browser profile."""
import pathlib
import subprocess
import sys
import tempfile

root = pathlib.Path(__file__).resolve().parents[1] / 'web'
load = lambda f: (root / f).read_text(encoding='utf-8')
setup = r"""
sessionStorage.setItem('cat','fixture');
const sent=[];
const fixture={settings:{model:'gpt-6.3-astra',astra_high:true,daily_model:'qwen3.7-flash',chat_key:true,model_fallback:true,daily_key:false,engine:'classic',name:'测试',voice:true,identity:'open',tools:true,files:true,
   quiet_start:0,quiet_end:0,notify:true,mcp:false,reply_style:'natural',tone_continuity:true,proactive:false,auto_memory:true,turn_steps:6,asr:'file',idle:30,pause:600},
   live:{active:false,busy:true,who:'本机',ready:true,emotion:'neutral',board:'模拟',draft:'回复'},
   active:1,chats:[{id:1,title:'历史'}],messages:[],queued:['队列一','队列二'],queueTurns:[2,3],
   goals:[{id:9,title:'外壳',next:'检查间隙',state:'待跟进',rev:1,steps:['检查间隙','试装'],progress:0}],inbox:[{token:'unique',kind:'提醒',count:2,text:'<测试>',at:123456}],jobs:[{id:'doc',kind:'后台任务',status:'失败',title:'文档',output_name:'demo.md',recoverable:1,rev:9}],recentTools:[],memories:[{id:1,rev:7,text:'测试',importance:3,topics:'检索',kind:'event'}],revision:'test'};
window.fetch=async(url,o)=>{
 const v=JSON.parse(o.body);sent.push(v);
 if(v.op==='file_save_reply'||v.op==='file_preview')return new Response(JSON.stringify({name:v.name,bytes:1,content:'A'}));
 if(v.op==='review_memories')return new Response(JSON.stringify([{...fixture.memories[0],slot:'居住地',text:'我住在杭州'}]));
 if(v.op==='recall_preview')return new Response(JSON.stringify([{text:'关联记录',related:true}]));
 if(v.op==='events')return new Promise(()=>{});
 return new Response(JSON.stringify(['status','state'].includes(v.op)?fixture:{ok:true}));
};
window.prompt=()=> '重新编辑';
"""
checks = r"""
const pause=()=>new Promise(resolve=>setTimeout(resolve,30));
const check=(v,msg)=>{if(!v)throw Error(msg)};
const press=(id,txt)=>[...$(id).querySelectorAll('button')].find(b=>b.textContent==txt).click();
(async()=>{
 await pause();
 check(bubble({role:'user',memoryWrite:'完成',content:'示例'}).textContent.includes('记忆写入 · 完成'),'receipt');
 check(bubble({role:'user',voice:'访客',content:'短句'}).querySelector('small').textContent==='访客语音','guest label');
 check(bubble({role:'assistant',voice:'访客',content:'答'}).querySelector('small').textContent==='访客回复','guest reply');
 check(bubble({role:'user',voice:'主人',content:'接着说'}).querySelector('small').textContent==='主人语音','owner label');
 saveReply({id:7,content:'装配记录'},1);
 const saveForm=$('filePanel').querySelector('form'),fileName=saveForm.querySelector('input'),format=saveForm.querySelector('select');
 check(saveForm.scrollWidth<=saveForm.clientWidth&&fileName.value==='装配记录.md','save layout');
 format.value='.txt';format.onchange();check(fileName.value==='装配记录.txt','text format');
 format.value='';format.onchange();check(fileName.value==='装配记录','no suffix');
 fileName.value='控制器.v1.ini';fileName.oninput();check(format.value==='','custom format');
 saveForm.requestSubmit();await pause();
 check(sent.some(x=>x.op==='file_save_reply'&&x.name==='控制器.v1.ini'),'exact save name');
 const downloads=[];
 HTMLAnchorElement.prototype.click=function(){downloads.push(this.download)};
 press('fileActions','下载到本机');
 $('closeFiles').click();await pause();
 const links=document.createElement('div');fileLinks(links,[{name:'底座.STEP',bytes:1}]);
 links.querySelector('.assetRow button:last-child').click();await pause();
 check(downloads.join(',')==='控制器.v1.ini,底座.STEP','workspace and chat downloads');
 press('messages','编辑');await pause();
 press('messages','取消排队');await pause();
 check(sent.some(x=>x.op==='edit_queued'&&x.turn===2&&x.text==='重新编辑'),'edit');
 check(sent.some(x=>x.op==='cancel_queued'&&x.turn===2),'cancel');
 fixture.live.model_health={pending:1,completed:20,retries:2,failures:1,routing:{last_slot:'日常',route_reason:'余额不足切换',switches:1,complex_low:true}};
 fixture.live.uptime_s=3720;
 fixture.live.flow={audio_faults:3,audio_recoveries:2,foreground:{plan:[1,2],source:'文字',stage:'工具执行',tool:'mcp_sensor',round:2},jobs:[],mcp:'已连接'};
 fixture.live.tone=['happy',62];
 press('nav','设备');await pause();
 const flow=$('runtimeFlow').textContent;
 check(flow.includes('mcp_sensor')&&flow.includes('第 2 轮')&&flow.includes('开心')&&flow.includes('已连接'),'runtime state');
 check(flow.includes('余额不足切换')&&flow.includes('复杂模型近期额度不足'),'fallback status');
 check(flow.includes('已运行 1 小时 2 分钟')&&flow.includes('重试 2')&&flow.includes('已恢复 2 次')&&flow.includes('计划已完成 1/2'),'runtime health');
 press('nav','任务');await pause();
 $('goalPanel').open=true;
 check($('goalList').textContent.includes('检查间隙'),'goals');
 check($('goalList').textContent.includes('已完成 0 / 2 步'),'goal step progress');
 press('goalList','完成当前步骤');await pause();
 check(sent.some(x=>x.op==='goal_action'&&x.action==='advance'&&x.rev===1),'advance step');
 press('goalList','一天后跟进');await pause();
 check(sent.some(x=>x.op==='goal_action'&&x.action==='day'&&x.rev===1),'snooze');
 const goals=$('goalForm').elements;
 goals.namedItem('title').value='外壳';goals.next.value='检查\n试装';goals.job.value='doc';$('goalForm').requestSubmit();await pause();
 check(sent.some(x=>x.op==='add_goal'&&x.job==='doc'&&x.next==='检查\n试装'&&x.delay===86400&&x.text==='外壳'),'add goal');
 check($('taskInbox').textContent.includes('提醒 × 2')&&$('taskInbox').textContent.includes('<测试>'),'inbox');
 press('taskInbox','标为已读');await pause();
 check(sent.some(x=>x.op==='ack_notice'&&x.token==='unique'),'ack');
 window.confirm=()=>true;
 press('jobs','恢复文档');await pause();
 check(sent.some(x=>x.op==='recover_document'&&x.id==='doc'&&x.rev===9),'recover document');
 fixture.settings.tools=false;await sync();
 check(!$('jobs').textContent.includes('恢复文档'),'revoke document');
 fixture.settings.tools=true;await sync();
 $('newJob').click();
 let f=$('reminder').elements;
 f.kind.value='条件触发';f.kind.onchange();f.combine.value='any';f.combine.onchange();
 f.hold.value='30';f.text.value='硬件提醒';f.threshold2.value='80';
 check(!$('secondRow').hidden,'second');
 $('jobSave').click();await pause();
 check(sent.some(x=>x.op==='create_plan'&&x.rule.hold===30&&x.rule.any&&x.rule.second.threshold===80),'rule');
 press('nav','设置');await pause();
 let p=$('prefs').elements;
 check(p.daily_key.type==='password'&&p.daily_model.value==='qwen3.7-flash'&&p.model_fallback.checked,'daily settings');
 check(p.daily_model.type==='text'&&p.model.type==='text','free model fields');
 p.daily_model.value='vendor/any-model';
 p.daily_key.value='fixture-only';p.model_fallback.checked=false;p.mcp.checked=true;p.proactive.checked=true;p.reply_style.value='brief';p.quiet_start.value='22';p.quiet_end.value='7';$('prefs').requestSubmit();
 await pause();check(sent.some(x=>x.op==='settings'&&x.value.quiet_start===22&&x.value.quiet_end===7&&x.value.proactive&&x.value.mcp&&x.value.reply_style==='brief'&&x.value.daily_key==='fixture-only'&&x.value.model_fallback===false&&!('chat_key' in x.value)&&x.value.daily_model==='vendor/any-model'),'settings');
 press('nav','记忆');await pause();check($('memories').textContent.includes('事件'),'memory');
 $('recallForm').elements.query.value='PCB';$('recallForm').requestSubmit();await pause();
 check($('recallResults').textContent.includes('共同主题 · 关联记录'),'recall');
 $('reviewMemories').click();await pause();
 check($('memoryReview').textContent.includes('我住在杭州'),'memory review');
 press('memoryReview','忘记这条');await pause();
 check(sent.some(x=>x.op==='forget'&&x.previous==='我住在杭州'&&x.rev===7),'resolve memory');
 $('add').click();const mem=$('memoryForm').elements;
 mem.text.value='演示工作';mem.kind.value='work';mem.importance.value='4';$('saveMemory').click();await pause();
 check(sent.some(x=>x.op==='remember'&&x.kind==='work'&&x.importance===4&&x.text==='演示工作'),'new memory');
 press('memories','修改');await pause();
 check(mem.kind.value==='event'&&mem.topics.value==='检索','memory prefill');
 mem.importance.value='5';$('saveMemory').click();await pause();
 check(sent.some(x=>x.op==='remember'&&x.id===1&&x.rev===7&&x.previous==='测试'&&x.importance===5),'edit memory');
 press('nav','语音');await pause();check($('status').textContent==='等待唤醒','standby');
 fixture.live.active=true;fixture.live.phase='recognizing';await sync();
 check($('status').textContent==='对话中'&&$('phase').textContent==='正在识别','phase');
 fixture.live.who='访客';await sync();check($('who').textContent.startsWith('访客 · '),'guest in call');
 fixture.live.who='主人';await sync();check($('who').textContent.startsWith('主人 · '),'owner in call');
 fixture.settings.engine='seeduplex';await sync();check($('who').textContent.startsWith('豆包访客 · '),'guest cloud');
 document.body.innerText='TEST_PASS';
})().catch(e=>document.body.innerText='TEST_FAIL '+e.message);
"""
js = '\n'.join([setup] + [load(s + '.js') for s in ('settings','files','tasks','memory','app')] + [checks])
html = load('index.html').replace('/*STYLE*/', load('style.css')).replace('/*JS*/', js)
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as d:
    page = pathlib.Path(d) / 'fixture.html'
    page.write_text(html, encoding='utf-8')
    for width in (390, 1136):
        r = subprocess.run([sys.argv[1], '--headless', '--disable-background-networking',
                            '--no-first-run', '--disable-extensions', '--disable-gpu',
                            '--user-data-dir=' + d + '/profile' + str(width), '--dump-dom',
                            '--virtual-time-budget=3000', f'--window-size={width},810', page.as_uri()],
                           capture_output=True, timeout=30)
        body = r.stdout.decode('utf-8',errors='replace').split('<body>')[-1]
        assert 'TEST_PASS</body>' in body, (r.returncode,body[:120])
        print('PASS', width, 'downloads, save formats, runtime, queue, goals, conditions, quiet hours, MCP, reply style, memory, voice')
