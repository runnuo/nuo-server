"""Test-only stdio v2 reader. The harness sets CALLS to a private trace file."""
import json
import sys
import time


def execute(args):
    with open(CALLS, "a", encoding="utf-8") as trace:
        print(json.dumps(args), file=trace)
    query = args["query"]
    rows = [{"citation": "fixture/v1#refund", "text": "SECONDARY-428"}]
    if query == "refund malformed":
        rows.append({"citation": " ", "text": "UNATTRIBUTED-812"})
    if query == "refund stall":
        # A valid result would leak into this round if the host waited for it.
        time.sleep(12)
    return {"Structured": {
        "content": "DISPLAY-ONLY-616",
        "failed": query == "refund failed",
        "value": rows,
    }}


for line in sys.stdin:
    frame = json.loads(line)
    method = frame["method"]
    result = {"op": method["op"]}
    if method["op"] == "initialize":
        result.update(protocol_version=2, tools=[{
            "name": "lookup_policy_term", "description": "Offline reference fixture",
            "parameters_schema": {"type": "object"}, "risk_profile": "read_only",
            "effect_class": "none", "exposure": "direct", "scopes": ["read_only"],
            "speculative_safe": True, "capability_tags": ["retrieval.local.v1"],
        }])
    elif method["op"] == "execute":
        result["output"] = execute(method["arguments"])
    reply = json.dumps({"kind": "response", "id": frame["id"], "status": "ok",
                        "result": result})
    if method.get("arguments", {}).get("query") == "refund interrupted":
        # Exit after a complete passage, before closing the response frame.
        sys.stdout.write(reply[:-1])
        break
    print(reply, flush=True)
