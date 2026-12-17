# Airtable for Wormation

Use `airtable.records` on Wormation v0.31.0 or later with protocol 0.3
activated. Verify the bundle's SHA-256 against its GitHub release digest.
Approve `api.airtable.com` and HTTP credential access. Create an HTTP Bearer
credential with origin `https://api.airtable.com` and a personal access token
scoped to the target base and operations. The worker injects authentication.

Import `smoke.json`, bind your credential and supply one input item with
`base` and `table` set to the base ID and table name. List returns one
page. Read `{{ $json.body.records[0].id }}` and pass `{{ $json.body.offset }}`
as the `offset` query parameter on the next request if present. Ordered
query pairs support filters and repeated `fields[]`. The output contains
`status`, `headers` and `body`.

Create sends one POST per input. A JSON payload can contain several records,
for example `{"records":[{"fields":{"Name":"Example"}}]}`. Check the table
before retrying a write after an uncertain response. Keep custom endpoints,
batches above 1,024 items and bodies exceeding 10 MiB native. The worker
deadline and total output budget span all items.

## Verification

Run `cargo test --locked`, `sh build.sh`, then `wormation-server plugin pack
--manifest manifest.toml --component plugin.wasm --output target/airtable.wormation-plugin`.
Build the debug server and run `python3 crates/plugin-host/fixtures/mock_worker.py`
in the matching core checkout. Here run `python3 -B parity.py`. The worker
routes requests to a disposable local provider after authorization. For
released assets add `--bundle PATH --marketplace --migration` with the
matching core replacement catalog.

Releases use the [Wormation release action](https://github.com/wormation/plugin-release-action) on version tags matching the package manifest.
