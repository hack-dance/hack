/** Synthetic daemon/kernel only. The real source CLI owns every admission,
 * journal, private descriptor, process and generation transition. No guest runs. */
export function nativeComposeStorageDockerFixtureScript(root: string): string {
  return `
const storageRoot=${JSON.stringify(root)};
const storageArgs=process.argv.slice(2);
const storageVolumes=storageRoot+"/volumes",storageCarriers=storageRoot+"/carriers";
const readRows=async path=>await Bun.file(path).exists()?await Bun.file(path).json():[];
const writeRows=async(path,rows)=>await Bun.write(path,JSON.stringify(rows));
const argument=key=>storageArgs[storageArgs.indexOf(key)+1];
const emit=value=>console.log(JSON.stringify(value));
const engineId="fixture-engine";
const otherContainer="e".repeat(64);
const engineChurn=async()=>await Bun.file(storageRoot+"/fault-engine-churn").exists()?(await Bun.file(storageRoot+"/fault-engine-churn").text()).trim()||"listed":null;
const imageId="sha256:1846adf22496bd711036aae8be147e57bdebbaea2e5264e3e0b5af1db187d9a4";
const imageReference="oven/bun@"+imageId;
const labels=()=>Object.fromEntries(storageArgs.flatMap((value,index)=>value==="--label"?[storageArgs[index+1].split(/=(.*)/s).slice(0,2)]:[]));
const volumeMount=volume=>({Type:"volume",Name:volume.name,Source:"/var/lib/docker/volumes/"+volume.name+"/_data",Destination:"/storage/"+volume.storage,Driver:"local",RW:true,Propagation:""});
const workload=async()=>{
 if(!await Bun.file(storageRoot+"/engine").exists())return null;
 const doc=await Bun.file(storageRoot+"/engine").json(),tag=doc.services.web.labels;
 return {id:"c".repeat(64),createdAt:"2026-10-08T12:00:00Z",project:doc.name,instance:doc.name,owner:tag["io.hack.native-config.owner"],version:"1",generation:tag["io.hack.native-config.generation"],carrier:null,carrierOwner:null,carrierGeneration:null,running:true,mounts:(await readRows(storageVolumes)).map(volumeMount)};
};
if(storageArgs[0]==="info"){
 emit(argument("--format").includes(".OSType")?{id:engineId,os:"linux",arch:await Bun.file(storageRoot+"/helper-wrong-platform").exists()?"amd64":"arm64"}:engineId);process.exit(0);
}
if(storageArgs[0]==="image"&&storageArgs[1]==="inspect"){
 if(storageArgs.at(-1)!==imageReference)process.exit(98);
 if(await Bun.file(storageRoot+"/helper-unavailable").exists())process.exit(1);
 emit({id:imageId,os:"linux",arch:"arm64",volumes:null});process.exit(0);
}
if(storageArgs[0]==="volume"&&storageArgs[1]==="create"){
 const name=storageArgs.at(-1),tag=labels(),rows=await readRows(storageVolumes);
 if(!rows.some(row=>row.name===name)){
  rows.push({id:name,name,project:tag["com.docker.compose.project"],version:tag["io.hack.native-config.version"],instance:tag["io.hack.native-config.instance"],owner:tag["io.hack.native-config.owner"],storage:tag["io.hack.native-config.storage"],provision:tag["io.hack.native-config.storage-provision"],createdAt:new Date().toISOString(),attributes:{},root:{device:"1",inode:"42",uid:0,gid:0}});
  await writeRows(storageVolumes,rows);
 }
 console.log(name);process.exit(0);
}
// Fault (HACK-3019): the engine cannot list volumes while \`fault-volume-ls-broken\` exists.
if(storageArgs[0]==="volume"&&storageArgs[1]==="ls"&&await Bun.file(storageRoot+"/fault-volume-ls-broken").exists())process.exit(1);
if(storageArgs[0]==="volume"&&storageArgs[1]==="ls"&&argument("--format")==="{{json .Name}}"){
 for(const row of await readRows(storageVolumes))emit(row.name);
 // The verify carrier's closing observation lists twice; then the target changes.
 if(await Bun.file(storageRoot+"/fault-close-armed").exists()){
  const listed=Number(await Bun.file(storageRoot+"/fault-close-armed").text()||0)+1;
  if(listed<2)await Bun.write(storageRoot+"/fault-close-armed",String(listed));
  else{
   const rows=await readRows(storageVolumes);rows[0].createdAt="2026-01-01T00:00:00Z";await writeRows(storageVolumes,rows);
   await (await import("node:fs/promises")).rename(storageRoot+"/fault-close-armed",storageRoot+"/fault-target-changed");
  }
 }
 process.exit(0);
}
if(storageArgs[0]==="volume"&&storageArgs[1]==="inspect"&&argument("--format").includes(".Mountpoint")){
 const rows=await readRows(storageVolumes);
 for(const name of storageArgs.slice(storageArgs.indexOf("--format")+2)){
  const row=rows.find(value=>value.name===name);if(!row)process.exit(1);
  emit({name:row.name,createdAt:row.createdAt,driver:"local",options:null,mountpoint:"/var/lib/docker/volumes/"+row.name+"/_data",project:row.project,instance:row.instance,owner:row.owner,version:row.version,storage:row.storage,provision:row.provision??null});
 }process.exit(0);
}
if(storageArgs[0]==="volume"&&storageArgs[1]==="inspect"){
 const rows=await readRows(storageVolumes);
 for(const name of storageArgs.slice(storageArgs.indexOf("--format")+2)){
  const row=rows.find(value=>value.name===name);if(!row)process.exit(1);
  emit({id:row.name,name:row.name,project:row.project,version:row.version,instance:row.instance,owner:row.owner,storage:row.storage,createdAt:row.createdAt});
 }process.exit(0);
}
if(storageArgs[0]==="create"){
 if(storageArgs[storageArgs.indexOf("--entrypoint")+2]!==imageReference)process.exit(98);
 const mounts=storageArgs.flatMap((value,index)=>value==="--mount"?[storageArgs[index+1]]:[]).map(text=>Object.fromEntries(text.split(",").map(value=>value.includes("=")?value.split(/=(.*)/s).slice(0,2):[value,true])));
 const program=mounts.find(row=>row.type==="bind"),volume=mounts.find(row=>row.type==="volume");
 const rows=await readRows(storageCarriers),sequence=Number(await Bun.file(storageRoot+"/carrier-sequence").exists()?await Bun.file(storageRoot+"/carrier-sequence").text():0)+1;
 await Bun.write(storageRoot+"/carrier-sequence",String(sequence));
 const id="e"+sequence.toString(16).padStart(63,"0"),readonly=volume.readonly===true;
 const host={Privileged:false,ReadonlyRootfs:true,NetworkMode:"none",Memory:268435456,NanoCpus:1000000000,PidsLimit:32,CapDrop:["ALL"],CapAdd:null,SecurityOpt:["no-new-privileges:true"],LogConfig:{Type:"none",Config:{}},RestartPolicy:{Name:"no"},Binds:null,Devices:null,DeviceRequests:null,PortBindings:{},OomKillDisable:false,Mounts:[{Type:"bind",Source:program.src,Target:program.dst,ReadOnly:true,BindOptions:{NonRecursive:true,Propagation:"rprivate"}},{Type:"volume",Source:volume.src,Target:volume.dst,ReadOnly:readonly,VolumeOptions:{NoCopy:true}}]};
 rows.push({id,createdAt:new Date().toISOString(),image:imageId,configImage:storageArgs[storageArgs.indexOf("--entrypoint")+2],user:argument("--user"),entrypoint:["/usr/local/bin/bun"],cmd:["--no-env-file","/hack-storage-witness-helper.mjs"],openStdin:true,tty:false,labels:labels(),host,mounts:[{Type:"bind",Source:program.src,Destination:program.dst,RW:false,Propagation:"rprivate"},{Type:"volume",Name:volume.src,Source:"/var/lib/docker/volumes/"+volume.src+"/_data",Destination:volume.dst,Driver:"local",RW:!readonly,Propagation:""}],state:{Status:"created",Running:false,Pid:0,ExitCode:0,Paused:false,Restarting:false,OOMKilled:false,Dead:false,Error:""},execIds:null});
 await writeRows(storageCarriers,rows);console.log(id);process.exit(0);
}
if(storageArgs[0]==="start"){
 const rows=await readRows(storageCarriers),row=rows.find(value=>value.id===storageArgs.at(-1));if(!row)process.exit(99);
 const request=JSON.parse(await Bun.stdin.text()),volumes=await readRows(storageVolumes),volume=volumes.find(value=>value.name===row.mounts[1].Name);
 const root=volume?.root??{device:"1",inode:"42",uid:0,gid:0};let outcome="refused";
 if(volume&&request.operation==="root")outcome="root";
 else if(volume&&JSON.stringify(request.root)===JSON.stringify(root)&&row.user===root.uid+":"+root.gid){
  if(request.operation==="seed"&&row.mounts[1].RW&&!Object.hasOwn(volume.attributes??{},request.name)){
   volume.attributes={...volume.attributes,[request.name]:request.valueHex};await writeRows(storageVolumes,volumes);outcome="seeded";
  }else if(request.operation==="verify"&&volume.attributes?.[request.name]===request.valueHex)outcome="verified";
 }
 await appendFile(storageRoot+"/storage-operations",request.operation+"\\n");
 await appendFile(storageRoot+"/storage-events",request.operation+"\\n");
 const exitCode=outcome==="refused"?1:0;row.state={...row.state,Status:"exited",ExitCode:exitCode};await writeRows(storageCarriers,rows);
 emit({kind:"directory-xattr",version:1,outcome,...(outcome!=="refused"?{root}:{}),...(outcome==="verified"?{valueHex:request.valueHex}:{})});process.exit(exitCode);
}
if(storageArgs[0]==="rm"){
 const rows=await readRows(storageCarriers),id=storageArgs.at(-1);if(!rows.some(row=>row.id===id))process.exit(99);
 const removed=rows.find(row=>row.id===id);
 if(await Bun.file(storageRoot+"/fault-removed-verify").exists()&&removed.host.Mounts[1].ReadOnly){
  const program=removed.host.Mounts[0].Source,owner=program.slice(0,program.indexOf("/storage-carriers/"));
  const hash=(await import("node:crypto")).createHash("sha256").update(removed.host.Mounts[1].Source).digest("hex");
  const journal=await Bun.file(owner+"/storage-witnesses/"+hash+"/carrier.json").json();
  if(journal.intent?.operation==="verify"&&journal.intent.scope.pendingToken!==null){
   await (await import("node:fs/promises")).rename(storageRoot+"/fault-removed-verify",storageRoot+"/fault-consumed");
   await Bun.write(storageRoot+"/fault-post-remove",id);
  }
 }
 if(await Bun.file(storageRoot+"/fault-after-verify-close").exists()&&removed.host.Mounts[1].ReadOnly){
  const program=removed.host.Mounts[0].Source,owner=program.slice(0,program.indexOf("/storage-carriers/"));
  const hash=(await import("node:crypto")).createHash("sha256").update(removed.host.Mounts[1].Source).digest("hex");
  const journal=await Bun.file(owner+"/storage-witnesses/"+hash+"/carrier.json").json();
  if(journal.intent?.operation==="verify")await (await import("node:fs/promises")).rename(storageRoot+"/fault-after-verify-close",storageRoot+"/fault-close-armed");
 }
 await writeRows(storageCarriers,rows.filter(row=>row.id!==id));console.log(id);process.exit(0);
}
// \`down --remove-data\` (HACK-3019): Docker refuses a volume a container uses.
// Fault: \`fault-volume-rm-after\` holds how many removals succeed before one fails.
if(storageArgs[0]==="volume"&&storageArgs[1]==="rm"){
 const name=storageArgs.at(-1),rows=await readRows(storageVolumes);
 if(storageArgs.length!==3||!rows.some(row=>row.name===name))process.exit(1);
 const main=await workload(),carriers=await readRows(storageCarriers);
 if(main||carriers.some(row=>row.mounts.some(mount=>mount.Name===name)))process.exit(1);
 const limit=storageRoot+"/fault-volume-rm-after";
 if(await Bun.file(limit).exists()){
  const left=Number(await Bun.file(limit).text());
  if(left<=0)process.exit(1);
  await Bun.write(limit,String(left-1));
 }
 await writeRows(storageVolumes,rows.filter(row=>row.name!==name));
 // Fault: the volume is removed but the response is lost (\`fault-volume-rm-lost\`).
 if(await Bun.file(storageRoot+"/fault-volume-rm-lost").exists())process.exit(1);
 // Fault: removed, response lost, and the engine then cannot list volumes.
 if(await Bun.file(storageRoot+"/fault-volume-rm-unread").exists()){await Bun.write(storageRoot+"/fault-volume-ls-broken","");process.exit(1);}
 console.log(name);process.exit(0);
}
if(storageArgs[0]==="container"&&storageArgs[1]==="ls"&&argument("--filter")?.startsWith("volume=")){
 const name=argument("--filter").slice("volume=".length);
 for(const row of await readRows(storageCarriers))if(row.mounts.some(mount=>mount.Name===name))emit(row.id);
 const main=await workload();if(main&&main.mounts.some(mount=>mount.Name===name))emit(main.id);
 // Fault: a container of another project still references every volume.
 if(await Bun.file(storageRoot+"/fault-volume-holder").exists())emit(otherContainer);
 process.exit(0);
}
if(storageArgs[0]==="container"&&storageArgs[1]==="ls"&&argument("--format")==="{{json .ID}}"){
 if(await Bun.file(storageRoot+"/fault-post-remove").exists()){
  await (await import("node:fs/promises")).rename(storageRoot+"/fault-post-remove",storageRoot+"/fault-removed-evidence");process.exit(97);
 }
 const rows=await readRows(storageCarriers),filter=argument("--filter");
 for(const row of rows)if(!storageArgs.includes("--filter")||filter==="label=io.hack.storage-witness.carrier="+row.labels["io.hack.storage-witness.carrier"])emit(row.id);
 const row=await workload();if(row&&!storageArgs.includes("--filter"))emit(row.id);
 // Fault: another project's container comes and goes on the same engine. It is in one
 // complete list of every five ("every": one of every two, so no holder read is quiet).
 const churn=await engineChurn();
 if(churn&&!storageArgs.includes("--filter")){
  const seen=storageRoot+"/engine-churn-lists",count=Number(await Bun.file(seen).exists()?await Bun.file(seen).text():0)+1;await Bun.write(seen,String(count));
  if(churn==="every"?count%2===0:count%5===2)emit(otherContainer);
 }
 process.exit(0);
}
if(storageArgs[0]==="container"&&storageArgs[1]==="inspect"){
 const format=argument("--format"),selected=storageArgs.slice(storageArgs.indexOf("--format")+2),carriers=await readRows(storageCarriers);
 if(format.includes(".HostConfig")){
  // Fault: the Nth helper policy inspection observes a replaced carrier (a new creation time).
  const replaced=storageRoot+"/fault-carrier-replaced",seen=storageRoot+"/carrier-policy-inspects";
  // Fault: the Nth helper policy inspection observes a changed state (another finish time) under
  // the same creation time and policy.
  const restated=storageRoot+"/fault-carrier-state-changed",restatedSeen=storageRoot+"/carrier-state-inspects";
  for(const id of selected){const row=carriers.find(value=>value.id===id);if(!row)process.exit(1);
   if(await Bun.file(replaced).exists()){
    const count=Number(await Bun.file(seen).exists()?await Bun.file(seen).text():0)+1;await Bun.write(seen,String(count));
    if(count===Number(await Bun.file(replaced).text())){emit({...row,createdAt:"2026-01-01T00:00:00.000Z"});continue;}
   }
   if(await Bun.file(restated).exists()){
    const count=Number(await Bun.file(restatedSeen).exists()?await Bun.file(restatedSeen).text():0)+1;await Bun.write(restatedSeen,String(count));
    if(count===Number(await Bun.file(restated).text())){emit({...row,state:{...row.state,FinishedAt:"2026-01-01T00:00:00.000Z"}});continue;}
   }
   emit(row);}process.exit(0);
 }
 if(format.includes(".Mounts")){
  const main=await workload();for(const id of selected){
   const row=carriers.find(value=>value.id===id);
   if(row)emit({id:row.id,createdAt:row.createdAt,mounts:row.mounts,running:false,project:null,instance:null,owner:null,version:null,generation:null,carrier:row.labels["io.hack.storage-witness.carrier"],carrierOwner:row.labels["io.hack.storage-witness.owner"],carrierGeneration:row.labels["io.hack.storage-witness.generation"]});
   else if(main&&main.id===id)emit(main);
   // "removed": the other container is already gone, so the whole inspect fails as Docker's does.
   else if(id===otherContainer&&await engineChurn()&&await engineChurn()!=="removed")emit({id,createdAt:"2026-10-08T12:00:00Z",mounts:[],running:true,project:"other",instance:null,owner:null,version:null,generation:null,carrier:null,carrierOwner:null,carrierGeneration:null});
   else process.exit(1);
  }process.exit(0);
 }
}
`;
}
