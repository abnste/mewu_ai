// SPDX-License-Identifier: MPL-2.0
import {workbuddyProcess} from './workbuddy.mjs';
export function providerFailure(code,message){
  const error=Error(message);error.providerCode=code;error.publicMessage=message;return error;
}
/** Protocol implementation belongs to this independently packaged module. */
export async function openPeer(ctx, config, jsonrpc = true){
  config=workbuddyProcess(config);
  let process;
  try{process=await ctx.processes.open({executable:config.executable,args:config.args,...(config.cwd?{cwd:config.cwd}:{}),...(config.env?{env:config.env}:{})});}
  catch{throw providerFailure('CONNECTION_FAILED','无法启动外部程序，请检查程序路径、工作目录和启动参数');}
  let sequence=0,closed=false;
  const envelope=value=>jsonrpc?{jsonrpc:'2.0',...value}:value;
  const peer={
    cwd:process.cwd,
    notification:async()=>{},
    async send(message,bindings){if(closed)throw Error('连接已关闭');await ctx.processes.write(process.id,envelope(message),bindings?.length?bindings:undefined);},
    async poll(){
      if(closed)throw Error('连接已关闭');
      let message;
      try{message=await ctx.processes.read(process.id,250);}
      catch{throw providerFailure('CONNECTION_FAILED','外部程序在返回有效协议响应前退出，请检查 CLI 版本和启动参数');}
      if(!message)return null;
      if(typeof message.method==='string'){
        if(message.id!==undefined){
          if(message.method==='session/request_permission'){
            const option=message.params?.options?.find(item=>item.kind==='reject_once');
            await peer.send({id:message.id,result:{outcome:option?{outcome:'selected',optionId:option.optionId}:{outcome:'cancelled'}}});
          }else if(message.method.endsWith('/requestApproval')){
            await peer.send({id:message.id,result:{decision:'decline'}});
          }else await peer.send({id:message.id,error:{code:-32601,message:'Client capability not available'}});
        }else await peer.notification(message.method,message.params??{});
        return null;
      }
      return message;
    },
    async request(method,params,bindings,timeout=method==='initialize'&&config.transport==='workbuddy-http'?65000:25000){
      const id=++sequence;await peer.send({id,method,params},bindings);
      const until=Date.now()+timeout;
      while(Date.now()<until){
        const message=await peer.poll();
        if(!message||message.id!==id)continue;
        if(message.error){
          // Classify locally; upstream bodies can include credentials or paths.
          const detail=String(message.error.message??'');
          const auth=(jsonrpc&&message.error.code===-32000)||/authenticat|unauthori[sz]ed|not logged|login required/i.test(detail);
          const quota=/rate.?limit|quota|insufficient|429/i.test(detail);
          if(message.error.code===-32603&&detail==='WorkBuddy desktop request failed')
            throw providerFailure('CONNECTION_FAILED','无法连接桌面 Agent，请检查客户端是否正在运行');
          if((method==='session/load'||method==='thread/resume')&&!quota
              &&!/(unauthori[sz]ed|login|authentication|permission|denied|forbidden)/i.test(detail)
              &&/(?:unknown|missing|expired|invalidated) (?:thread|session)\b|(?:thread|session)\b.{0,80}\b(?:expired|not found|does not exist|no longer exists)\b|no rollout found for thread/i.test(detail))
            throw providerFailure('SESSION_MISSING','外部会话已失效');
          if(quota)throw providerFailure('QUOTA_EXCEEDED','外部 Agent 的请求额度不足或已限流，请检查官方客户端账户');
          const publicMessage=auth
            ?'请先在该 Agent 的官方客户端或 CLI 中登录'
            :'外部 Agent 拒绝了请求，请检查所选模型的权限及官方客户端的服务状态';
          throw providerFailure(auth?'AUTH_REQUIRED':'REQUEST_FAILED',publicMessage);
        }
        if(!Object.hasOwn(message,'result'))throw Error(`${method}: 响应不完整`);
        return message.result;
      }
      throw providerFailure('CONNECTION_FAILED','外部 Agent 响应超时');
    },
    async wait(done,timeout=250000){
      const until=Date.now()+timeout;
      while(!done()){if(Date.now()>=until)throw providerFailure('CONNECTION_FAILED','Agent 本轮响应超时');await peer.poll();}
    },
    async close(){if(closed)return;closed=true;await ctx.processes.close(process.id);}
  };
  return peer;
}
