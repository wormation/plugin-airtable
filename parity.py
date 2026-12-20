"""Replay the native HTTP adapter and installed guest against isolated transport."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import sys
from urllib.parse import parse_qs, urlsplit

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
CREATED = {"records": [{"id": "rec1"}, {"id": "rec2"}]}
PREVIOUS_SHA = "2cfd3cd2d98368476d9e4527618f2c5a7ce343d96d97e64831d7a5b033d62956"


def save_and_reopen(call, flow):
    saved = call("FlowService/SaveFlow", flow=flow, expectedDraftVersion=flow["draftVersion"])["flow"]
    reopened = call("FlowService/GetFlow", id=flow["id"])["flow"]
    assert saved["draftVersion"] == reopened["draftVersion"]
    return reopened


def execute(call, flow, item):
    run = call("RunService/StartRun", flowId=flow["id"], draft=flow, inputJson=json.dumps([item]))["runId"]
    call("RunService/WatchRun", runId=run)
    state = call("RunService/GetRun", runId=run)["state"]["run"]
    assert state["status"] == "succeeded", state.get("error")

    def output(node):
        data = call("RunService/GetNodeData", runId=run, nodeId=node, side="DATA_SIDE_OUTPUT")
        assert TOKEN not in json.dumps(data)
        return json.loads(data["itemsJson"])
    return output


def downstream(call, node, credential, calls, raw=None):
    # Native and 0.1.0 always return the full response.
    prefix = "$json" if raw is False else "$json.body"
    settings = {} if raw is None else {"useRawData": raw}
    flow = call("FlowService/CreateFlow", name="Airtable downstream")["flow"]
    start, = flow["nodes"]
    output = dict(keepOnlySet=True, assignments=[
        dict(name="record", value="{{ " + prefix + ".records[0].id }}"),
        dict(name="cursor", value="{{ " + prefix + ".offset }}")])
    first = dict(LIST, query=LIST["query"][:-1], credential=credential, **settings)
    second = dict(first, table=ITEM["table"], query=[dict(name="offset", value="{{ $json.cursor }}")])
    flow.update(nodes=[start, dict(id="read", type=node, configJson=json.dumps(first)),
                       dict(id="out", type="core.set", configJson=json.dumps(output)),
                       dict(id="next", type=node, configJson=json.dumps(second))],
                edges=[{"from":start["id"], "to":"read"}, {"from":"read", "to":"out"},
                       {"from":"out", "to":"next"}])
    flow = save_and_reopen(call, flow)
    for step in flow["nodes"]:
        if step["type"] == node:
            assert json.loads(step["configJson"]).get("useRawData") is raw
    calls.clear()
    data = execute(call, flow, ITEM)
    assert data("out") == [{"record":"rec123", "cursor":"itrNext"}]
    assert len(calls) == 2 and "offset=" not in calls[0][1]
    assert parse_qs(urlsplit(calls[1][1]).query) == {"offset": ["itrNext"]}
    page, = data("next")
    assert (page if raw is False else page["body"]) == {"records":[]}
    print("Saved and reopened pagination:", node, settings, flush=True)
    return flow


def install(api, call, bundle, marketplace=False):
    data = json.loads(bundle.read_bytes())
    digest = hashlib.sha256(base64.b64decode(data["component"])).hexdigest()
    if bundle == Path("target/airtable.wormation-plugin"):
        assert digest == hashlib.sha256(Path("plugin.wasm").read_bytes()).hexdigest()
    plugin = api.install(call, bundle, "wormation/plugin-airtable" if marketplace else None)
    kind, = plugin["kinds"]
    assert kind == f"tenantpkg.airtable.airtable.records@{plugin['version']}:{digest}"
    activation = dict(package="airtable", version=plugin["version"], installation=plugin["installation"],
                      enabled=True, hosts=["api.airtable.com"], allowCredential=True, acknowledgeUnsigned=True)
    call("PluginService/SetPluginActivation", **activation)
    print(kind, hashlib.sha256(bundle.read_bytes()).hexdigest(), flush=True)
    return kind, activation


def pin_previous(api, call, previous, credential):
    assert hashlib.sha256(previous.read_bytes()).hexdigest() == PREVIOUS_SHA
    old, _ = install(api, call, previous)
    flow = call("FlowService/CreateFlow", name="Airtable upgrade")["flow"]
    start, = flow["nodes"]
    flow.update(nodes=[start, dict(id="read", type=old, configJson=json.dumps(dict(LIST, credential=credential)))],
                edges=[{"from":start["id"], "to":"read"}])
    saved = save_and_reopen(call, flow)
    call("VersionService/PublishFlow", flowId=flow["id"], expectedDraftVersion=saved["draftVersion"],
         expectedPublishedVersion=saved.get("publishedVersion", "0"))
    return call("FlowService/GetFlow", id=flow["id"])["flow"]


def upgrade(call, pinned, kind, calls):
    flow = call("FlowService/GetFlow", id=pinned["id"])["flow"]
    assert flow["nodes"] == pinned["nodes"] and flow["draftVersion"] == pinned["draftVersion"]
    calls.clear()
    assert execute(call, flow, ITEM)("read")[0]["body"] == BODY
    step = next(n for n in flow["nodes"] if n["id"] == "read")
    config = dict(json.loads(step["configJson"]), useRawData=True)
    selection = dict(nodeId="read", source=step["type"], target=kind, configJson=json.dumps(config))
    review = call("FlowService/ReviewPluginUpgrade", flow=flow, selection=[selection])
    assert review["diagnostics"][0]["status"] == "Ready", review["diagnostics"]
    patch, = review["patch"]
    step.update(type=patch["target"], configJson=patch.get("configJson") or selection["configJson"])
    saved = save_and_reopen(call, flow)
    assert saved["publishedVersion"] == pinned["publishedVersion"]
    step = next(n for n in saved["nodes"] if n["id"] == "read")
    assert step["type"] == kind and json.loads(step["configJson"]) == config
    assert execute(call, saved, ITEM)("read")[0]["body"] == BODY
    restored = call("VersionService/RestoreVersion", flowId=flow["id"], version=pinned["publishedVersion"],
                    expectedDraftVersion=saved["draftVersion"])["flow"]
    assert restored["nodes"] == pinned["nodes"]
    assert [req[0] for req in calls] == ["GET","GET"]
    print("0.1.0 pin, reviewed 0.2.0 upgrade and revision rollback passed", flush=True)


def check(api, args):
    calls = []
    mode = "list"
    legacy = json.loads(args.bundle.read_bytes())["manifest"]["version"] == "0.1.0"
    if args.migration and not legacy:
        raise ValueError("--migration requires the catalog's pinned 0.1.0 --bundle")
    if legacy:
        assert not args.previous and not args.export_smoke
        assert hashlib.sha256(args.bundle.read_bytes()).hexdigest() == PREVIOUS_SHA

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
        if mode == "pagination" and "offset=itrNext" in path:
            return 200, {"records":[]}
        if mode == "mixed":
            return 200, [] if len(calls) == 1 else [{"id":1},2,None,[3],2]
        if mode == "reject" or (mode == "collect" and len(calls) == 16):
            return 422, {"error":TOKEN}
        if mode == "lost":
            return None, None
        if mode == "too-many" and len(calls) == 16:
            # One page item for each of the first 15 inputs, then a list
            # that fits by itself but crosses the execution-wide ceiling.
            return 200, [0] * 99986
        if method == "POST":
            return 200, CREATED, {"X-Request-Id":"fixture"}
        return 200, BODY, {"X-Request-Id":"fixture"}

    def account(call, origin=ORIGIN):
        return call("CredentialService/CreateCredential", name="Bearer "+origin, type="httpBearer",
                    fields=dict(origin=origin, token=TOKEN))["credential"]["id"]

    if args.migration:
        with api.tenant(respond) as call:
            rows = api.native_resume(call, NATIVE, dict(LIST, credential=account(call)), [ITEM])
            assert rows[0]["body"] == BODY
    with api.tenant(respond) as call:
        credential = account(call)
        if args.previous:
            pinned = pin_previous(api, call, args.previous, credential)
        kind, activation = install(api, call, args.bundle, args.marketplace)
        if not legacy:
            assert activation["version"] == "0.2.0"
        if args.previous:
            upgrade(call, pinned, kind, calls)
        smoke = {"format":1, "variables":{}, "flows":[{
            "key":"22302e2b-8441-49f0-bbd7-aea57ef60081", "name":"Airtable · list records",
            "credentials":[{"type":"httpBearer","name":"Airtable smoke account"}],
            "settings":{"tags":["node-smoke-test"]},
            "definition":{"edges":[{"from":"start","to":"read"}],"nodes":[
                {"id":"start","type":"trigger.start","position":{"x":0,"y":0},"config":{}},
                {"id":"read","type":kind,"position":{"x":270,"y":0},
                 "config":{"operation":"list","credential":"rustmation:credential:0","base":"{{ $json.base }}",
                           "table":"{{ $json.table }}","query":[{"name":"pageSize","value":"1"}]}}
            ]}}]}
        if args.marketplace and not legacy:
            assert json.loads(Path("smoke.json").read_text()) == smoke
        flow_id, = call("VersionService/ImportBundle",bundleJson=json.dumps(smoke))["flowIds"]
        flow = call("FlowService/GetFlow", id=flow_id)["flow"]
        step = next(n for n in flow["nodes"] if n["type"] == kind)
        step["configJson"] = json.dumps(dict(json.loads(step["configJson"]), credential=credential))
        calls.clear()
        page, = execute(call, save_and_reopen(call, flow), dict(ITEM, base="appFixture"))("read")
        assert (page["body"] if legacy else page) == BODY
        assert len(calls) == 1 and calls[0][:2] == ("GET", "/v0/appFixture/Open%20Deals?pageSize=1")
        print("Imported, rebound and executed smoke draft", flush=True)
        wrong = account(call, "https://other.invalid")
        header = call("CredentialService/CreateCredential", name="Header", type="httpHeader",
                      fields=dict(origin=ORIGIN, header="X-Api-Key",value=TOKEN))["credential"]["id"]
        for mode, config, count, ok in [
            ("list",LIST,1,True), ("header",LIST,1,True),
            ("segments",dict(LIST,base="a/b",table="a%2Fb ?#"),1,True),
            ("create",CREATE,1,True), ("default",dict(CREATE,body="{}"),1,True),
            ("embedded",dict(CREATE,body='{"fields":{"Name":"{{ $json.table }}"}}'),1,True),
            ("missing",dict(LIST,base=""),0,False), ("dot",dict(LIST,table=".."),0,False),
            ("malformed",dict(CREATE,body="{"),0,False), ("invalid",LIST,1,False),
            ("denied",LIST,1,False), ("rate",LIST,1,False), ("empty",LIST,1,True),
            ("wrong",LIST,0,False), ("echo",LIST,1,True),
            ("boundary",LIST,1,True), ("oversize",LIST,1,False), ("batch",LIST,16,True),
            ("creates",CREATE,2,True), ("reject",CREATE,1,False), ("mixed",LIST,2,True)
        ]:
            pair = []
            selected = {"header":header, "wrong":wrong}.get(mode, credential)
            inputs = [ITEM] * max(1, count)
            if mode == "creates":
                inputs[1] = dict(ITEM, data={"records":[{"fields":{"Name":"Charlie"}}]})
            for node in [NATIVE,kind]:
                calls.clear()
                settings = dict(config,credential=selected)
                if node == kind and not legacy:
                    settings["useRawData"] = True
                result = api.run(call, node, settings, inputs)
                assert TOKEN not in json.dumps(result)
                assert len(calls)==count and result["status"]==("succeeded" if ok else "failed"), (
                    mode,node,len(calls),result.get("error"))
                rows = json.loads(result.get("itemsJson") or "[]")
                for row in rows:
                    row["headers"].pop("date",None)
                pair.append((calls.copy(),rows))
            assert pair[0]==pair[1],mode
            if not legacy:
                calls.clear()
                direct = api.run(call, kind, dict(config,credential=selected), inputs)
                assert TOKEN not in json.dumps(direct)
                assert direct["status"] == result["status"] and calls == pair[0][0], (mode, direct.get("error"))
                if ok:
                    expected = [CREATED if config.get("operation") == "create" else BODY] * count
                    if mode == "empty":
                        expected = [{}]
                    if mode == "echo":
                        expected = [rows[0]["body"]]
                    if mode == "mixed":
                        expected = [{"id":1},{"value":2},{"value":None},{"value":[3]},{"value":2}]
                    assert json.loads(direct["itemsJson"]) == expected, mode
            if mode in ["create", "creates"]:
                assert [json.loads(req[3]) for req in calls] == [item["data"] for item in inputs]
            if mode=="list":
                assert "/Open%20Deals?" in calls[0][1] and "offset=itr%2B1%2F%3D" in calls[0][1]
                assert parse_qs(urlsplit(calls[0][1]).query)["fields[]"] == ["Name","Deal size"]
            print(mode,count,"requests per implementation",flush=True)
        mode = "pagination"
        downstream(call, NATIVE, credential, calls)
        downstream(call, kind, credential, calls, None if legacy else True)
        if not legacy:
            direct_flow = downstream(call, kind, credential, calls, False)
            mode = "mixed"
            calls.clear()
            data = execute(call, direct_flow, ITEM)
            assert data("read") == [] and len(calls) == 1
            print("Empty top-level array skipped the next request", flush=True)
            mode = "collect"
            for collect in [False, True]:
                calls.clear()
                result = api.run(call,kind,dict(CREATE,credential=credential),[ITEM]*17,collect=collect)
                assert TOKEN not in json.dumps(result)
                if collect:
                    assert len(calls) == 17 and json.loads(result["itemsJson"]) == [CREATED]*16
                    failure, = result["failures"]
                    assert failure["error"].startswith("item 15:") and "422" in failure["error"]
                else:
                    assert len(calls) == 16 and result["status"] == "failed"
            for mode in ["lost", "too-many", "invalid-flag"]:
                calls.clear()
                settings = dict(CREATE if mode != "too-many" else LIST, credential=credential)
                if mode == "invalid-flag":
                    settings["useRawData"] = "false"
                result = api.run(call,kind,settings,[ITEM]*(17 if mode == "too-many" else 2))
                assert TOKEN not in json.dumps(result) and result["status"] == "failed", mode
                assert len(calls) == {"invalid-flag":0, "lost":1, "too-many":16}[mode], mode
                if mode == "too-many":
                    assert "100,000" in result["error"], result.get("error")
            print("Stop/collect at index 15, uncertain POST, output ceiling and invalid flag passed", flush=True)
        mode = "list"
        calls.clear()
        def withdraw():
            call("PluginService/SetPluginActivation",**dict(activation,allowCredential=False))
        result = api.resume_snapshot(call,kind,dict(CREATE,credential=credential),[ITEM],before_resume=withdraw)
        assert result["status"]=="failed" and not calls and TOKEN not in json.dumps(result)
        call("PluginService/SetPluginActivation",**activation)
        if args.migration:
            for selected, base, replacement in [(credential,ORIGIN,header),(wrong,ORIGIN,wrong),
                                                  (credential,"https://other.invalid",credential)]:
                flow=call("FlowService/CreateFlow",name="Airtable blocker")["flow"]
                start,=flow["nodes"]
                flow.update(nodes=[start,dict(id="step",type=NATIVE,
                    configJson=json.dumps(dict(LIST,credential=selected,baseUrl=base)))],
                    edges=[{"from":start["id"],"to":"step"}])
                saved=call("FlowService/SaveFlow",flow=flow,expectedDraftVersion=flow["draftVersion"])["flow"]
                preview=call("FlowService/ReviewPluginReplacement",flowId=saved["id"],nodeId="step",
                             draftVersion=saved["draftVersion"],credentialId=replacement)
                assert preview["blockers"] and not preview.get("review")
            for config, selected in [(LIST, credential),(CREATE, header)]:
                api.migration(call,[(NATIVE,selected),(kind,selected)],config,activation)
            assert not calls
            api.check_second_version(call,args.bundle,activation,flow_id)
        other=call("TeamService/CreateTenant",name="Second",slug="second")["tenantId"]
        call("TeamService/SwitchTenant",tenantId=other)
        assert not call("PluginService/ListPlugins").get("plugins")
        try:
            api.run(call,kind,dict(CREATE,credential=credential),[ITEM])
        except RuntimeError as err:
            assert TOKEN not in str(err)
        else:
            raise AssertionError("foreign Airtable node unexpectedly admitted")
        assert not calls
        print("Grant withdrawal and tenant isolation passed", flush=True)
        if args.export_smoke:
            args.export_smoke.write_text(json.dumps(smoke,ensure_ascii=False,indent=2)+"\n")


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wormation",type=Path,default=Path("../../wormation"))
    parser.add_argument("--bundle",type=Path,default=Path("target/airtable.wormation-plugin"))
    parser.add_argument("--export-smoke",type=Path)
    parser.add_argument("--previous",type=Path,help="Released 0.1.0 bundle for upgrade and rollback")
    parser.add_argument("--migration",action="store_true")
    parser.add_argument("--marketplace",action="store_true")
    args=parser.parse_args()
    sys.path.insert(0,str(args.wormation.resolve()/"crates/plugin-host/fixtures"))
    import integration
    check(integration,args)
