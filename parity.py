"""Replay the native HTTP adapter and installed guest against isolated transport."""
import argparse
import hashlib
import json
from pathlib import Path
import sys

ORIGIN = "https://api.airtable.com"
TOKEN = "fixture-airtable-sentinel"
NATIVE = "integration.airtable"
ITEM = {"table": "Open Deals", "filter": "{Name} = 'Café & Co'", "offset": "itr+1/=",
        "data": {"records": [{"fields": {"Name": name}} for name in ["Alice", "Bob"]]}}
LIST = dict(base="appFixture", table="{{ $json.table }}", query=[
    dict(name="filterByFormula", value="{{ $json.filter }}"),
    dict(name="fields[]", value="Name"), dict(name="fields[]", value="Deal size"),
    dict(name="offset", value="{{ $json.offset }}")])
CREATE = dict(operation="create", base="appFixture", table="Open Deals", body="{{ $json.data }}")
BODY = {"records": [{"id": "rec123", "fields": {"Name": "Alice"}}], "offset": "itrNext"}


def downstream(api, call, node, credential):
    flow = call("FlowService/CreateFlow", name="Airtable downstream")["flow"]
    start, = flow["nodes"]
    output = dict(keepOnlySet=True, assignments=[
        dict(name="record", value="{{ $json.body.records[0].id }}"),
        dict(name="cursor", value="{{ $json.body.offset }}")])
    flow.update(nodes=[start, dict(id="read", type=node, configJson=json.dumps(dict(LIST, credential=credential))),
                       dict(id="out", type="core.set", configJson=json.dumps(output))],
                edges=[{"from":start["id"], "to":"read"}, {"from":"read", "to":"out"}])
    run = call("RunService/StartRun", flowId=flow["id"], draft=flow, inputJson=json.dumps([ITEM]))["runId"]
    call("RunService/WatchRun", runId=run)
    result = call("RunService/GetNodeData", runId=run, nodeId="out", side="DATA_SIDE_OUTPUT")
    assert json.loads(result["itemsJson"]) == [{"record":"rec123", "cursor":"itrNext"}], result.get("error")


def check(api, args):
    calls = []
    mode = "list"

    def respond(method, path, headers, raw):
        calls.append((method, path, headers.get("Content-Type"), raw))
        assert headers["x-fixture-origin"] == ORIGIN
        if mode == "header":
            assert headers["X-Api-Key"] == TOKEN
        else:
            assert headers["Authorization"] == "Bearer " + TOKEN
        if mode in ["denied", "rate"]:
            return (403 if mode == "denied" else 429), {"error": TOKEN}
        if mode == "invalid":
            return 200, b"not-json"
        if mode in ["boundary","oversize"]:
            return 200, json.dumps(BODY).encode().ljust(10*1024*1024 + int(mode == "oversize"))
        if mode == "empty":
            return 204, b""
        if mode == "echo":
            return 200, {"token":TOKEN}, {"X-Echo":TOKEN}
        return 200, BODY, {"X-Request-Id":"fixture"}

    def account(call, origin=ORIGIN):
        return call("CredentialService/CreateCredential", name="Bearer "+origin, type="httpBearer",
                    fields=dict(origin=origin, token=TOKEN))["credential"]["id"]

    if args.migration:
        with api.tenant(respond) as call:
            rows = api.native_resume(call, NATIVE, dict(LIST, credential=account(call)), [ITEM])
            assert rows[0]["body"] == BODY
    with api.tenant(respond) as call:
        plugin = api.install(call, args.bundle, "wormation/plugin-airtable" if args.marketplace else None)
        kind, = plugin["kinds"]
        activation = dict(package="airtable", version=plugin["version"], installation=plugin["installation"],
                          enabled=True, hosts=["api.airtable.com"], allowCredential=True, acknowledgeUnsigned=True)
        call("PluginService/SetPluginActivation", **activation)
        credential = account(call)
        wrong = account(call, "https://other.invalid")
        header = call("CredentialService/CreateCredential", name="Header", type="httpHeader",
                      fields=dict(origin=ORIGIN, header="X-Api-Key",value=TOKEN))["credential"]["id"]
        print(kind, hashlib.sha256(args.bundle.read_bytes()).hexdigest(), flush=True)
        for mode, config, count, ok in [
            ("list",LIST,1,True), ("header",LIST,1,True),
            ("segments",dict(LIST,base="a/b",table="a%2Fb ?#"),1,True),
            ("create",CREATE,1,True), ("default",dict(CREATE,body="{}"),1,True),
            ("embedded",dict(CREATE,body='{"fields":{"Name":"{{ $json.table }}"}}'),1,True),
            ("missing",dict(LIST,base=""),0,False), ("dot",dict(LIST,table=".."),0,False),
            ("malformed",dict(CREATE,body="{"),0,False), ("invalid",LIST,1,False),
            ("denied",LIST,1,False), ("rate",LIST,1,False), ("empty",LIST,1,True),
            ("wrong",LIST,0,False), ("echo",LIST,1,True),
            ("boundary",LIST,1,True), ("oversize",LIST,1,False), ("batch",LIST,16,True)
        ]:
            pair = []
            selected = {"header":header, "wrong":wrong}.get(mode, credential)
            for node in [NATIVE,kind]:
                calls.clear()
                result = api.run(call, node, dict(config,credential=selected), [ITEM]*(16 if mode=="batch" else 1))
                assert TOKEN not in json.dumps(result)
                assert len(calls)==count and result["status"]==("succeeded" if ok else "failed"), (
                    mode,node,len(calls),result.get("error"))
                rows = json.loads(result.get("itemsJson") or "[]")
                for row in rows:
                    row["headers"].pop("date",None)
                pair.append((calls.copy(),rows))
            assert pair[0]==pair[1],mode
            if mode=="create":
                assert json.loads(calls[0][3])==ITEM["data"]
            if mode=="list":
                assert "/Open%20Deals?" in calls[0][1] and "offset=itr%2B1%2F%3D" in calls[0][1]
            print(mode,count,"requests per implementation",flush=True)
        for node in [NATIVE,kind]:
            downstream(api,call,node,credential)
        calls.clear()
        def withdraw():
            call("PluginService/SetPluginActivation",**dict(activation,allowCredential=False))
        result = api.resume_snapshot(call,kind,dict(CREATE,credential=credential),[ITEM],before_resume=withdraw)
        assert result["status"]=="failed" and not calls and TOKEN not in json.dumps(result)
        call("PluginService/SetPluginActivation",**activation)
        if args.migration:
            for config in [LIST, CREATE]:
                api.migration(call,[(NATIVE,credential),(kind,credential)],config,activation)
            assert not calls


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wormation",type=Path,default=Path("../../wormation"))
    parser.add_argument("--bundle",type=Path,default=Path("target/airtable.wormation-plugin"))
    parser.add_argument("--migration",action="store_true")
    parser.add_argument("--marketplace",action="store_true")
    args=parser.parse_args()
    sys.path.insert(0,str(args.wormation.resolve()/"crates/plugin-host/fixtures"))
    import integration
    check(integration,args)
