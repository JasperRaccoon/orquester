// One-shot generator of the port's crate layout: /tmp/plan/part.json -> plan/units.json, plan/PORTMAP.tsv, crate skeletons.
import fs from 'fs';import path from 'path';import {execSync} from 'child_process';
const part=JSON.parse(fs.readFileSync('/tmp/plan/part.json','utf8'));const OUT='apps/daemon-rs';
const by=new Map(part.map(p=>[p.id,p]));
part.sort((a,b)=>a.level-b.level||a.id-b.id);
const cnt={};const dom=p=>{const m={};for(const f of p.files){const g=f.startsWith('CONTRACTS')?'contracts':f.startsWith('packages/')?(f.split('/')[1]+(f.split('/').length>4?'-'+f.split('/')[3]:'')):(()=>{const q=f.replace('apps/daemon/src/','').split('/');if(q.length==1)return 'root';if(q[1]=='adapters'&&q[0]=='agent-host')return q.length>3?'adapter-'+q[2]:'adapters';return q.length==2?q[0]:q[0]+'-'+q[1]})();m[g]=(m[g]||0)+(f.startsWith('CONTRACTS')?300:fs.readFileSync(f,'utf8').split('\n').length)}return Object.entries(m).sort((a,b)=>b[1]-a[1])[0][0]};
for(const p of part){const d=dom(p);cnt[d]=(cnt[d]||0)+1;p.name=`orq-${d}-${cnt[d]}`}
const rs=f=>{if(f.startsWith('CONTRACTS'))return 'mcp/daemon_api_contract.rs';let r=f.replace('apps/daemon/src/','').replace('packages/api/src/','').replace('packages/config/src/','').replace('packages/registry/src/','').replace(/\.ts$/,'');const pk=f.startsWith('packages/')?f.split('/')[1]+'_pkg/':'';r=(pk+r).split('/').map(s=>s.replace(/^_/,'').replace(/[-.]/g,'_')).join('/');if(r.endsWith('/index'))r=r.slice(0,-6)+'/mod';if(r=='index')r='daemon_index';return r+'.rs'};
const owner=new Map();for(const p of part)for(const f of p.files)owner.set(f,p);
const trans=new Map();const tr=p=>{if(trans.has(p))return trans.get(p);const s=new Set([p]);for(const d of p.deps)for(const x of tr(by.get(d)))s.add(x);trans.set(p,s);return s};part.forEach(tr);
// tests
const tests=execSync("git ls-files 'apps/daemon/src/*.ts' 'packages/api/src/*.ts' 'packages/config/src/*.ts'").toString().trim().split('\n').filter(f=>/\.(test|check)\.ts$/.test(f)&&!f.includes('/evals/'));
const set=new Set(owner.keys());
const res=(f,s)=>{let b=s.startsWith('.')?path.normalize(path.join(path.dirname(f),s)):s=='@orquester/api/agent-chat'?'packages/api/src/agent-chat/index':s=='@orquester/api'?'packages/api/src/index':s.startsWith('@orquester/config/')?'packages/config/src/'+s.slice(18):s=='@orquester/config'?'packages/config/src/index':s=='@orquester/registry'?'packages/registry/src/index':null;if(!b)return null;for(const c of [b,b.replace(/\.js$/,'.ts'),b+'.ts',b+'/index.ts'])if(set.has(c))return c;return null};
for(const p of part)p.tests=[];const itests=[];const unported=[];
const tl=f=>fs.readFileSync(f,'utf8').split('\n').length;
for(const t of tests){const im=new Set();for(const m of fs.readFileSync(t,'utf8').matchAll(/(?:from\s+|import\()["']([^"'\n]+)["']/g)){const r=res(t,m[1]);if(r)im.add(owner.get(r))}
 const cand=part.filter(p=>[...im].every(x=>trans.get(p).has(x)));
 const self=owner.get(t.replace(/\.(test|check)\.ts$/,'.ts'))||owner.get(t.replace(/\.[^./]+\.(test|check)\.ts$/,'.ts'));
 if(im.size==0){(self?self.tests:unported).push(t);continue}
 const c=self&&cand.includes(self)?self:cand.sort((a,b)=>a.level-b.level)[0];if(c)c.tests.push(t);else itests.push(t)}
const w=(f,s)=>{fs.mkdirSync(path.dirname(f),{recursive:true});fs.writeFileSync(f,s)};
let map='# ts file\tcrate\trust module file\n';const units=[];
for(const p of part){for(const f of p.files)map+=`${f}\t${p.name}\tsrc/${rs(f)}\n`;
 units.push({name:p.name,level:p.level,loc:p.loc,testLoc:p.tests.reduce((s,t)=>s+tl(t),0),files:p.files,tests:p.tests,deps:p.deps.map(d=>by.get(d).name).sort()});
 const deps=p.deps.map(d=>by.get(d).name).sort();
 w(`${OUT}/crates/${p.name}/Cargo.toml`,`[package]\nname = "${p.name}"\nversion.workspace = true\nedition.workspace = true\n\n[dependencies]\nrt.workspace = true\nserde.workspace = true\nserde_json.workspace = true\n${deps.map(d=>`${d}.workspace = true\n`).join('')}\n[dev-dependencies]\n\n[lints]\nworkspace = true\n`);
 if(!fs.existsSync(`${OUT}/crates/${p.name}/src/lib.rs`)){const t={};for(const f of p.files){let n=t;const q=rs(f).replace(/\.rs$/,'').split('/');q.forEach((s,i)=>{if(s=='mod'&&i==q.length-1)return;n=n[s]??={}})}
  w(`${OUT}/crates/${p.name}/src/lib.rs`,`//! ${p.name}: port of ${p.files.length} TypeScript modules (see plan/PORTMAP.tsv).\n`)}
}
w(`${OUT}/plan/PORTMAP.tsv`,map);w(`${OUT}/plan/units.json`,JSON.stringify(units,null,1));
w(`${OUT}/plan/integration-tests.txt`,itests.join('\n')+'\n--- no resolvable import\n'+unported.join('\n')+'\n');
w(`${OUT}/plan/members.txt`,units.map(u=>u.name).join('\n'));
console.log('units',units.length,'tests assigned',units.reduce((s,u)=>s+u.tests.length,0),'loc',units.reduce((s,u)=>s+u.testLoc,0),'itests',itests.length,itests.reduce((s,t)=>s+tl(t),0),'none',unported.length);
console.log(units.filter(u=>u.testLoc>6000).map(u=>u.name+' '+u.loc+' '+u.testLoc).join('\n'));
