// Run with node --test tests/download.test.js. No browser profile or service needed.
const {test}=require('node:test');
const assert=require('node:assert/strict');
const vm=require('node:vm');
const fs=require('node:fs');
const path=require('node:path');
const source=fs.readFileSync(path.join(__dirname,'../web/files.js'),'utf8');

function download(file){
 let blob,clicked,revoked;
 const ctx={
  Blob,atob,IntersectionObserver:class {},
  document:{
   createElement(tag){
    assert.equal(tag,'a');
    return {click(){clicked=this.download},remove(){}};
   },
   body:{append(){}}
  },
  URL:{createObjectURL(b){blob=b;return 'blob:local'},revokeObjectURL(url){revoked=url}},
  setTimeout(fn){fn()}
 };
 vm.runInNewContext(source,ctx);
 ctx.downloadFile(file);
 assert.equal(revoked,'blob:local');
 return {name:clicked,blob};
}

test('HTML keeps its name and bytes, with no active HTML blob',async()=>{
 const content='\ufeff<!doctype html>\r\n<title>热猫</title><script>throw 1</script>';
 for(const name of ['作品.html','my.page.HTM','page.HTML']){
  const f=download({name,content});
  assert.equal(f.name,name);
  assert.equal(f.blob.type,'application/octet-stream');
  assert.deepEqual(Buffer.from(await f.blob.arrayBuffer()),Buffer.from(content));
 }
});

test('binary data and defensive fallback names',async()=>{
 const file=download({name:'压缩.zip',base64:'AP8=',mime:'application/octet-stream'});
 assert.equal(file.name,'压缩.zip');
 assert.deepEqual([...new Uint8Array(await file.blob.arrayBuffer())],[0,255]);
 assert.equal(download({name:'原文.txt',content:''}).name,'原文.txt');
 assert.equal(download({name:'draft.exe',content:'test'}).name,'draft.exe.txt');
 assert.equal(download({name:'a.bin',base64:'AAA='}).name,'a.bin');
 assert.equal(download({name:'page.html.exe',base64:'AAA='}).name,'page.html.exe.bin');
});
