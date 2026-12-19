'use strict';
const jobFilters={
 '全部':()=>true,
 '进行中':j=>['执行中','应用中','取消中'].includes(j.status)||(j.kind==='后台任务'&&j.status==='等待中'),
 '计划':j=>j.kind!=='后台任务'&&['等待中','已暂停'].includes(j.status),
 '已结束':j=>['完成','部分完成','已到时','失败','已取消','待核实'].includes(j.status)
};
let jobFilter='全部',jobsKey='',logId=0,logKey='';
function initTasks(){
 $('goalForm').onsubmit=async e=>{
  e.preventDefault();
  const form=e.target,values=new FormData(form),submit=form.querySelector('button');
  submit.disabled=true;
  try{
   if(await act('add_goal',{text:values.get('title'),next:values.get('next'),delay:Number(values.get('delay')),job:values.get('job')}))form.reset();
  }finally{submit.disabled=false}
 };
 for(const label of Object.keys(jobFilters)){
  const b=btn(label,()=>{jobFilter=label;renderJobs(data?.jobs||[])});
  b.dataset.filter=label;
  $('jobFilters').append(b);
 }
 $('newJob').onclick=()=>openJob();
 $('jobBack').onclick=()=>$('jobDialog').close();
 $('logClose').onclick=()=>$('jobLog').close();
 $('jobLog').onclose=()=>{logId=0;logKey=''};
}
function periodLabel(n){
 if(!n)return '仅一次';
 if(n===86400)return '每天';
 if(n===604800)return '每周';
 if(n%3600===0)return '每 '+n/3600+' 小时';
 if(n%60===0)return '每 '+n/60+' 分钟';
 return '每 '+n+' 秒';
}
const metrics={
 cpu:['CPU 温度','℃',125,70],memory:['内存占用','%',100,85],
 watts:['整机功率','W',10000,10],milliamps:['整机电流','mA',100000,1000]
};
const events={board_offline:'控制板掉线',board_online:'控制板恢复连接',file_added:'工作区新增文件'};
const actions={model:'交给模型处理',notify:'发送提醒',status:'查询设备状态',volume:'设置音量',mute:'静音',unmute:'取消静音',brightness:'调节亮度'};
const isCondition=j=>['温度监控','条件触发'].includes(j.kind);
const jobKind=j=>isCondition(j)?'条件触发':j.kind;
function actionLabel(device){
 return actions[device.op]+(device.value==null?'':' '+device.value+'%');
}
function jobSummary(j){
 const op=j.device?' · '+actionLabel(j.device):'';
 if(isCondition(j)){
  const action=op||(j.run_model?' · 交给模型处理':' · 提醒');
  if(j.rule?.event)return (events[j.rule.event]||'未知事件')+action;
  const [name,unit]=metrics[j.rule?.metric||'cpu'];
  const second=j.rule?.second;
  const extra=second?(j.rule.any?' 或 ':' 且 ')+metrics[second.metric][0]+(second.comparison==='lte'?'≤':'≥')+second.threshold+metrics[second.metric][1]:'';
  return name+' '+(j.rule?.comparison==='lte'?'≤':'≥')+' '+j.threshold+' '+unit+extra+(j.rule?.hold?' 持续 '+j.rule.hold+' 秒':'')+action;
 }
 if(!j.due)return '立即执行'+(j.readout?' · 朗读摘要':'');
 const label=['已暂停','等待中'].includes(j.status)?'下次 ':'计划 ';
 return label+new Date(j.due*1000).toLocaleString()+' · '+periodLabel(j.period)+op+(j.readout?' · 朗读摘要':'');
}
function jobDetail(str){
 return str.replace(/^(步骤 \d+ · )(\w+)$/,(_,prefix,n)=>prefix+({system_info:'读取设备状态',telemetry:'读取控制板',search:'联网搜索',read_page:'阅读网页',save_file:'保存文件',list_files:'列出文件',read_file:'读取文件'}[n]||n));
}
function renderGoals(goals,jobs){
 const due=goals.filter(g=>g.state==='待跟进').length;
 $('goalSummary').textContent='长期目标 · '+goals.filter(g=>g.state!=='已完成').length+' 个进行中'+(due?' · '+due+' 个待跟进':'');
 $('goalHelp').textContent=(data.settings.proactive?'已开启空闲跟进，关联的后台任务结束后才会提醒。':'主动跟进已关闭，可在设置的“系统与通知”中开启。')+' 相关目标可用于主人对话，不会自动执行。';
 const select=$('goalForm').elements.namedItem('job'),chosen=select.value;
 select.replaceChildren(new Option('不关联',''));
 for(const j of jobs.filter(j=>j.kind==='后台任务')){
  select.add(new Option((j.title||j.text).slice(0,48)+' · '+j.status,j.id,false,j.id===chosen));
 }
 const list=$('goalList');
 list.replaceChildren();
 for(const g of goals){
  const entry=elem('div','','box job');
  entry.append(elem('strong',g.title),elem('small',g.state+(g.state==='进行中'?' · '+new Date(g.due*1000).toLocaleString():'')));
  if(g.job)entry.append(elem('small','关联任务 · '+g.job+' · '+g.status));
  if(g.suggestion)entry.append(elem('p',g.suggestion,'jobText'));
  const steps=g.steps||[g.next],done=g.progress||0;
  if(steps.length>1){
   entry.append(elem('small','已完成 '+done+' / '+steps.length+' 步'));
   const plan=elem('ol','');
   steps.forEach((s,i)=>plan.append(elem('li',(i<done?'已完成 · ':i===done?'当前 · ':'')+s,i===done?'jobActive':'')));
   entry.append(plan);
  }else entry.append(elem('p',(g.state==='已完成'?'已完成 · ':'下一步 · ')+g.next,'jobText'));
  if(g.deferred>0&&g.state!=='已完成')entry.append(elem('small','当前步骤已推迟 '+g.deferred+' 次'));
  const actions=elem('div','','row jobActions'),change=action=>act('goal_action',{id:g.id,rev:g.rev,action});
  if(g.state!=='已完成')actions.append(done+1<steps.length?btn('完成当前步骤',()=>change('advance')):btn('完成',()=>change('done')),btn('一天后跟进',()=>change('day')),btn('一周后跟进',()=>change('week')));
  actions.append(btn('删除',()=>{if(confirm('删除目标「'+g.title+'」？关联任务会保留。'))change('delete')}));
  entry.append(actions);
  list.append(entry);
 }
}
function renderJobs(jobs){
 const key=JSON.stringify([data.goals,data.settings.proactive,jobs,jobFilter,data.settings.files,data.settings.tools,data.inbox]);
 if(key===jobsKey)return;
 jobsKey=key;
 renderGoals(data.goals||[],jobs);
 const inbox=$('taskInbox'),notices=data.inbox||[];
 inbox.hidden=!notices.length;
 inbox.replaceChildren();
 if(notices.length)inbox.append(elem('strong','未读通知'));
 for(const n of notices){
  const row=elem('div','','row');
  const label=n.kind+(n.count>1?' × '+n.count:'')+' · '+new Date(n.at*1000).toLocaleString();
  row.append(elem('small',label),btn('标为已读',()=>act('ack_notice',{token:n.token})));
  inbox.append(row,elem('p',n.text,'jobText'));
 }
 if(logId){
  const current=jobs.find(j=>j.id===logId);
  if(current)showLog(current);else $('jobLog').close();
 }
 for(const b of $('jobFilters').children){
  const label=b.dataset.filter;
  b.textContent=label+' '+jobs.filter(jobFilters[label]).length;
  b.classList.toggle('on',label===jobFilter);b.setAttribute('aria-pressed',String(label===jobFilter));
 }
 const list=$('jobs');
 list.replaceChildren();
 const shown=jobs.filter(jobFilters[jobFilter]);
 if(!shown.length){
  const empty=elem('div','','jobIdle');
  empty.append(elem('strong',jobs.length?'这里暂时没有任务':'让热猫帮你做件事'),
   elem('p',jobs.length?'切换分类查看其他任务。':'可以新建任务，也可以直接对热猫说“每晚八点帮我整理科技新闻”。'));
  list.append(empty);
 }
 for(const j of shown){
  const title=j.title||j.text;
  const plan=jobFilters['计划'](j),running=jobFilters['进行中'](j);
  const unavailable=j.rule?.event==='file_added'&&!data.settings.files;
  const status=unavailable&&j.status==='等待中'?'工作区关闭':j.status==='等待中'?(isCondition(j)?'监控中':running?'排队中':'待触发'):j.status;
  const box=elem('div','','box job');
  const meta=elem('div','','row');
  const fault=unavailable||['失败','部分完成','待核实'].includes(j.status)||/^(失败|未检测)/.test(j.detail||'');
  meta.append(elem('span',status,fault?'jobFault':plan||running?'jobActive':''),elem('small',jobKind(j)));
  box.append(meta,elem('strong',title),elem('small',jobSummary(j)));
  if(j.detail)box.append(elem('p',jobDetail(j.detail),'jobText'));
  if(j.output_name&&!j.files?.length)box.append(elem('small','目标文件 · '+j.output_name));
  if(data.settings.files)fileLinks(box,j.files);
  const actions=elem('div','','row jobActions');
  const payload={id:j.id,rev:j.rev};
  actions.append(btn('详情',()=>showLog(j)));
  if(j.recoverable&&data.settings.files&&data.settings.tools){
   actions.append(btn('恢复文档',()=>{
    if(confirm('核对工作区里的「'+j.output_name+'」？缺失时会用已生成的正文重新创建，同名不同内容会停止。不会重新调用模型或运行工具。'))act('recover_document',payload);
   }));
  }
  if(!running)actions.append(btn(plan?'编辑':'改名',()=>openJob(j)));
  if(plan||(j.status==='待核实'&&(j.period>0||isCondition(j)))){
   const resume=j.status!=='等待中';
   actions.append(btn(resume?'恢复':'暂停',()=>act(resume?'resume_job':'pause_job',payload)));
  }
  if(plan||(running&&!['应用中','取消中'].includes(j.status))||j.status==='待核实'){
   actions.append(btn(running?'停止':'取消',()=>{
    if(confirm('停止「'+title.slice(0,50)+'」的后续步骤及重复触发？已完成的操作会保留。'))act('cancel',payload);
   }));
  }
  if(!running){
   const remove=btn('删除',()=>{
    if(confirm('删除「'+title.slice(0,50)+'」及其执行记录？将停止后续触发，已产生的聊天和文件会保留。'))act('delete_job',payload);
   });
   remove.classList.add('jobDelete');actions.append(remove);
  }
  box.append(actions);list.append(box);
 }
}
async function showLog(j){
 const dialog=$('jobLog'),key=JSON.stringify(j);
 if(logKey===key&&dialog.open)return;
 logId=j.id;logKey=key;
 $('logHeading').textContent='任务详情 · '+j.status;
 $('logInfo').replaceChildren(elem('strong',j.title||j.text),elem('small',jobSummary(j)),elem('p',j.title&&j.title!==j.text?'原始内容 · '+j.text:''));
 if(data.settings.files)fileLinks($('logInfo'),j.files);
 if(!dialog.open){$('logItems').textContent='正在获取…';dialog.showModal()}
 try{
  const rows=await request('job_events',{id:j.id});
  if(key!==logKey)return;
  $('logItems').replaceChildren();
  if(!rows.length)$('logItems').append(elem('p',j.detail||'暂无历史记录'));
  for(const r of rows){
   const item=elem('div','');
   item.append(elem('small',new Date(r.at*1000).toLocaleString()+' · '+r.status),elem('p',jobDetail(r.detail)));
   $('logItems').append(item);
  }
 }catch(e){if(key===logKey)$('logItems').textContent=e.message}
}
function localJobTime(ms){
 return new Date(ms-new Date(ms).getTimezoneOffset()*60000).toISOString().slice(0,19);
}
function openJob(j){
 const dialog=$('jobDialog'),form=$('reminder'),f=form.elements;
 const rename=!!j&&!jobFilters['计划'](j);
 const active=data?.active;
 $('jobHeading').textContent=!j?'新建任务':rename?'修改名称':'编辑'+jobKind(j);
 $('kindLabel').hidden=!!j;f.kind.disabled=!!j;f.kind.value=j?jobKind(j):'后台任务';
 f.text.maxLength=rename?120:4096;
 $('taskNameLabel').hidden=rename;
 f.taskName.value=j?.title||'';
 f.text.value=j?(rename?j.title||j.text:j.text):'';
 f.when.value=localJobTime(j?.due?j.due*1000:Math.ceil(Date.now()/60000)*60000+300000);
 const period=j?.period||0;
 f.period.replaceChildren();
 for(const n of new Set([0,300,900,1800,3600,86400,604800,period]))f.period.add(new Option(periodLabel(n),n));
 f.period.value=String(period);
 f.output_name.value='';
 f.readout.checked=!!j?.readout;
 f.metric.replaceChildren(...Object.entries(metrics).map(([id,[label]])=>new Option(label,id)));
 for(const [id,label] of Object.entries(events)){
  const o=new Option(label,id);
  o.disabled=id==='file_added'&&!data.settings.files;
  f.metric.add(o);
 }
 f.metric.value=j?.rule?.event||j?.rule?.metric||'cpu';
 f.comparison.value=j?.rule?.comparison||'gte';
 const second=j?.rule?.second;
 f.metric2.replaceChildren(...Object.entries(metrics).map(([id,[label,unit]])=>new Option(label+'（'+unit+'）',id)));
 f.metric2.value=second?.metric||'memory';
 f.comparison2.value=second?.comparison||'gte';
 f.combine.value=second?(j.rule.any?'any':'all'):'';
 f.hold.value=j?.rule?.hold||0;
 function secondChanged(){
  const [, ,max,initial]=metrics[f.metric2.value];
  f.threshold2.max=max;f.threshold2.value=initial;
 }
 secondChanged();if(second)f.threshold2.value=second.threshold;
 f.metric2.onchange=secondChanged;
 function combination(){
  const event=!!events[f.metric.value];
  $('combinedRow').hidden=f.hold.disabled=f.combine.disabled=event;
  $('secondRow').hidden=f.metric2.disabled=f.comparison2.disabled=f.threshold2.disabled=event||!f.combine.value;
 }
 f.combine.onchange=combination;
 function metricChanged(){
  combination();
  const event=!!events[f.metric.value];
  $('thresholdRow').hidden=f.threshold.disabled=f.comparison.disabled=event;
  if(event)return;
  const [,unit,max,initial]=metrics[f.metric.value];
  $('thresholdUnit').textContent='阈值（'+unit+'）';
  f.threshold.max=max;f.threshold.value=initial;
 }
 f.metric.onchange=()=>{metricChanged();hintsForAction()};metricChanged();
 if(j?.threshold)f.threshold.value=j.threshold;
 function fields(){
  const kind=f.kind.value,op=f.operation.value;
  const device=!!op&&!['notify','model'].includes(op);
  const level=['brightness','volume'].includes(op);
  f.output_name.disabled=$('outputLabel').hidden=!!j||kind!=='后台任务'||!data.settings.files||!data.settings.tools;
  $('schedule').disabled=$('schedule').hidden=rename||!['定时执行','提醒'].includes(kind);
  $('triggerFields').disabled=$('triggerFields').hidden=rename||kind!=='条件触发';
  f.operation.disabled=$('actionLabel').hidden=rename||!['条件触发','定时执行'].includes(kind);
  f.level.disabled=$('valueLabel').hidden=!level;
  if(level){
   const sound=op==='volume';
   f.level.min=sound?0:10;f.level.max=sound?80:100;
   $('valueUnit').textContent=(sound?'音量（0–80%）':'亮度（10–100%）');
   f.level.value=j?.device?.op===op?j.device.value:'';
  }
  f.readout.disabled=$('readLabel').hidden=rename||!(op==='status'||op==='model'||kind==='后台任务');
  $('instruction').hidden=f.text.disabled=device&&!rename;
  $('jobLabel').textContent=rename?'显示名称':op==='notify'||kind==='提醒'?'提醒内容':'让热猫做什么';
  hintsForAction();
  $('jobError').textContent='';
 }
 function hintsForAction(){
  const kind=f.kind.value,op=f.operation.value;
  const device=!!op&&!['notify','model'].includes(op);
  const condition=events[f.metric.value]?
   (f.metric.value==='file_added'?'只检测新增文件，不读取文件名或正文给模型。':'只有实际掉线或恢复时才触发。'):
   '达到阈值时触发一次，读数恢复后可再次触发。功率、电流需要控制板。';
  if(!rename&&kind==='条件触发'){
   $('jobHint').textContent=condition+(op==='model'?'每次触发都会请求模型，可能重复计费。仅允许只读工具。':device?'执行前会重新检查设备权限。':'只发送提醒。');
   return;
  }
  $('jobHint').textContent=rename?'保留原始任务和执行结果。':device?
   '按上面的动作和参数直接执行，不调用模型。执行时会重新检查系统权限和设备状态。':{
   '后台任务':'立即交给模型处理。填写文件名会把最终正文保存到工作区。',
   '提醒':'按浏览器本地时间通知，不调用对话模型。',
   '定时执行':'每次触发都会调用模型，重复执行可能持续计费。请勿用文字安排修改系统设置。'
  }[kind];
 }
 function setActions(){
  const first={'定时执行':'model','条件触发':'notify'}[f.kind.value];
  const ops=first&&!rename?[first,...(first==='notify'?['model']:[]),'status','volume','mute','unmute','brightness']:[];
  f.operation.replaceChildren(...ops.map(id=>{
   const o=new Option(actions[id],id);
   o.disabled=id!=='notify'&&((!data.settings.tools&&(id!=='model'||first==='notify'))||(!data.settings.volume&&!['status','model'].includes(id)));
   return o;
  }));
  if(j?.device&&!rename)f.operation.value=j.device.op;
  if(j?.run_model&&!rename)f.operation.value='model';
  fields();
 }
 f.operation.onchange=fields;f.kind.onchange=setActions;setActions();
 dialog.oncancel=e=>{if($('jobSave').disabled)e.preventDefault()};
 form.onsubmit=async e=>{
  e.preventDefault();
  if($('jobSave').disabled)return;
  const payload={text:f.text.value.trim()};
  if(!f.operation.disabled&&!['notify','model'].includes(f.operation.value)){
   payload.device={op:f.operation.value};
   if(!f.level.disabled)payload.device.value=Number(f.level.value);
   payload.text=actionLabel(payload.device);
  }
  if(!payload.text){$('jobError').textContent='请填写任务内容';return}
  if(j)Object.assign(payload,{id:j.id,rev:j.rev});else payload.active=active;
  if(!rename){payload.kind=f.kind.value;payload.title=f.taskName.value.trim()}
  if(!$('schedule').disabled){
   payload.due=Math.floor(new Date(f.when.value).getTime()/1000);
   payload.period=Number(f.period.value);
   if(!Number.isFinite(payload.due)||payload.due*1000<=Date.now()){$('jobError').textContent='请选择未来时间';return}
  }
  if(!f.output_name.disabled)payload.output_name=f.output_name.value.trim();
  if(!$('triggerFields').disabled){
   payload.run_model=f.operation.value==='model';
   if(events[f.metric.value])payload.rule={event:f.metric.value};
   else{
    payload.rule={metric:f.metric.value,comparison:f.comparison.value};
    payload.threshold=Number(f.threshold.value);
    if(f.combine.value||Number(f.hold.value))payload.rule.hold=Number(f.hold.value);
    if(f.combine.value){
     payload.rule.any=f.combine.value==='any';
     payload.rule.second={metric:f.metric2.value,comparison:f.comparison2.value,threshold:Number(f.threshold2.value)};
    }
   }
  }
  if(!f.readout.disabled)payload.readout=f.readout.checked;
  $('jobBack').disabled=$('jobSave').disabled=true;
  try{
   await request(!j?'create_plan':rename?'edit_job':'change_plan',payload);
   dialog.close();if(!j)jobFilter='全部';
   last='';await sync();note(j?'修改已保存':'任务已创建');
  }catch(err){$('jobError').textContent=err.message}
  finally{$('jobBack').disabled=$('jobSave').disabled=false}
 };
 dialog.showModal();
}
