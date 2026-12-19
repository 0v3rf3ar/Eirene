(()=>{
 const errors=[];
 addEventListener('error',e=>errors.push(e.message||'Resource failed'),true);
 addEventListener('unhandledrejection',()=>errors.push('Rejected promise'));
 addEventListener('load',()=>{
   setTimeout(()=>{
     for(const selector of window.previewClicks){
       try {
         const el=document.querySelector(selector);
         if(!el || el.disabled) errors.push('Unavailable '+selector);
         else el.click();
       } catch {errors.push('Failed '+selector)}
     }
   },200);
   setTimeout(()=>parent.postMessage({report:JSON.stringify({
     width:innerWidth,overflow:document.documentElement.scrollWidth>innerWidth+1,
     errors:errors.slice(0,4),empty:!document.body.innerText.trim()&&!document.querySelector('canvas,svg,img,video')
   })},'*'),1100);
 });
})();
