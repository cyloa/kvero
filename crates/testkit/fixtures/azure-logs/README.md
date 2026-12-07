# Answers recorded in A1

Bodies of real answers of the two Azure Monitor query APIs, recorded on 2026-12-03 as
`kvero-sp` against test resources that hold made-up data only. They are what the tests' fake
query server (`kvero_testkit::FakeHttps`) answers with. `-la` is the workspace API, `-ai` the
App Insights API. Unless said otherwise the request had
`Prefer: wait=60,include-render=true,include-statistics=true`; every answer had
`Content-Type: application/json; charset=utf-8` and `Preference-Applied: wait=…`.

| File | Status | Query or request |
| --- | --- | --- |
| `print-la`, `print-ai` | 200 | `print b=true, i=int(1), l=2, r=real(nan), r2=real(+inf), r3=1.5e300, d=decimal(1.5), t=now(), t2=datetime(2026-01-02 03:04:05.1200000), s=1h, s2=1d+2h+3s+4ms+5tick, s3=-90m, g=new_guid(), j=dynamic({"a":[1]}), js=dynamic("x"), n=int(null), str="a\"b"` |
| `batch-la` | 200 | `print a=1;` `print b="two", c=2` (two tables, both `PrimaryResult`) |
| `fork-la` | 200 | `range x from 1 to 5 step 1 \| fork (where x > 3) (summarize n=count())` (two tables, both `GenericResult`) |
| `render-la` | 200 | `range t … step 6h \| extend s=…, v=… \| render timechart with (series=s, title="T", ysplit=panels, kind=stacked)` |
| `q-data`, `q-schema` | 200 | `AppRequests \| where DurationMs > 100 \| summarize count() by Name`, timespan `P2D`, without and with `\| getschema`: compare `statistics.query.inputDatasetStatistics` |
| `cap-rows-la` | 200 | `range x from 1 to 600000 step 1`, gzip: 500,000 rows and `error` `PartialError` at the end of the body (rows cut to 3 here) |
| `cap-bytes-la` | 200 | `range x from 1 to 400000 step 1 \| extend s=strrep("abcdefghij", 30)`, gzip: 207,792 rows, the 64,000,000-byte limit (rows cut to 3 here) |
| `err-syntax-la` | 400 | `AppRequests` / `\| where TimeGenerated > ago(1h)` / `\|   summarize count( by Name` (three lines): line 3, pos 22 |
| `err-pos-utf16-la` | 400 | `print s="😀", t=1 by`, no `Prefer`: pos 19 counts the emoji as two (UTF-16) |
| `err-semantic-la` | 400 | `AppRequests` / `\| where NoSuchColumn > 1`: `SEM0100`, no position |
| `err-hidden-la` | 400 | `print x = h"topsecret" \| where x == int(h"zzz")`: the server masks the hidden string in `token` |
| `err-mgmt-la` | 400 | `.show tables`: refused as a syntax error at `.` |
| `err-401-la` | 401 | no `Authorization` header (`WWW-Authenticate: Bearer authorization_uri="https://login.windows.net/<tenant>", error="invalid_token", …`) |
| `err-403-la` | 403 | a token with a broken signature; tokens for `https://database.windows.net` and `https://management.azure.com` got the same body |
| `err-403-expired-la` | 403 | a token of `az`'s sent 6 minutes after its `exp` (the same body at 11 minutes, and from the App Insights API; at 2 minutes both answered 200) |
| `err-404-la`, `err-404-ai` | 404 | an unknown workspace or app id |
| `err-504-la` | 504 | a 22 s query with `Prefer: wait=5`, answered after 14 s |
| `usage-la` | 200 | `Usage` / `\| where TimeGenerated > ago(30d)` / `\| summarize mb=sum(Quantity), seen=max(TimeGenerated) by DataType, IsBillable`: the tables with data |
| `meta-ai` | 200 | `GET …/apps/{appId}/metadata`, gzip |
| `meta-la-cut` | 200 | `GET …/workspaces/{id}/metadata`, gzip: 1,871,122 bytes, 695 tables; cut to the `App*` tables, `Usage` and `Heartbeat` here |

The subscription id in `resourceId` is replaced by zeros, and the workspace and app ids by
placeholders (`bbbbbbbb-…`, `aaaaaaaa-…`), which the tests use too. Not recorded: a token for the
other Azure Monitor resource, which both APIs accepted (200).
