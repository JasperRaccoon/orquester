// `url.parse` of made up endpoints: `node urls.mjs <seed> <file>`, then the tests with `WEB_PUSH_URLS=<file>`.
import url from "node:url"; import fs from "node:fs";
let s=Number(process.argv[2]); const r=(n)=>{s=(s*1103515245+12345)&0x7fffffff;return (s>>8)%n};
const bits=["https:","http:","HTTPS:","//","//","/","\\","a","B",".","c.d",":","80","@","?","#","%41","%"," ","\t","\n","ü","ß","漢","[","]","::1","xn--","xn--tda","-","_","javascript:","foo:","'","\"","<","|","{","`","^",";","\u00a0","\ufeff","\u3002","\u00ad","*",",","+","=","~","0x7f","1.2.3.4","İ","\u200d","é"];
const P=(f)=>{try{return f()}catch(e){return {error:[e.name,e.message,e.code??null]}}};
const out=[];
for(let i=0;i<40000;i++){let t=r(3)?["https://","https:","http://"][r(3)]:"";for(let n=1+r(8);n--;)t+=bits[r(bits.length)];
 const u=P(()=>url.parse(t));
 out.push([t,u.error?u:{hostname:u.hostname||null,port:u.port??null,path:u.path||null},u.error?u:{ok:`${u.protocol}//${u.host}`}]);}
fs.writeFileSync(process.argv[3],JSON.stringify(out));
