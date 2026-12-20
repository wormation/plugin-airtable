# Airtable for Wormation

Use `airtable.records` on Wormation v0.31.0 or later with protocol 0.3
activated. Verify the bundle's SHA-256 against its GitHub release digest.
Approve `api.airtable.com` and HTTP credential access. Create an HTTP Bearer
credential with origin `https://api.airtable.com` and a personal access token
scoped to the target base and operations. The worker injects authentication.

## List and Create in 0.2.0

Import `smoke.json`, bind your credential and supply one input item with
`base` and `table` set to the base ID and table name. List fetches one page
per input. Ordered query pairs support filters and repeated `fields[]`.
The next step sees the Airtable object directly, for example:

```json
{"records":[{"id":"rec123","fields":{"Name":"Alice"}}],"offset":"itrNext"}
```

Read `{{ $json.records[0].id }}` when records are present. If there is an
`offset`, set the next List request's `offset` query parameter to
`{{ $json.offset }}` and keep the same filters. An empty `{"records":[]}`
still supplies one page item. Check the array before accessing its first record.

Create sends one POST per input. The **JSON payload** (`body`) can contain
several records, for example `{"records":[{"fields":{"Name":"Example"}}]}`.
The response object stays together even when it contains multiple records.
Check the table before retrying a write after an uncertain response.

Only a top-level array splits into items, once, in order. `[]` skips
downstream actions. Scalars and non-object array elements use `value`; an
empty response or top-level JSON `null` produces one `{}`. Direct output is
limited to 100,000 items and 16 MiB of serialized JSON across all windows.
The worker's deadline and output limits also apply. Keep custom endpoints,
batches above 1,024 inputs and bodies exceeding 10 MiB native.

## Breaking upgrade from 0.1.0

Install, approve and enable 0.2.0 separately. Keep 0.1.0, its credential
and grants available for pinned flows and queued runs. Native replacement
still targets the approved 0.1.0 package. Upgrade a draft deliberately:

- To use the new default, remove `.body` from paths such as
  `{{ $json.body.records[0].id }}` and `{{ $json.body.offset }}`.
- To keep the old paths and HTTP metadata, check **Raw data (full response)**
  (`useRawData: true`). This returns one redacted `{status, headers, body}`
  per successful input, including a complete array. The setting is a static
  boolean, defaults to `false` and leaves the outgoing Create payload unchanged.
- Save and reopen the draft. Check pagination, empty pages, item counts and
  downstream writes before approving publication. To roll back, restore the
  previous revision and its pin without replaying writes.

## Verification

Build the debug server and run `python3 crates/plugin-host/fixtures/mock_worker.py`
in the matching core checkout. The fixture needs Docker and the core Admin UI
dependencies. From this checkout, using a fresh bundle path:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
sh build.sh
wasm-tools component wit plugin.wasm
../../wormation/target/debug/wormation-server plugin pack \
  --manifest manifest.toml --component plugin.wasm --output target/airtable.wormation-plugin
python3 -B parity.py
```

SDK 0.3.0 uses `guest-v3` and exports `wormation:node/node@0.3.0`. The
disposable worker routes authorized requests to a loopback provider. Add
`--previous PATH` with the released 0.1.0 bundle to exercise upgrade and
rollback, and `--export-smoke smoke.json` to refresh the tested component
pin. For published assets use `--bundle PATH --marketplace`. Run the native
catalog checks separately with `--bundle PATH_TO_0.1.0 --migration`.

Releases use the [Wormation release action](https://github.com/wormation/plugin-release-action) on version tags matching the package manifest.
