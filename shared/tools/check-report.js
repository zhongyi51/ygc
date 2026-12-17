// Optional browser test. The standalone report itself has no dependencies.
"use strict";
const {chromium}=require("playwright");
const assert=require("node:assert/strict");
const fs=require("node:fs");
const path=require("node:path");
(async()=>{
 const browser=await chromium.launch({headless:true,executablePath:process.env.CHROMIUM||undefined});
 try{
  const page=await browser.newPage({viewport:{width:1200,height:1150},locale:"zh-CN",offline:true});
  const errors=[];
  page.on("pageerror",e=>errors.push(e.message));
  const report=fs.readFileSync(path.resolve(process.argv[2]),"utf8");
  await page.setContent(report);
  assert.deepStrictEqual(errors,[]);
  const state=await page.evaluate(()=>({groups:rows.length,heading:el("heading").textContent,bytes:document.body.innerText.length}));
  assert.equal(state.groups,393);
  assert(state.heading.includes("p99"));
  assert(state.bytes>450);
  if(process.env.CHECK_DIR)await page.screenshot({path:path.join(process.env.CHECK_DIR,"desktop.png"),fullPage:true});
  for(const [width,dark] of [[1200,false],[736,true],[375,false],[320,true]]){
   await page.setViewportSize({width,height:940});
   await page.emulateMedia({colorScheme:dark?"dark":"light"});
   const inspected=await page.evaluate((wide)=>{
    const set=(name,key)=>{
     el(name).value=key;
     el(name).dispatchEvent(new Event("change"));
    };
    let count=0;
    function check(ok,msg){if(!ok)throw new Error([msg,suite,work,metric,choice].join("/"));}
    for(const suiteName of Object.keys(suites)){
     set("suite",suiteName);
     for(const opt of [...el("work").options]){
      set("work",opt.value);
      for(const m of [...el("metric").options]){
       if(!wide && m.index!==0 && m.value!=="total_ms")continue;
       set("metric",m.value);
       const buttons=[...el("plot").querySelectorAll("button")];
       check(buttons.length===subset.length,"row count");
       check(!/NaN|Infinity|undefined/.test(el("plot").textContent+el("heading").textContent),"invalid plot");
       if(suiteName==="service" && m.index===0)check(el("heading").textContent.includes("端到端响应"),"service heading");
       check(document.documentElement.scrollWidth<=window.innerWidth+1,"horizontal page overflow");
       for(const [i,b] of buttons.entries()){
        if(wide || i===buttons.length-1){
         b.click();
         check(choice===i&&b.getAttribute("aria-pressed")==="true","focus");
         check(el("notes").textContent.includes(String(subset[i].checksum)),"checksum");
         const phaseData=["bg","overlap","inline","budget","dual","pace","sliced","paced-slice"].includes(subset[i].engine);
         check((el("stack").style.display!=="none")===phaseData,"phase visibility");
         if(phaseData)check(el("stack").children.length===4&&el("legend").textContent.includes("清扫"),"phases");
         check(!/NaN|Infinity|undefined/.test(el("facts").textContent+el("tails").textContent+el("contrast").textContent+el("interval").textContent+el("description").textContent),"invalid detail");
         if(suiteName==="service")check(el("tails").textContent.includes("完整响应") && el("facts").textContent.includes("超过 10 ms"),"service detail");
         check(b.lastElementChild.previousElementSibling.previousElementSibling.textContent===micro(median(subset[i].samples[m.value])),"value");
         count++;
        }
       }
       if(wide){
        set("reference","0");
        check(el("interval").textContent.length>4,"comparison");
       }
      }
     }
    }
    return count;
   },width===1200);
   assert(inspected>20);
   console.log(width,dark?"dark":"light",inspected);
   if(process.env.CHECK_DIR&&width===375){
    await page.selectOption("#suite","share");
    await page.selectOption("#work","hub-frozen");
    await page.selectOption("#metric","round_p99_us");
    await page.screenshot({path:path.join(process.env.CHECK_DIR,"mobile.png"),fullPage:true});
   }
  }
  assert.deepStrictEqual(errors,[]);
 }finally{await browser.close();}
})().catch(error=>{console.error(error);process.exitCode=1;});
