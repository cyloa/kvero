#!/usr/bin/env python3
"""Sends made-up Application Insights telemetry to the test resource of PLAN-APPINSIGHTS.md (A0),
so that its tables (requests, dependencies, traces, exceptions, customEvents) hold rows to query.

Everything sent is invented: a shop that does not exist, customers c-1 to c-40. Each run makes
new operation ids, so runs do not collide; `--seed` repeats one exactly. It
uses the App Insights connection string only, never an Azure login. The connection string comes
from the environment, not the command line, so it stays out of shell history:

    KVERO_AI_CONNECTION_STRING='InstrumentationKey=…;IngestionEndpoint=https://…/' \
        python3 contrib/azure/send-telemetry.py [--hours 24] [--requests 2000] [--dry-run]

About 2,000 requests make a few MB, far below any daily cap. Timestamps fall within the last
`--hours` hours; App Insights may refuse items much older than two days, so keep it at 24.
"""

import argparse
import json
import os
import random
import sys
import time
import urllib.error
import urllib.request
import uuid
from datetime import datetime, timedelta, timezone

ROUTES = [
    ("GET /orders", "/orders", 0.02, 120),
    ("GET /orders/{id}", "/orders/4711", 0.01, 60),
    ("POST /orders", "/orders", 0.05, 340),
    ("GET /customers/{id}", "/customers/17", 0.01, 45),
    ("POST /checkout", "/checkout", 0.08, 900),
    ("GET /health", "/health", 0.0, 3),
]
ROLES = ["shop-api", "shop-worker"]
EXCEPTIONS = [
    ("System.TimeoutException", "The operation has timed out."),
    ("System.InvalidOperationException", "Sequence contains no elements."),
    ("Microsoft.Data.SqlClient.SqlException", "Transaction (Process ID 61) was deadlocked."),
]


def parse_connection_string(text):
    parts = dict(p.split("=", 1) for p in text.strip().split(";") if "=" in p)
    ikey = parts.get("InstrumentationKey")
    endpoint = parts.get("IngestionEndpoint", "https://dc.services.visualstudio.com/")
    if not ikey:
        sys.exit("the connection string has no InstrumentationKey")
    return ikey, endpoint.rstrip("/") + "/v2/track"


def duration(ms):
    """App Insights' duration format, d.hh:mm:ss.fffffff."""
    td = timedelta(milliseconds=ms)
    h, rem = divmod(td.seconds, 3600)
    m, s = divmod(rem, 60)
    return f"{td.days}.{h:02}:{m:02}:{s:02}.{td.microseconds:06}0"


def envelope(ikey, kind, base_type, when, tags, base_data):
    return {
        "name": f"Microsoft.ApplicationInsights.{kind}",
        "time": when.isoformat().replace("+00:00", "Z"),
        "iKey": ikey,
        "tags": tags,
        "data": {"baseType": base_type, "baseData": {"ver": 2, **base_data}},
    }


def generate(ikey, hours, count, rnd):
    now = datetime.now(timezone.utc)
    items = []
    for _ in range(count):
        name, path, fail_rate, typical_ms = rnd.choice(ROUTES)
        when = now - timedelta(seconds=rnd.uniform(60, hours * 3600))
        op = uuid.UUID(int=rnd.getrandbits(128)).hex
        role = rnd.choice(ROLES)
        customer = f"c-{rnd.randint(1, 40)}"
        failed = rnd.random() < fail_rate
        ms = max(1.0, rnd.lognormvariate(0, 0.6) * typical_ms * (4 if failed else 1))
        tags = {
            "ai.operation.id": op,
            "ai.operation.name": name,
            "ai.cloud.role": role,
            "ai.cloud.roleInstance": f"{role}-{rnd.randint(0, 2)}",
            "ai.user.id": customer,
            "ai.session.id": uuid.UUID(int=rnd.getrandbits(128)).hex[:16],
        }
        request_id = uuid.UUID(int=rnd.getrandbits(128)).hex[:16]
        items.append(envelope(ikey, "Request", "RequestData", when, tags, {
            "id": request_id,
            "name": name,
            "url": f"https://shop.example.invalid{path}",
            "duration": duration(ms),
            "responseCode": rnd.choice(["500", "503"]) if failed else "200",
            "success": not failed,
            "properties": {"customer": customer, "region": rnd.choice(["eu", "us"]),
                           "cart": json.dumps({"items": rnd.randint(0, 6)})},
            "measurements": {"itemsInCart": rnd.randint(0, 6)},
        }))
        child_tags = {**tags, "ai.operation.parentId": request_id}
        if name != "GET /health":
            sql_ms = ms * rnd.uniform(0.2, 0.7)
            items.append(envelope(ikey, "RemoteDependency", "RemoteDependencyData", when, child_tags, {
                "id": uuid.UUID(int=rnd.getrandbits(128)).hex[:16],
                "name": "shopdb",
                "type": "SQL",
                "target": "shopdb.example.invalid | shop",
                "data": "SELECT * FROM orders WHERE customer_id = @p0",
                "duration": duration(sql_ms),
                "resultCode": "1205" if failed and rnd.random() < 0.3 else "0",
                "success": not (failed and rnd.random() < 0.3),
            }))
        if name == "POST /checkout":
            items.append(envelope(ikey, "RemoteDependency", "RemoteDependencyData", when, child_tags, {
                "id": uuid.UUID(int=rnd.getrandbits(128)).hex[:16],
                "name": "POST /payments",
                "type": "HTTP",
                "target": "payments.example.invalid",
                "data": "https://payments.example.invalid/payments",
                "duration": duration(ms * 0.5),
                "resultCode": "502" if failed else "201",
                "success": not failed,
            }))
            items.append(envelope(ikey, "Event", "EventData", when, tags, {
                "name": "CheckoutCompleted" if not failed else "CheckoutFailed",
                "properties": {"customer": customer, "paymentMethod": rnd.choice(["card", "invoice"])},
                "measurements": {"amount": round(rnd.uniform(5, 400), 2)},
            }))
        if rnd.random() < 0.3 or failed:
            items.append(envelope(ikey, "Message", "MessageData", when, child_tags, {
                "message": f"{name} for {customer} took {ms:.0f} ms",
                "severityLevel": 3 if failed else rnd.choice([0, 1, 1, 1, 2]),
                "properties": {"customer": customer},
            }))
        if failed:
            type_name, message = rnd.choice(EXCEPTIONS)
            items.append(envelope(ikey, "Exception", "ExceptionData", when, child_tags, {
                "exceptions": [{"id": 1, "outerId": 0, "typeName": type_name, "message": message,
                                "hasFullStack": False}],
                "severityLevel": 3,
                "properties": {"customer": customer},
            }))
    return items


def send(url, batch):
    body = json.dumps(batch).encode()
    for attempt in range(4):
        req = urllib.request.Request(url, data=body, method="POST",
                                     headers={"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(req, timeout=30) as resp:
                answer = json.loads(resp.read() or b"{}")
            break
        except urllib.error.HTTPError as e:
            # Throttled or busy: wait as told, a few times. Anything else ends the run.
            if e.code in (429, 503) and attempt < 3:
                time.sleep(float(e.headers.get("Retry-After") or 5))
                continue
            sys.exit(f"the endpoint answered {e.code} {e.reason}")
        except urllib.error.URLError as e:
            sys.exit(f"cannot reach the endpoint: {e.reason}")
    if answer.get("itemsAccepted") != len(batch):
        sys.exit(f"the endpoint accepted {answer.get('itemsAccepted')} of {len(batch)}: "
                 f"{answer.get('errors')}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--hours", type=float, default=24)
    ap.add_argument("--requests", type=int, default=2000)
    ap.add_argument("--seed", type=int, help="the same telemetry, ids included, on every run with this seed")
    ap.add_argument("--dry-run", action="store_true", help="print the first items instead of sending")
    args = ap.parse_args()
    if args.hours < 0.1:
        sys.exit("--hours must be at least 0.1")

    text = os.environ.get("KVERO_AI_CONNECTION_STRING")
    if not text:
        sys.exit("set KVERO_AI_CONNECTION_STRING to the App Insights resource's connection string")
    ikey, url = parse_connection_string(text)
    items = generate(ikey, args.hours, args.requests, random.Random(args.seed))

    if args.dry_run:
        # The instrumentation key is left out of what is shown.
        shown = [{**item, "iKey": "…"} for item in items[:5]]
        print(json.dumps(shown, indent=2))
        print(f"{len(items)} items would go to {url}", file=sys.stderr)
        return
    for i in range(0, len(items), 250):
        send(url, items[i:i + 250])
    print(f"sent {len(items)} items; they show up in queries after a few minutes")


if __name__ == "__main__":
    main()
