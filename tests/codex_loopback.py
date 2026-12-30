"""Offline acceptance with real Codex app-server, a loopback Responses server and grok_wire.
Build cargo build --example grok_wire first. Install websockets 15 for the WS fixture.
The fixture never executes model-supplied commands. Only the fixed patch below can edit a file.
"""
import argparse
import copy
import http.server
import json
import os
import pathlib
import queue
import subprocess
import tempfile
import threading
import time
import tomllib
import urllib.parse

DUMMY = "loopback-fixture"
PATCH = "*** Begin Patch\n*** Update File: fixture.txt\n@@\n-red\n+green\n*** End Patch"
TOKEN = "mint-580"
MODELS = ["grok-4.5", "grok-4.6", "grok-4.7", "grok-4.7-build-fast"]
ENV = {k:v for k,v in os.environ.items() if k.upper() in {
    "WINDIR","SYSTEMROOT","SYSTEMDRIVE","PATH","PATHEXT","PROGRAMFILES","PROGRAMDATA",
    "COMSPEC","OS","PROCESSOR_ARCHITECTURE","USERNAME","TEMP","TMP","PSMODULEPATH","NUMBER_OF_PROCESSORS"}}

def child(cmd, home, cwd=None):
    env = dict(ENV, CODEX_HOME=str(home), HOME=str(home), USERPROFILE=str(home),
               LOCALAPPDATA=str(home), APPDATA=str(home), NO_COLOR="1", NO_PROXY="localhost,127.0.0.1")
    return subprocess.Popen(cmd, cwd=cwd or home, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, encoding="utf8", errors="replace", creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))

def put(p,obj):
    p.stdin.write(json.dumps(obj)+"\n")
    p.stdin.flush()

def convert(p,obj):
    put(p,obj)
    return json.loads(p.stdout.readline())

def mock_events(i,name,arguments):
    typ="response."
    resp={"id":f"resp_{i}", "status":"in_progress","output":[]}
    yield {"type":typ+"created","response":copy.deepcopy(resp)}
    if name:
        reasoning={"type":"reasoning","id":f"reason_{i}","summary":[],"status":"in_progress"}
        yield {"type":typ+"output_item.added","output_index":0,"item":reasoning.copy()}
        part={"output_index":0,"summary_index":0,"item_id":reasoning["id"]}
        summary={"type":"summary_text","text":"Fixture"}
        yield {**part,"type":typ+"reasoning_summary_part.added","part":{"type":"summary_text","text":""}}
        yield {**part,"type":typ+"reasoning_summary_text.delta","delta":"Fixture"}
        yield {**part,"type":typ+"reasoning_summary_text.done","text":"Fixture"}
        yield {**part,"type":typ+"reasoning_summary_part.done","part":summary}
        reasoning.update(summary=[summary],status="completed",encrypted_content="opaque")
        yield {"type":typ+"output_item.done","output_index":0,"item":reasoning}
    if name:
        args=json.dumps(arguments,ensure_ascii=False)
        item={"type":"function_call","id":f"fc_{i}","name":name,"call_id":f"call_{i}","arguments":"","status":"in_progress"}
        yield {"type":typ+"output_item.added","output_index":1,"item":item.copy()}
        for part in [args[:9],args[9:17],args[17:]]:
            if part:
                yield {"type":typ+"function_call_arguments.delta","output_index":1,"item_id":item["id"],"delta":part}
        yield {"type":typ+"function_call_arguments.done","output_index":1,"item_id":item["id"],"arguments":args}
        item.update(arguments=args,status="completed")
    else:
        item={"type":"message","role":"assistant","id":"msg_final","status":"completed",
              "content":[{"type":"output_text","text":"verified "+TOKEN}]}
    yield {"type":typ+"output_item.done","output_index":1 if name else 0,"item":item}
    resp.update(status="completed",output=[reasoning,item] if name else [item],usage={"input_tokens":1,"output_tokens":1,"total_tokens":2})
    yield {"type":typ+"completed","response":resp}

def exercise(opts,rows,model,route,ws):
    from websockets.sync.server import serve
    work=pathlib.Path(tempfile.mkdtemp(prefix="codex-compat-")).resolve()
    home=pathlib.Path(tempfile.mkdtemp(prefix="codex-fixture-home-")).resolve()
    file=work/"fixture.txt"
    file.write_text("red\n",encoding="utf8")
    adapter=child([opts.wire],work)
    hits,requests,errors,calls=[],[],[],[]
    replayed=set()
    grok=model in MODELS
    def simulate(raw):
        if raw.get("generate") is False:
            return [{"type":"response.created","response":{"id":"warmup"}},
                    {"type":"response.completed","response":{"id":"warmup","output":[]}}]
        i=len(requests)
        if grok and ws and opts.replay_history and i in (2,4) and i not in replayed:
            assert raw.get("previous_response_id") and file.read_text().strip()=="green"
            replayed.add(i)
            return [{"type":"error","status":400,"error":{"type":"invalid_request_error",
                "code":"previous_response_not_found","message":"Previous response was not found. Retrying the full request."}}]
        defs=raw.get("tools") or [t for item in raw["input"] if item.get("type")=="additional_tools" for t in item["tools"]]
        requests.append({"wire":"ws" if ws else "sse","types":[t["type"] for t in defs],
                         "parallel":raw.get("parallel_tool_calls"),"effort":raw.get("reasoning",{}).get("effort"),
                         "history":[v.get("type") for v in raw["input"]],"continuation":"previous_response_id" in raw})
        assert raw["model"]==model and defs
        if grok: assert any(t.get("name")=="apply_patch" for t in defs)
        body=convert(adapter,{"request":raw}) if grok else raw
        requests[-1].update(include=raw.get("include"),upstream_include=body.get("include"),
                            fields=sorted(raw))
        if opts.output_token_replay:
            assert "output.encrypted_content" in raw.get("include",[]), "fixture did not exercise output token replay"
            assert "reasoning.encrypted_content" in raw["include"]
        names=[t.get("name","") for t in body.get("tools",[])]
        if grok:
            reasoning=[v for v in raw["input"] if v.get("type")=="reasoning"]
            if i in replayed:
                assert not raw.get("previous_response_id") and reasoning
                assert sum(v.get("type")=="custom_tool_call_output" for v in raw["input"])==1
                assert any("content" in v and v["content"] is None for v in reasoning)
            requests[-1]["replayed"]=i in replayed
            requests[-1]["null_reasoning"]=sum("content" in v and v["content"] is None for v in reasoning)
            for original,converted in zip(raw["input"],body["input"],strict=True):
                if original.get("type")=="reasoning":
                    expected=copy.deepcopy(original)
                    if "content" in expected and expected["content"] is None:
                        expected["content"]=[]
                    assert converted==expected, 'invalid "reasoning" item: content: invalid type: null, expected a sequence'
            assert "output.encrypted_content" not in body.get("include",[]), 'Argument not supported: "output.encrypted_content" in "include" field'
            assert body.get("include",[]) == [v for v in raw.get("include",[]) if v!="output.encrypted_content"]
            assert all(t["type"] not in ("custom","namespace","tool_search") for t in body["tools"])
            assert all(v["type"] not in ("custom_tool_call","custom_tool_call_output","tool_search_output","tool_search_call")
                       and "namespace" not in v for v in body["input"])
            if i:
                outputs=[r for r in body["input"] if r["type"]=="function_call_output"]
                assert outputs and outputs[-1]["call_id"]==f"call_{i-1}", "unpaired tool result"
            if i==0: name,args="test_ping",{}
            elif i==1: name,args=next(n for n in names if n.startswith("cpr_custom_apply_patch_")),{"input":PATCH}
            elif i==2:
                assert file.read_text(encoding="utf8")=="green\n", "file did not change " + str(outputs[-1]["output"])[:450]
                name,args="cpr_tool_search",{"query":"mint lookup"}
            elif i==3:
                name,args=next(n for n in names if n.startswith("cpr_mint__lookup_")),{}
                assert any(n.startswith("cpr_rose__lookup_") for n in names)
            else:
                assert i==4 and TOKEN in json.dumps(outputs[-1]), "unexpected tool response"
                name,args=None,None
            assert not name or name in names, "missing function"
        else:
            name,args=None,None
        result=[]
        for sequence,e in enumerate(mock_events(i,name,args)):
            e["sequence_number"]=sequence
            if not grok: result.append(e)
            elif ws:
                event=convert(adapter,{"event":e})
                if event: result.append(event)
            else:
                event=convert(adapter,{"sse":"event: "+e["type"]+"\ndata: "+json.dumps(e)+"\n\n"})
                if event: result.append(json.loads(event.split("data: ",1)[1]))
        for event in result:
            if "summary_index" in event:assert event.get("content_index")==event["summary_index"]
        return result

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def respond(self,status,ctype,data):
            self.send_response(status)
            self.send_header("Content-Type",ctype)
            self.send_header("Content-Length",str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        def do_GET(self):
            if not self.path.startswith("/v1/models?"):
                return self.respond(404,"application/json",b"{}")
            params=urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query)
            hits.append(params)
            selected=params.get("carpool_models",[None])[0]
            assert selected==(model if route=="import" else None)
            catalog=[r for r in rows if not selected or r["slug"] in selected.split(",")]
            self.respond(200,"application/json",json.dumps({"models":catalog}).encode())
        def do_POST(self):
            if ws or not self.path.endswith("/responses"):
                return self.respond(404,"application/json",b"{}")
            try:
                raw=json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                events=simulate(raw)
                stream="".join("event: "+e["type"]+"\ndata: "+json.dumps(e)+"\n\n" for e in events)+"data: [DONE]\n\n"
                self.respond(200,"text/event-stream",stream.encode())
            except Exception as exc:
                errors.append(exc)
                self.respond(400,"application/json",b"{}")

    def socket(conn):
        try:
            for frame in conn:
                for event in simulate(json.loads(frame)):conn.send(json.dumps(event))
        except Exception as exc:
            if type(exc).__name__!="ConnectionClosedError":errors.append(exc)

    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Handler)
    threading.Thread(target=server.serve_forever,kwargs={"poll_interval":.02},daemon=True).start()
    listener=serve(socket,"127.0.0.1",0) if ws else None
    if listener:threading.Thread(target=listener.serve_forever,daemon=True).start()
    base="http://127.0.0.1:"+str(listener.socket.getsockname()[1] if ws else server.server_port)+"/v1"
    catalog="http://127.0.0.1:"+str(server.server_port)+"/v1/models"+("?carpool_models="+model if route=="import" else "")
    effort="high" if model=="grok-4.5" else "xhigh"
    if opts.rendered and route=="import" and grok:
        # Read only the catalog selection and reasoning level. Never run
        # embedded credentials, hooks or commands from a third-party file.
        card=tomllib.loads(json.loads(pathlib.Path(opts.rendered).read_bytes())[model])
        table=card["model_providers"][card["model_provider"]]
        assert table["base_url"]=="https://main.example/v1"
        assert card["model"]==model and card["model_reasoning_effort"]==effort
        assert table["supports_websockets"] and table["wire_api"]=="responses"
        selection=urllib.parse.urlsplit(table["model_catalog_url"])
        assert selection.netloc=="main.example" and selection.path=="/v1/models" and selection.query=="carpool_models="+model
        catalog=catalog.split("?")[0]+"?"+selection.query
        effort=card["model_reasoning_effort"]
    provider_name="OpenAI" if opts.output_token_replay else "Fixture"
    conf=f'''cli_auth_credentials_store="file"
analytics.enabled=false
check_for_update_on_startup=false
feedback.enabled=false
features.output_token_replay={str(opts.output_token_replay).lower()}
model_provider="custom"
model="{model}"
model_reasoning_effort="{effort}"
[model_providers.custom]
name="{provider_name}"
base_url="{base}"
model_catalog_url="{catalog}"
wire_api="responses"
supports_websockets={str(ws).lower()}
requires_openai_auth=false
experimental_bearer_token="{DUMMY}"
request_max_retries=0
stream_max_retries=0
capabilities.remote_compaction="v2"
'''
    if opts.replay_history:
        conf=conf.replace("request_max_retries=0\nstream_max_retries=0\n","")
    (home/"config.toml").write_text(conf,encoding="utf8")
    p=child([opts.codex,"app-server","--listen","stdio://"],home,work)
    replies=queue.Queue()
    threading.Thread(target=lambda:[replies.put(json.loads(line)) for line in p.stdout],daemon=True).start()
    threading.Thread(target=lambda:list(p.stderr),daemon=True).start()
    def rpc(method,num,params):
        if method: put(p,dict(method=method,params=params,**({"id":num} if num else {})))
        if method and not num:return
        end=time.time()+18
        while time.time()<end:
            if errors:raise errors[0]
            try: r=replies.get(timeout=.2)
            except queue.Empty: continue
            if num and r.get("id")==num:
                assert "result" in r,str(r.get("error"))[:200]
                return r["result"]
            if r.get("method")=="item/fileChange/requestApproval":
                assert file.read_text().strip()=="red" and len(requests)==2
                put(p,{"id":r["id"],"result":{"decision":"accept"}})
            if r.get("method")=="item/tool/call":
                params=r["params"]
                calls.append([params.get("namespace"),params["tool"],params["callId"]])
                assert calls[-1] in [[None,"test_ping","call_0"],["mint","lookup","call_3"]],calls
                put(p,{"id":r["id"],"result":{"success":True,"contentItems":[{"type":"inputText","text":TOKEN if len(calls)==2 else "pong"}]}})
            if r.get("method")=="turn/completed":
                assert r["params"]["turn"]["status"]=="completed",str(r["params"]["turn"].get("error"))[:200]
                return
        raise RuntimeError("timeout")
    try:
        rpc("initialize",1,{"clientInfo":{"name":"Codex Desktop","version":"0.180.0"},"capabilities":{"experimentalApi":True}})
        rpc("initialized",None,{})
        dynamic=[{"name":"lookup" if ns else "test_ping","description":"Synthetic fixture "+(ns or "ping"),
                  "inputSchema":{"type":"object","properties":{}},"deferLoading":ns=="mint",
                  **({"namespace":ns} if ns else {})} for ns in [None,"rose","mint"]]
        thread=rpc("thread/start",2,{"model":model,"modelProvider":"custom","cwd":str(work),"sandbox":"workspace-write",
                                    "approvalPolicy":"on-request","ephemeral":True,"dynamicTools":dynamic})
        rpc("turn/start",3,{"threadId":thread["thread"]["id"],"input":[{"type":"text","text":"Local synthetic fixture"}],
                            "sandboxPolicy":{"type":"workspaceWrite","writableRoots":[str(work)],"networkAccess":False}})
        rpc(None,None,None)
        assert hits and len(requests)==(5 if grok else 1) and len(calls)==(2 if grok else 0)
        if grok and ws and opts.replay_history:assert replayed=={2,4}
        assert all(v["effort"]==effort for v in requests)
        return dict(model=model,route=route,transport="ws" if ws else "sse",requests=requests,calls=calls,patch=file.read_text().strip())
    except Exception:
        print("failed",model,route,ws,requests,calls,[str(e)[:100] for e in errors])
        raise
    finally:
        for proc in [p,adapter]:
            if proc.poll() is None:proc.terminate()
            proc.wait(timeout=4)
        server.shutdown()
        server.server_close()
        if listener:listener.shutdown()

def main():
    parser=argparse.ArgumentParser()
    for name in ["wire","codex","catalog","output"]:parser.add_argument("--"+name,required=True)
    parser.add_argument("--model",default=None)
    parser.add_argument("--rendered",default=None)
    parser.add_argument("--replay-history",action="store_true",
                        help="Exercise Codex full replay after a lost WebSocket continuation using default retry settings")
    parser.add_argument("--output-token-replay",action="store_true",
                        help="Use an OpenAI-named loopback provider with Codex output token replay enabled")
    opts=parser.parse_args()
    opts.wire=str(pathlib.Path(opts.wire).resolve(strict=True))
    rows=json.loads(pathlib.Path(opts.catalog).read_bytes())["models"]
    results=[]
    for model in ([opts.model] if opts.model else MODELS+["gpt-6.3-astra"]):
        for route in ["remote","import"]:
            for ws in [False,True]:
                results.append(exercise(opts,rows,model,route,ws))
                print("pass",model,route,results[-1]["transport"],flush=True)
    pathlib.Path(opts.output).write_text(json.dumps(results,indent=2),encoding="utf8")

if __name__=="__main__": main()
