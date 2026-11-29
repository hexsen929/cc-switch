const assert = require('node:assert/strict');
const fs = require('node:fs');
const {chromium} = require(process.env.QA_PW);
(async()=>{
 const browser=await chromium.launch({executablePath:process.env.QA_CHROME,headless:true,args:['--no-sandbox']});
 const results=[]; fs.mkdirSync('ui-evidence',{recursive:true});
 try {
  for(const [w,theme] of [[360,'compact'],[600,'compact'],[940,'compact'],[600,'comfortable-dark']]){
   const page=await browser.newPage({viewport:{width:w+32,height:1160},deviceScaleFactor:1});
   const errors=[];page.on('pageerror',e=>errors.push(e.message));
   const name='intent-'+w+'-'+theme;
   try{
    await page.goto('http://127.0.0.1:3000/qa-intent.html?width='+w+(theme.includes('dark')?'&dark&comfortable':''));
    const rows=page.locator('.intent-member'); await rows.nth(1).waitFor({timeout:35000}); await page.evaluate(()=>document.fonts.ready);
    const row=rows.first(); await row.locator('input').waitFor(); await page.screenshot({path:'ui-evidence/'+name+'.png',fullPage:true});
    const bb=async l=>{const b=await l.boundingBox();assert.ok(b);return b};
    const a=await bb(row.locator('.intent-member-provider select')), m=await bb(row.locator('.intent-member-model input')), pick=await bb(row.locator('.intent-member-model button[aria-haspopup]')), fetch=await bb(row.locator('.intent-model-fetch')), opt=await bb(row.locator('.intent-member-option select')), act=await bb(row.locator('.intent-member-actions'));
    assert.ok(m.width>=135,'model input width '+m.width);
    assert.ok(m.x+m.width<=pick.x+1 && pick.x+pick.width<=fetch.x+1,'overlapping model controls');
    assert.ok(Math.abs(m.y+m.height/2-fetch.y-fetch.height/2)<=2 && Math.abs(m.y+m.height/2-pick.y-pick.height/2)<=2,'wrapped model controls');
    const r2=await bb(rows.nth(1).locator('.intent-member-model input'));
    assert.ok(Math.abs(m.x-r2.x)<=1 && Math.abs(m.width-r2.width)<=1,'columns vary between members');
    if(w>=600){assert.ok(Math.abs(opt.y-a.y)<=1 && Math.abs(opt.y-fetch.y)<=1 && Math.abs(act.y-opt.y)<=1,'wide fields misaligned');}else{assert.ok(m.y>=a.y+a.height && opt.y>=m.y+m.height,'narrow layout not stacked');}
    assert.ok(await page.locator('#root').evaluate(el=> el.scrollWidth<=el.clientWidth+1),'horizontal overflow');
    await row.locator('.intent-model-fetch').focus();await page.keyboard.press('Enter');
    const choice=page.getByRole('option',{name:'selected-test-model'});await choice.waitFor();await choice.click();
    assert.equal(await row.locator('input').inputValue(),'selected-test-model');
    await rows.nth(1).getByRole('button',{name:'上移'}).click();assert.equal(await row.locator('input').inputValue(),'claude-sonnet-4-6');
    await rows.nth(1).getByRole('button',{name:'移除'}).click();assert.equal(await rows.count(),1);
    assert.deepEqual(errors,[]); results.push({width:w,theme,modelWidth:m.width,modelCenter:m.y+m.height/2,fetchCenter:fetch.y+fetch.height/2,providerWidth:a.width});
   }catch(e){await page.screenshot({path:'ui-evidence/'+name+'-error.png',fullPage:true});console.error(errors);throw e;}finally{await page.close();}
  }
  console.log(JSON.stringify(results));fs.writeFileSync('ui-evidence/geometry.json',JSON.stringify(results,null,2));
 }finally{await browser.close();}
})().catch(e=>{console.error(e);process.exitCode=1});
