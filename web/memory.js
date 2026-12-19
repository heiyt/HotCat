'use strict';
let memorySnapshot,editingMemory;
function initMemory(){
 const results=$('recallResults'),review=$('memoryReview');
 $('reviewMemories').onclick=async()=>{
  const version=memorySnapshot;
  try{
   const rows=await request('review_memories');
   if(version!==memorySnapshot)return;
   review.replaceChildren(elem('p',rows.length?'这些个人记录可能矛盾，已暂停用于回答。请核对并修改或忘记过时的内容。':'未发现明显冲突。仅检查常见的姓名、称呼、居住地和偏好等明确表述。'));
   for(const record of rows){
    const box=elem('div','','box');
    box.append(elem('small',record.slot),elem('p',record.text),btn('核对并修改',()=>openMemory(record)),btn('忘记这条',()=>{
     if(confirm('忘记「'+record.text+'」？')){
      memorySnapshot=undefined;
      act('forget',{id:record.id,rev:record.rev,previous:record.text});
     }
    }));
    review.append(box);
   }
  }catch(err){note(err.message)}
 };
 $('recallForm').onsubmit=async e=>{
  e.preventDefault();
  const text=e.target.elements.query.value.trim();
  const version=memorySnapshot;
  try{
   const rows=await request('recall_preview',{text});
   if(memorySnapshot!==version||$('recallForm').elements.query.value.trim()!==text)return;
   results.replaceChildren(...rows.map(r=>elem('p',(r.conflict?'待核对 · ':r.related?'共同主题 · ':r.concept?'相关概念 · ':'')+r.text)));
   if(!rows.length)results.textContent='没有有效记忆';
  }catch(err){results.textContent=err.message}
 };
 const dialog=$('memoryEditor'),form=$('memoryForm');
 $('add').onclick=()=>openMemory();
 $('cancelMemory').onclick=()=>dialog.close();
 form.onsubmit=async e=>{
  e.preventDefault();
  const f=form.elements;
  const value={text:f.text.value.trim(),kind:f.kind.value,importance:Number(f.importance.value),topics:f.topics.value.trim()};
  if(editingMemory){
   const {id,rev,text}=editingMemory;
   Object.assign(value,{id,rev,previous:text});
  }
  if(f.expires.value)value.expires=Math.floor(new Date(f.expires.value).getTime()/1000);
  $('saveMemory').disabled=true;
  try{
   await request('remember',value);
   dialog.close();
   memorySnapshot=undefined;
   await sync();
  }catch(e){$('memoryError').textContent=e.message}
  finally{$('saveMemory').disabled=false}
 };
}
function openMemory(record){
 editingMemory=record;
 const form=$('memoryForm'),f=form.elements;
 form.reset();
 $('memoryHeading').textContent=record?'修改记忆':'添加记忆';
 $('memoryError').textContent='';
 if(record){
  for(const key of ['text','kind','topics','importance'])f[key].value=record[key]??'';
  if(record.expires){
   const t=new Date(record.expires*1000);
   f.expires.value=new Date(t.getTime()-t.getTimezoneOffset()*60000).toISOString().slice(0,19);
  }
 }
 $('memoryEditor').showModal();
}
function renderMemories(records){
 const signature=JSON.stringify(records);
 if(signature===memorySnapshot)return;
 memorySnapshot=signature;
 $('recallResults').replaceChildren();
 $('memoryReview').replaceChildren();
 const list=$('memories');
 list.replaceChildren();
 if(!records.length){list.textContent='还没有长期记忆。';return}
 appendMemories(list,records);
}
function appendMemories(list,records){
 const date=t=>new Date(t*1000).toLocaleString();
 const kinds={personal:'个人',work:'工作',event:'事件'};
 const sources={legacy:'旧记录',manual:'手动',text:'文字',voice:'主人语音'};
 for(const record of records){
  const {id,rev,text,kind,source,created,time,expires,importance,confidence,topics}=record;
  const box=elem('div',text,'box'),row=elem('div','','row');
  const details=[kinds[kind],sources[source],created&&'创建 '+date(created),time&&'更新 '+date(time),
   importance&&'重要度 '+importance+'/5',confidence&&'可信度 '+confidence+'/100',
   expires&&(expires*1000<=Date.now()?'已过期 ':'到期 ')+date(expires),topics].filter(Boolean);
  box.append(elem('div',details.join(' · '),'voiceLabel'));
  row.append(btn('修改',()=>openMemory(record)),btn('忘记',()=>{
   if(confirm('删除这条记忆？')){
    memorySnapshot=undefined;
    act('forget',{id,rev,previous:text});
   }
  }));
  box.append(row);
  list.append(box);
 }
 if(records.length===150){
  const {time,id}=records.at(-1);
  const more=btn('查看更早的记忆',async()=>{
   more.disabled=true;
   try{
    const rows=await request('older_memories',{id,time});
    if(!more.isConnected)return;
    more.remove();
    if(!rows.length)note('已到最早记录');
    appendMemories(list,rows);
   }catch(e){more.disabled=false;note(e.message)}
  });
  list.append(more);
 }
}
