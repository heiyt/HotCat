'use strict';
const $=id=>document.getElementById(id);
const phone=location.protocol==='https:';
let locked=false;
if(phone){
 $('logout').hidden=false;
 $('login').classList.add('pair');
 $('login').querySelector('h2').textContent='连接热猫';
 const mark=document.querySelector('.brand svg').cloneNode(true);
 $('login').prepend(mark);
 $('logout').onclick=async()=>{try{await request('logout');location.reload()}catch(e){note(e.message)}};
 $('loginHint').textContent='在电脑上打开「获取手机配对码」，或在泰山派执行 hotcat pair-code。配对后，这台设备会保持登录 30 天。';
 $('unlock').querySelector('input').setAttribute('aria-label','一次性配对码');
 $('unlock').querySelector('input').placeholder='16 位配对码';
 $('unlock').querySelector('input').autocapitalize='none';
 $('unlock').querySelector('button').textContent='配对并登录';
 $('login').oncancel=e=>e.preventDefault();
}
let key=phone?'':location.hash.slice(1)||sessionStorage.getItem('cat')||'';
if(location.hash) history.replaceState(null,'',location.pathname);
let page='chat', data, last='', prefs=false, message='', until=0, polling=false, refresh=false;
const elem=(tag,txt,cls)=>{let el=document.createElement(tag);if(cls)el.className=cls;el.textContent=txt;return el};
const btn=(txt,run)=>{let b=elem('button',txt,'flat');b.type='button';b.onclick=run;return b};
for(const [id,title] of Object.entries({chat:'聊天',voice:'语音',memory:'记忆',tasks:'任务',devices:'设备',settings:'设置'})){
 const b=btn(title,()=>{
  const entering=id==='voice'&&page!==id;
  if(page==='chat'&&id!==page)$('messages').replaceChildren();
  page=id;
  for(const s of document.querySelectorAll('main section'))s.hidden=s.id!==id;
  for(const n of $('nav').children)n.classList.toggle('on',n===b);
  last='';
  if(entering)enterVoice();else sync();
 });
 if(id==='chat')$('pendingApproval').onclick=()=>b.click();
 $('nav').append(b);b.classList.toggle('on',page===id);
}
function note(s){message=s;until=Date.now()+4000;$('banner').hidden=false;$('banner').textContent=s}
async function request(op,more={}){
 const response=await fetch('/api',{method:'POST',headers:{...(!phone?{Authorization:'Bearer '+key}:{}),'Content-Type':'application/json'},body:JSON.stringify({op,...more}),signal:AbortSignal.timeout(7000)});
 if(response.status===403){if(phone){locked=true;if(data){location.reload();throw Error('登录已过期')}if(!$('login').open)$('login').showModal();throw Error(op==='pair'?'配对码无效或已过期，请重新获取':'请先配对')}key='';sessionStorage.removeItem('cat');if(!$('login').open)$('login').showModal();throw Error('请使用本机访问令牌')}
 const v=await response.json();if(v.error)throw Error(v.error);return v;
}
async function act(op,more={}){
 try{let v=await request(op,more);last='';await sync();return v}catch(e){note(e.message)}
}
$('unlock').onsubmit=async e=>{
 e.preventDefault();
 const input=e.target.querySelector('input');
 if(phone){
  if(!/^[0-9a-f]{16}$/i.test(input.value.trim())){$('loginError').textContent='请输入完整的 16 位配对码';return}
  try{await request('pair',{code:input.value.trim()});locked=false;$('loginError').textContent=''}
  catch(e){$('loginError').textContent=e.message;return}
 }else key=input.value.trim();
 input.value='';$('login').close();sync()
};
function bubble(line){
 const box=elem('div','','bubble '+line.role);
 if(line.voice){
  const label=line.role==='user'?line.voice+'语音':line.voice==='访客'?'访客回复':'语音回复';
  box.append(elem('small',label+(line.temporary?' · 临时，挂断后清空':''),'voiceLabel'));
 }
 if(line.role!=='assistant'){
  box.append(line.content);
  if(line.memoryWrite)box.append(elem('small','记忆写入 · '+line.memoryWrite,'voiceLabel'));
  return box;
 }
 const content=line.content.replace(/^- (?=\S)/gm,'• ');
 // Keep all model output as text, including HTML. Only render paired bold markers.
 let end=0;
 for(const match of content.matchAll(/\*\*([^*\n]+)\*\*/g)){
  box.append(content.slice(end,match.index),elem('strong',match[1]));
  end=match.index+match[0].length;
 }
 box.append(content.slice(end));
 replyActions(box,line);
 const info=line.web;
 if(!info)return box;
 const rows=[];
 for(const source of info.links){
  let url;
  try{url=new URL(source.url)}catch{continue}
  if(!['https:','http:'].includes(url.protocol)||url.username||url.password)continue;
  const link=elem('a',source.title);
  link.href=url.href;link.target='_blank';link.rel='noopener noreferrer nofollow';
  link.append(elem('small',(source.read?'已读取网页':'搜索结果')+' · '+url.hostname));
  rows.push(link);
 }
 const label=[];
 if(info.searches)label.push('搜索摘要');
 if(info.pages)label.push('已读取 '+info.pages+' 个网页');
 if(!label.length)label.push(info.failures?'联网未取得资料':'本轮未联网');
 if(info.failures && (info.pages||info.searches))label.push('部分请求失败');
 const footer=elem(rows.length?'details':'div','','sources');
 const caption=elem(rows.length?'summary':'small',label.join(' · ')+(rows.length?'  ·  查看 '+rows.length+' 条来源':''));
 footer.append(caption,...rows);
 box.append(footer);
 return box;
}
let openingVoice=false;
async function enterVoice(){
 if(openingVoice)return;
 openingVoice=true;
 $('talk').disabled=true;
 if(!data?.settings.voice){$('phase').textContent='正在开启语音…';$('who').textContent=''}
 try{await request('voice_enter')}catch(e){note(e.message)}
 finally{openingVoice=false;await sync()}
}
const voiceLabels={connecting:'连接中',listening:'聆听中',recognizing:'正在识别',thinking:'思考中',speaking:'说话中'};
const toolLabels={
 volume:'调节音量',mute:'静音',unmute:'取消静音',brightness:'调节亮度',telemetry:'控制板读数',system_info:'系统状态',
 save_file:'新建文件',save_last_reply:'保存上一条回复',read_file:'读取文件',list_files:'列出文件',update_file:'更新文件',trash_file:'移入回收区',rename_file:'重命名文件',
 request_script:'提交脚本',script_run:'执行脚本',script_reject:'拒绝脚本',script_status:'查询脚本状态',host_command:'主机命令',terminal_query:'终端查询',
 search:'搜索',read_page:'读取网页',remember:'保存记忆',correct_memory:'修正记忆',goodbye:'结束对话',
 background:'创建后台任务',condition:'设置触发条件',device_schedule:'定时控制设备',remind:'设置提醒',schedule:'创建定时任务',
 plan_steps:'制定分步计划',jobs:'查询任务',job_history:'查看执行记录',pause_job:'暂停任务',resume_job:'恢复任务',cancel:'取消任务'
};
function renderActivity(events){
 const el=$('activity');
 if(!events.length){el.textContent='还没有调用记录。';return}
 // Show the newest turn first and its calls in chronological order.
 // Receipts without a saved user message stay separate.
 const groups=new Map();
 for(const event of events){
  const key=event.userMsg??event;
  if(!groups.has(key))groups.set(key,[]);
  groups.get(key).push(event);
 }
 el.replaceChildren(...Array.from(groups.values(),group=>{
  group.reverse();
  const first=group[0];
  const heading=[new Date(first.at*1000).toLocaleDateString(),first.who];
  if(first.background)heading.push('后台任务');
  else if(first.userMsg)heading.push('对话',group.length+' 次调用');
  const box=elem('div','','box');
  box.append(elem('small',heading.join(' · ')));
  for(const e of group){
   const line=elem('p',new Date(e.at*1000).toLocaleTimeString()+' · '+(toolLabels[e.tool]||e.tool)+' · ');
   const reason=e.reason?'（'+e.reason+'）':'';
   line.append(elem(['失败','待核实'].includes(e.status)?'strong':'span',e.status+reason));
   box.append(line);
  }
  return box;
 }));
}
function display(){
 const {live:l,settings:c}=data;
 const fault=c.voice&&!l.ready&&!l.enrolling&&!!l.audio_error;
 const blocked=fault&&l.flow?.audio_driver_wait;
 const retry=fault&&l.flow?.audio_retry_ms!=null;
 const audioState=blocked?'等待声卡释放':retry?'等待自动重试':fault?'正在恢复语音':'音频未就绪';
 $('name').textContent=c.name;$('status').textContent=!c.voice?'文字模式':l.ready?l.active?'对话中':'等待唤醒':audioState;
 const clockWarning=l.flow?.clock_paused?'设备时间异常，已暂停任务调度。系统校时后会自动恢复。':'';
 const error=Date.now()<until?message:l.error||clockWarning||l.queue_warning||(c.voice&&l.audio_error)||l.notice;
 $('banner').textContent=error;$('banner').hidden=!error;
 const pending=$('pendingApproval');
 const waiting=data.pendingApproval==='host'?'主机命令':data.pendingApproval==='script'?'工作区脚本':'';
 pending.hidden=page==='chat'||!waiting;
 if(!pending.hidden)pending.textContent=waiting+'待确认 · 去聊天页查看 →';
 $('talk').textContent=!c.voice&&!openingVoice?'重新开启':l.active?'挂断':'直接对话';
 $('talk').disabled=openingVoice||(c.voice&&!l.ready);
 $('talk').hidden=fault;
 $('retryAudio').hidden=!retry||blocked;
 $('retryAudio').disabled=openingVoice||!retry||blocked;
 const inCall=c.voice&&l.ready&&l.active;
 const phase=inCall?(voiceLabels[l.phase]||'聆听中'):c.voice?$('status').textContent:openingVoice?'正在开启语音…':'语音已关闭';
 if($('phase').textContent!==phase)$('phase').textContent=phase;
 const hint=l.phase==='speaking'?'可以随时打断我':l.phase==='connecting'?'正在连接豆包':l.phase==='listening'?'请直接说话':'可以继续说';
 const speaker=c.engine==='seeduplex'?'豆包访客':l.who==='主人'||l.who==='访客'?l.who:'';
 $('who').textContent=!c.voice||!l.ready?'':inCall?[speaker,hint].filter(Boolean).join(' · '):'说「'+c.wake+'」唤醒我';
 if(fault)$('who').textContent=blocked?'系统会自动复查，暂时可用文字聊天':'文字聊天和任务仍可使用';
 if($('cat').getAttribute('class')!==(l.emotion||'neutral'))$('cat').setAttribute('class',l.emotion||'neutral');
 $('mouth').setAttribute('ry',l.speaking?Math.min(10,l.mouth/7):0);
 $('stopChat').hidden=!l.busy;
 $('stopChat').textContent=data.queued?.length?'全部停止':'停止';
 $('send').textContent=l.busy&&l.who==='本机'?'排队发送':'发送 ↑';
 $('finger').textContent=l.enrolling?'正在录音，请连续说话 4 秒':c.print?'已在本机保存声纹特征。短句可能无法判断身份。':'暂未录入。开放模式下语音按访客权限处理。';
 if(data.seedVoices)seedVoices=data.seedVoices;
 if(!prefs||(!prefs.dirty&&JSON.stringify(prefs.raw)!==JSON.stringify(c)))makePrefs(c);
 if(page==='devices'){
 const f=l.flow;
 if(f){
  const progress=p=>p.source+' · '+p.stage+(p.plan?' · 计划已完成 '+p.plan.join('/'):'')+(p.tool?' · '+(toolLabels[p.tool]||p.tool):'')+(p.round?' · 第 '+p.round+' 轮':'')+(p.last_result?' · 上次回执 '+p.last_result:'');
  const lines=[f.foreground?progress(f.foreground):'前台空闲'+(f.last_turn?' · 上轮'+f.last_turn:''),'后台运行 '+f.jobs.length+' / 2'+(f.last_job?' · 最近'+f.last_job:''),...f.jobs.map(progress)];
  if(l.clock){
   const syncState=f.clock_paused?'等待校时 · 任务调度已暂停':l.clock.synchronized===true?'已同步':l.clock.synchronized===false?'未同步':'同步状态未知';
   lines.unshift('设备时间 '+(l.clock.local||'读取失败')+' · '+syncState);
  }
  if(l.model_health){
   const h=l.model_health,minutes=Math.floor(l.uptime_s/60);
   lines.push('已运行 '+Math.floor(minutes/60)+' 小时 '+minutes%60+' 分钟 · 模型请求进行中 '+h.pending+'，完成 '+h.completed+'，重试 '+h.retries+'，失败 '+h.failures);
   const r=h.routing;
   if(r){
    const low=[r.daily_low?'日常':'',r.complex_low?'复杂':''].filter(Boolean);
    lines.push('最近模型 · '+(r.last_slot?(r.last_model||r.last_slot)+'（'+r.route_reason+'）':'尚未调用')+' · 余额切换 '+r.switches+' 次'+(low.length?' · '+low.join('、')+'模型近期额度不足':''));
   }
   const recovered=f.audio_last_recovery_ms;
   lines.push('语音故障 '+f.audio_faults+' 次 · 已恢复 '+f.audio_recoveries+' 次'+(recovered==null?'':' · 最近恢复用时 '+(recovered/1000).toFixed(2)+' 秒'));
   if(fault)lines.push(audioState+(retry?' · 本次等待 '+(f.audio_retry_ms/1000)+' 秒':''));
  }
  if(f.mcp)lines.push('本轮 MCP · '+f.mcp);
  if(l.tone){
   const mood={happy:'开心',sad:'低落',playful:'俏皮',curious:'好奇',angry:'生气',surprised:'惊讶',sleepy:'困倦'};
   lines.push('对话语气 · '+(mood[l.tone[0]]||l.tone[0])+' · '+l.tone[1]+'/100');
  }
  const panel=$('runtimeFlow');
  if(panel.dataset.state!==JSON.stringify(lines)){panel.dataset.state=JSON.stringify(lines);panel.replaceChildren(...lines.map(s=>elem('p',s)))}
 }
 const t=l.telemetry;const fresh=t&&Date.now()/1000-t.at<6;
 $('hardware').textContent='控制板 · '+l.board+'　麦克风 · '+(l.ready?'就绪':'未连接')+'　整机 · '+(fresh?(t.amps??'—')+' A / '+(t.watts??'—')+' W':'暂无读数');
 }
 if(!data.chats)return;
 if(page==='devices'&&$('activity').dataset.rev!==data.revision){
  renderActivity(data.recentTools||[]);
  $('activity').dataset.rev=data.revision;
 }
 if(page==='memory'){renderMemories(data.memories);return}
 if(page!=='chat'&&page!=='tasks')return;
 const sig=page==='tasks'?JSON.stringify([data.goals,c.proactive,data.jobs,data.inbox,c.files,c.tools]):JSON.stringify([page,data.active,data.chats,data.messages,data.queued,data.queueTurns,data.hostRequest,data.review,c.files,l.draft,l.busy]);
 if(last===sig)return;last=sig;
 if(page==='chat'){
 renderHistory(data.chats,data.active);
 const m=$('messages');const near=m.scrollHeight-m.scrollTop-m.clientHeight<120;const change=m.dataset.chat!=data.active;m.dataset.chat=data.active;
 watchImage.disconnect();m.replaceChildren();
 if(!data.messages.length&&!l.busy){let empty=elem('div','','empty');empty.append(document.querySelector('.brand svg').cloneNode(true),elem('h1','想聊点什么？'),elem('p','输入文字，或切换到语音唤醒我。'));m.append(empty)}
 for(const line of data.messages)m.append(bubble(line));
 if(l.busy)m.append(bubble({role:'assistant',content:l.draft||'正在思考…'}));
 for(const [index,text] of (data.queued||[]).entries()){
  const pending=bubble({role:'user',content:text});
  pending.prepend(elem('small','排队中','voiceLabel'));
  const turn=data.queueTurns?.[index];
  if(turn){
   const ref={turn,previous:text};
   pending.append(btn('编辑',()=>{
    const value=prompt('修改排队消息',text);
    if(value!==null&&value!==text)act('edit_queued',{...ref,text:value});
   }),btn('取消排队',()=>act('cancel_queued',ref)));
  }
  m.append(pending);
 }
 showApprovals(m);
 if(near||change||waiting)m.scrollTop=m.scrollHeight;
 }
 if(page==='tasks')renderJobs(data.jobs);
}
async function sync(){
 if(locked)return;
 if(!phone&&!key){if(!$('login').open)$('login').showModal();return}
 if(polling){refresh=true;return}
 polling=true;
 try{
 const full=page!=='voice'||!data;
 const since=(!full||data?.chats)?data?.revision:undefined;
 const s=await request(full?'state':'status',{since});
 if(!full&&page!=='voice'){refresh=true;return}
 if(!phone)sessionStorage.setItem('cat',key);
 data=s.unchanged?{...data,...s}:s;
 if(!full)delete data.chats;
 display();
 }catch(e){if(locked){$('status').textContent='等待配对';return}note(e.message);$('status').textContent='连接中断'}finally{polling=false;if(refresh){refresh=false;void sync()}}
}
$('stopChat').onclick=()=>act('stop');
$('compose').onsubmit=async e=>{e.preventDefault();if(!data||$('send').disabled)return;
 const area=e.target.querySelector('textarea'),text=area.value.trim();if(!text)return;
 $('send').disabled=true;
 const ok=await act('chat',{text,active:Number($('messages').dataset.chat)});
 if(ok&&area.value.trim()===text)area.value='';
 $('send').disabled=false;
};
$('compose').querySelector('textarea').onkeydown=e=>{if(e.key==='Enter'&&!e.shiftKey&&!e.isComposing){e.preventDefault();$('compose').requestSubmit()}};
$('new').onclick=$('mobileNew').onclick=()=>act('select',{id:0});
const listDialog=$('chatList'),editor=$('chatEditor');
$('browse').onclick=()=>{
 listDialog.append($('library'));
 listDialog.showModal();
};
$('closeList').onclick=()=>listDialog.close();
listDialog.onclose=()=>$('side').append($('library'));
let historyKey='';
function renderHistory(chats,active){
 const sig=JSON.stringify([active,chats]);
 if(sig===historyKey)return;
 historyKey=sig;
 const current=chats.find(c=>c.id===active);
 const title=$('current');
 title.disabled=!current;
 title.querySelector('span').textContent=current?.title||'新对话';
 title.onclick=()=>current&&editTitle(current);
 const list=$('history');
 list.replaceChildren();
 if(!chats.length)list.append(elem('p','还没有历史聊天'));
 for(const chat of chats){
  const row=elem('div','',chat.id===active?'on':'');
  const select=btn(chat.title,()=>{
   if(listDialog.open)listDialog.close();
   if(active!==chat.id)act('select',{id:chat.id});
  });
  select.title=chat.title;
  if(chat.id===active)select.setAttribute('aria-current','true');
  const edit=btn('',()=>editTitle(chat));
  edit.append(title.querySelector('svg').cloneNode(true));
  edit.setAttribute('aria-label','修改标题 · '+chat.title);
  edit.title='修改标题或删除';
  row.append(select,edit);
  list.append(row);
 }
}
function editTitle(chat){
 const input=$('chatTitle'),error=$('titleError');
 input.value=chat.title;error.textContent='';
 let saving=false;
 const submit=async remove=>{
  if(saving)return;
  const text=input.value.trim();
  if(!remove&&!text){error.textContent='标题不能为空';return}
  if(remove&&!confirm('删除「'+chat.title+'」及聊天内容？已保存的记忆和任务会保留。'))return;
  saving=true;
  for(const b of editor.querySelectorAll('button'))b.disabled=true;
  try{
   const id=chat.id;
   await request(remove?'delete_chat':'rename',remove?{id}:{id,text});
   editor.close();last='';await sync();
  }catch(e){error.textContent=e.message}
  finally{saving=false;for(const b of editor.querySelectorAll('button'))b.disabled=false}
 };
 editor.oncancel=e=>{if(saving)e.preventDefault()};
 $('renameChat').onsubmit=e=>{e.preventDefault();submit(false)};
 $('deleteChat').onclick=()=>submit(true);
 $('cancelTitle').onclick=()=>editor.close();
 editor.showModal();input.select();
}
$('talk').onclick=()=>data?.settings.voice?act(data.live.active?'hang':'call'):enterVoice();
$('retryAudio').onclick=async()=>{
 $('retryAudio').disabled=true;
 try{await act('retry_audio')}finally{await sync()}
};
initMemory();
initTasks();
initFiles();
$('refresh').onclick=async()=>{let v=await act('system');if(v)$('stats').textContent=JSON.stringify(v,null,2)};
$('clear').onclick=()=>{if(confirm('删除声纹并恢复开放模式？')){prefs=false;act('clear_print')}};
$('enroll').onclick=()=>{if(confirm('开始采集 4 秒本机麦克风声音？仅保存声纹特征，当前语音将暂停。')){prefs=false;act('enroll',{consent:true})}};
initSettings();
// A notification carries no state. Always reconcile from authenticated snapshots,
// including on the first event after reconnect or a hidden tab becoming visible.
let pushHealthy=false,subscription;
async function changes(){
 let backoff=1000;
 while(true){
  if(locked||!data||document.hidden){await new Promise(r=>setTimeout(r,1000));continue}
  subscription=new AbortController();
  let watchdog;
  const reset=()=>{
   clearTimeout(watchdog);
   watchdog=setTimeout(()=>subscription.abort(),12000);
  };
  try{
   reset();
   const res=await fetch('/api',{method:'POST',headers:{...(!phone?{Authorization:'Bearer '+key}:{}),'Content-Type':'application/json'},body:'{"op":"events"}',signal:subscription.signal});
   if(!res.ok||!res.headers.get('content-type')?.includes('text/event-stream'))throw Error('状态推送不可用');
   const reader=res.body.pipeThrough(new TextDecoderStream()).getReader();
   let pending='';
   for(;;){
    const {done,value}=await reader.read();
    if(done)break;
    reset();pushHealthy=true;backoff=1000;
    pending+=value;
    const split=pending.lastIndexOf('\n\n');
    if(split>=0){
     if(pending.slice(0,split).includes('data: sync'))void sync();
     pending=pending.slice(split+2);
    }
    if(pending.length>2048)throw Error('状态事件过长');
   }
  }catch{
   subscription.abort();
   pushHealthy=false;
   await new Promise(r=>setTimeout(r,backoff));
   backoff=Math.min(15000,backoff*2);
  }finally{clearTimeout(watchdog);pushHealthy=false}
 }
}
document.addEventListener('visibilitychange',()=>{
 if(document.hidden)subscription?.abort();else void sync();
});
async function poll(){
 if(!document.hidden)await sync();
 setTimeout(poll,pushHealthy?5000:document.hidden?3000:page==='voice'?150:data?.live.busy?350:1200);
}
poll();
void changes();
