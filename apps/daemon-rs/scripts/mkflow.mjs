// Builds the port workflow script from plan/units.json and plan/status (done stages are not rerun).
import fs from 'fs';
const units=JSON.parse(fs.readFileSync('plan/units.json','utf8'));const st=f=>fs.existsSync('plan/status/'+f);
const parts=n=>fs.existsSync(`plan/status/${n}.parts.json`)?JSON.parse(fs.readFileSync(`plan/status/${n}.parts.json`,'utf8')):[];
const lines=t=>fs.readFileSync('../../'+t,'utf8').split('\n').length;
const groups=u=>{if(u.testLoc<=7000)return 0;let g=0,n=0,c=0;for(const t of u.tests){const l=lines(t);if(n+l>6000&&c){g++;n=0;c=0}n+=l;c++}return g+(c?1:0)};
const flags=(n,s,k)=>Array.from({length:k},(_,i)=>st(`${n}.${s}${i+1}`));
// A crate's body is done when it was stamped whole, or when every part and every test group was.
const done=u=>st(u.name+'.body')||(st(u.name+'.surface')&&flags(u.name,'part',Math.max(1,parts(u.name).length)).every(Boolean)&&flags(u.name,'tests',groups(u)).every(Boolean));
const data=units.map(u=>({n:u.name,l:u.loc,t:u.testLoc,d:u.deps,s:st(u.name+'.surface'),b:done(u),v:st(u.name+'.review'),bp:flags(u.name,'part',Math.max(1,parts(u.name).length)),tp:flags(u.name,'tests',groups(u)),p:fs.existsSync(`plan/status/${u.name}.parts.json`)?JSON.parse(fs.readFileSync(`plan/status/${u.name}.parts.json`,'utf8')):null}));
const tpl=fs.readFileSync('scripts/flow.template.js','utf8').replace('__UNITS__',()=>JSON.stringify(data)).replace('__TESTS__',()=>JSON.stringify(Object.fromEntries(units.filter(u=>u.testLoc>7000).map(u=>[u.name,u.tests.map(t=>[t,fs.readFileSync('../../'+t,'utf8').split('\n').length])]))));
const [,,heavy='11',rev='5',last='review']=process.argv;const out=tpl.replace('__HEAVY__',heavy).replace('__REVIEW__',rev).replace('__LAST__',last);new Function('agent','return async()=>{'+out.replace(/export const meta/,'const meta')+'}');fs.writeFileSync('/tmp/plan/flow.js',out);console.log('surface left',data.filter(d=>!d.s).length,'body left',data.filter(d=>!d.b).length,'review left',data.filter(d=>!d.v).length,'bytes',tpl.length);
